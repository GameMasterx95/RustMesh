//! Runs each project's script in a WebAssembly sandbox.
//!
//! - Scripts have no files, network, environment or clock tricks: only what `host.rs` gives.
//! - Every call gets a fresh instance, so nothing leaks between players. A room keeps its
//!   instance while it lasts.
//! - Memory is capped and time is limited. Running code gives way every few milliseconds, on
//!   threads of its own, so an endless loop bothers neither the server nor other projects.
mod backend;
mod host;
mod logs;
mod rooms;

pub use backend::{Answer, Backend};
use host::{Script, ScriptPre, State};
use logs::Logs;
pub use logs::{Entry, Level};
pub use rooms::ScriptedRoom;
use rustmesh_core::{Error, ProjectId, Result, players::Player, scripts, scripts::Manifest};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, RwLock, atomic::AtomicUsize},
    time::Duration,
};
use tokio::{runtime::Runtime, sync::Semaphore, time::timeout};
use wasmtime::{
    Config, Engine, Store,
    component::{Component, HasSelf, Linker},
};

pub const MAX_SCRIPT_BYTES: usize = 16 * 1024 * 1024;
const MAX_REPLY_BYTES: usize = 1024 * 1024;
const MEMORY: usize = 64 * 1024 * 1024;
/// For a call or hook, including the time spent on saved data.
const CALL_TIME: Duration = Duration::from_secs(5);
const CALLS_AT_ONCE: usize = 64;
/// How long code runs before letting others in.
const SLICE: Duration = Duration::from_millis(5);

/// Threads for scripts only. Shared by the process, because it cannot be dropped from
/// asynchronous code.
static THREADS: LazyLock<Runtime> = LazyLock::new(|| {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads((cores / 2).max(2))
        .thread_name("script")
        .enable_all()
        .build()
        .expect("threads for scripts")
});

/// A compiled version of a script.
pub struct Loaded {
    project: ProjectId,
    pub version: i32,
    pub manifest: Manifest,
    code: ScriptPre<State>,
    calls: Semaphore,
}

pub struct Scripts {
    engine: Engine,
    linker: Linker<State>,
    backend: Arc<dyn Backend>,
    logs: Logs,
    loaded: RwLock<HashMap<ProjectId, Arc<Loaded>>>,
    /// One compilation at a time: it uses every core.
    compiling: tokio::sync::Mutex<()>,
    rooms: AtomicUsize,
}

/// The caller as scripts see it.
pub fn user_json(p: &Player) -> Value {
    json!({ "id": p.id, "username": p.username, "display_name": p.display_name, "email": p.email })
}

fn is_code(code: &str) -> bool {
    (1..=64).contains(&code.len())
        && code.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn refused(f: host::Failure) -> Error {
    // Scripts choose these freely, and they end in JSON replies and close reasons.
    let code = if is_code(&f.code) { f.code } else { "refused".into() };
    Error::Refused { code, message: f.message.chars().take(500).collect() }
}

impl Scripts {
    /// `ship` keeps a copy of the log for [`Self::take_logs`].
    pub fn new(backend: Arc<dyn Backend>, ship: bool) -> Result<Arc<Self>> {
        let mut config = Config::new();
        config.epoch_interruption(true);
        let engine = Engine::new(&config).map_err(Error::internal)?;
        let mut linker = Linker::new(&engine);
        wasmtime_wasi::p2::add_to_linker_async(&mut linker).map_err(Error::internal)?;
        Script::add_to_linker::<_, HasSelf<_>>(&mut linker, |s| s).map_err(Error::internal)?;
        let clock = engine.weak();
        std::thread::Builder::new()
            .name("script-clock".into())
            .spawn(move || {
                while let Some(engine) = clock.upgrade() {
                    engine.increment_epoch();
                    drop(engine);
                    std::thread::sleep(SLICE);
                }
            })
            .map_err(Error::internal)?;
        Ok(Arc::new(Self {
            engine,
            linker,
            backend,
            logs: Logs::new(ship),
            loaded: RwLock::default(),
            compiling: tokio::sync::Mutex::new(()),
            rooms: AtomicUsize::new(0),
        }))
    }

    pub fn logs(&self, project: &ProjectId, after: u64) -> Vec<Entry> {
        self.logs.after(project, after)
    }

    /// Lines written since the last call, to send to the main server.
    pub fn take_logs(&self) -> Vec<(ProjectId, Entry)> {
        self.logs.take()
    }

    /// Adds a line written on another server.
    pub fn add_log(&self, project: &ProjectId, entry: Entry) {
        self.logs.insert(project, entry);
    }

    pub(crate) fn log(&self, project: &ProjectId, level: Level, source: &str, message: &str) {
        self.logs.add(project, level, source, message);
    }

    pub fn warn(&self, script: &Loaded, source: &str, message: &str) {
        self.log(&script.project, Level::Warn, source, message);
    }

    fn cached(&self, project: &ProjectId, version: i32) -> Option<Arc<Loaded>> {
        let map = self.loaded.read().expect("no panics while locked");
        map.get(project).filter(|l| l.version == version).cloned()
    }

    /// The project's script, compiled. `version` comes from the project's record, so every
    /// server follows a deploy at once.
    pub async fn get(
        self: &Arc<Self>,
        project: &ProjectId,
        version: Option<i32>,
    ) -> Result<Option<Arc<Loaded>>> {
        let Some(version) = version else { return Ok(None) };
        if let Some(found) = self.cached(project, version) {
            return Ok(Some(found));
        }
        let _one = self.compiling.lock().await;
        // Someone may have compiled it while we waited.
        if let Some(found) = self.cached(project, version) {
            return Ok(Some(found));
        }
        let (wasm, manifest) = self.backend.script(project, version).await?;
        let code = self.compile(wasm).await.map_err(|e| Error::Internal(e.to_string()))?;
        let loaded = Arc::new(self.wrap(project, version, manifest, code));
        self.loaded
            .write()
            .expect("no panics while locked")
            .insert(project.clone(), loaded.clone());
        Ok(Some(loaded))
    }

    fn wrap(
        &self,
        project: &ProjectId,
        version: i32,
        manifest: Manifest,
        code: ScriptPre<State>,
    ) -> Loaded {
        let calls = Semaphore::new(CALLS_AT_ONCE);
        Loaded { project: project.clone(), version, manifest, code, calls }
    }

    async fn compile(&self, wasm: Vec<u8>) -> wasmtime::Result<ScriptPre<State>> {
        let engine = self.engine.clone();
        let component =
            tokio::task::spawn_blocking(move || Component::from_binary(&engine, &wasm)).await??;
        ScriptPre::new(self.linker.instantiate_pre(&component)?)
    }

    /// Checks a script by loading it and asking what it offers, then puts it to use.
    pub async fn deploy(
        self: &Arc<Self>,
        db: &PgPool,
        project: &ProjectId,
        wasm: Vec<u8>,
        note: Option<&str>,
        by: &str,
    ) -> Result<scripts::Version> {
        let bad = |m: String| Error::invalid("invalid_script", m);
        if wasm.len() > MAX_SCRIPT_BYTES {
            return Err(bad("scripts can be up to 16 MB".into()));
        }
        // Component header: a plain module has a different version in these bytes.
        if !wasm.starts_with(b"\0asm\x0d\0\x01\0") {
            return Err(bad("not a script: build it with `rmesh build`".into()));
        }
        let code = {
            let _one = self.compiling.lock().await;
            self.compile(wasm.clone()).await.map_err(|e| {
                bad(format!("the script does not fit this server; rebuild it with its SDK: {e:#}"))
            })?
        };
        let trial = Arc::new(self.wrap(project, 0, Manifest::default(), code));
        let text = self.run(&trial, "deploy", Work::Describe).await?;
        let manifest: Manifest =
            serde_json::from_str(&text).map_err(|e| bad(format!("wrong description: {e}")))?;
        check(&manifest).map_err(bad)?;
        let version = scripts::add(db, project, &wasm, &manifest, note, by).await?;
        self.log(
            project,
            Level::Info,
            "deploy",
            &format!("version {} is running", version.version),
        );
        // Ready before the first player needs it.
        self.get(project, Some(version.version)).await?;
        Ok(version)
    }

    pub async fn activate(
        self: &Arc<Self>,
        db: &PgPool,
        project: &ProjectId,
        version: Option<i32>,
    ) -> Result<()> {
        scripts::activate(db, project, version).await?;
        let text = match version {
            Some(v) => format!("version {v} is running"),
            None => "the script is off".into(),
        };
        self.log(project, Level::Info, "deploy", &text);
        self.get(project, version).await?;
        Ok(())
    }

    fn store(self: &Arc<Self>, script: &Loaded, source: &str) -> Store<State> {
        let state = State::new(self.clone(), script.project.clone(), source.to_owned(), MEMORY);
        let mut store = Store::new(&self.engine, state);
        store.limiter(|s| &mut s.limits);
        // Gives way at every slice instead of stopping: the time limit is a timeout outside.
        store.set_epoch_deadline(1);
        store.epoch_deadline_async_yield_and_update(1);
        store
    }

    /// Runs one call on the threads for scripts, in a fresh instance.
    async fn run(
        self: &Arc<Self>,
        script: &Arc<Loaded>,
        source: &str,
        work: Work,
    ) -> Result<String> {
        let permit = timeout(CALL_TIME, script.calls.acquire()).await;
        let Ok(Ok(_permit)) = permit else {
            self.log(&script.project, Level::Error, source, "too many calls at once");
            return Err(Error::ScriptFailed);
        };
        let (scripts, loaded) = (self.clone(), script.clone());
        let name = source.to_owned();
        let task = async move {
            let mut store = scripts.store(&loaded, &name);
            let s = loaded.code.instantiate_async(&mut store).await?;
            match work {
                Work::Describe => Ok(Ok(s.call_describe(&mut store).await?)),
                Work::Call { caller, body } => s.call_call(&mut store, &name, &caller, &body).await,
                Work::Hook { caller, body } => s.call_hook(&mut store, &name, &caller, &body).await,
            }
        };
        // `None` if the task panicked.
        let result = THREADS.spawn(timeout(CALL_TIME, task)).await.ok();
        self.explain(&script.project, source, result)?.map_err(refused)
    }

    /// Writes down why a script stopped, and keeps the details from players.
    fn explain<T>(
        &self,
        project: &ProjectId,
        source: &str,
        result: Option<Result<wasmtime::Result<T>, tokio::time::error::Elapsed>>,
    ) -> Result<T> {
        let why = match result {
            Some(Ok(Ok(v))) => return Ok(v),
            Some(Ok(Err(e))) => format!("stopped: {}", e.root_cause()),
            Some(Err(_)) => "stopped: it took too long".into(),
            None => "stopped unexpectedly".into(),
        };
        self.log(project, Level::Error, source, &why);
        Err(Error::ScriptFailed)
    }

    /// Calls a function the script offers.
    pub async fn call(
        self: &Arc<Self>,
        script: &Arc<Loaded>,
        name: &str,
        player: Option<&Player>,
        body: &Value,
    ) -> Result<Value> {
        if !script.manifest.functions.iter().any(|f| f == name) {
            return Err(Error::NotFound("function"));
        }
        let caller = json!({ "player": player.map(user_json) }).to_string();
        let work = Work::Call { caller, body: body.to_string() };
        let reply = self.run(script, name, work).await?;
        self.parse(script, name, &reply)
    }

    /// Runs a hook if the script has it. Returns what it left of `event`.
    pub async fn hook(
        self: &Arc<Self>,
        script: &Arc<Loaded>,
        name: &str,
        player: Option<&Player>,
        event: Value,
    ) -> Result<Value> {
        if !script.manifest.hooks.iter().any(|h| h == name) {
            return Ok(event);
        }
        let caller = json!({ "player": player.map(user_json) }).to_string();
        let work = Work::Hook { caller, body: event.to_string() };
        let reply = self.run(script, name, work).await?;
        self.parse(script, name, &reply)
    }

    fn parse(&self, script: &Loaded, source: &str, reply: &str) -> Result<Value> {
        let value = (reply.len() <= MAX_REPLY_BYTES).then(|| serde_json::from_str(reply).ok());
        value.flatten().ok_or_else(|| {
            self.log(&script.project, Level::Error, source, "the reply is not JSON of up to 1 MB");
            Error::ScriptFailed
        })
    }
}

enum Work {
    Describe,
    Call { caller: String, body: String },
    Hook { caller: String, body: String },
}

fn check(m: &Manifest) -> Result<(), String> {
    const HOOKS: [&str; 3] = ["before_register", "after_login", "before_save"];
    let kinds: Vec<&String> = m.rooms.iter().map(|r| &r.kind).collect();
    if let Some(bad) = m.functions.iter().chain(kinds.iter().copied()).find(|n| {
        n.is_empty()
            || n.len() > 64
            || !n.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    }) {
        return Err(format!("“{bad}” is not a valid name"));
    }
    if let Some(bad) = m.hooks.iter().find(|h| !HOOKS.contains(&h.as_str())) {
        return Err(format!("this server has no hook called {bad}"));
    }
    if m.rooms.iter().any(|r| r.tick_rate > 60) {
        return Err("rooms tick up to 60 times per second".into());
    }
    let twice = |names: Vec<&String>| {
        let mut seen = std::collections::HashSet::new();
        names.into_iter().find(|n| !seen.insert(*n)).cloned()
    };
    match twice(m.functions.iter().collect()).or(twice(m.hooks.iter().collect())).or(twice(kinds)) {
        Some(name) => Err(format!("“{name}” is defined twice")),
        None => Ok(()),
    }
}
