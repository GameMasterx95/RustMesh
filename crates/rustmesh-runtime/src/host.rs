//! What scripts can ask for. Everything is limited to their own project.
use crate::{Level, Scripts, user_json};
use rustmesh_core::{
    Error, ProjectId, players,
    storage::{self, Caller, Filter, Scope},
};
use rustmesh_realtime::ScriptRoom;
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;
use wasmtime::{StoreLimits, StoreLimitsBuilder, component::ResourceTable};
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};

wasmtime::component::bindgen!({
    path: "../rustmesh-sdk/wit",
    world: "script",
    imports: { default: async | trappable },
    exports: { default: async },
});

use rustmesh::script::host::{Host, Level as WitLevel};

pub struct State {
    wasi: WasiCtx,
    table: ResourceTable,
    pub limits: StoreLimits,
    scripts: Arc<Scripts>,
    project: ProjectId,
    /// Named in the log.
    pub source: String,
    pub room: Option<ScriptRoom>,
}

impl State {
    pub fn new(scripts: Arc<Scripts>, project: ProjectId, source: String, memory: usize) -> Self {
        Self {
            // The default gives no files, network, arguments, environment or terminal.
            wasi: WasiCtx::builder().build(),
            table: ResourceTable::new(),
            limits: StoreLimitsBuilder::new()
                .memory_size(memory)
                .table_elements(100_000)
                .instances(20)
                .memories(4)
                .tables(20)
                .trap_on_grow_failure(true)
                .build(),
            scripts,
            project,
            source,
            room: None,
        }
    }
}

impl WasiView for State {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView { ctx: &mut self.wasi, table: &mut self.table }
    }
}

fn failure(e: Error) -> Failure {
    let code = match &e {
        Error::Invalid { code, .. }
        | Error::Unauthorized { code, .. }
        | Error::Forbidden { code, .. }
        | Error::Conflict { code, .. } => (*code).to_owned(),
        Error::Refused { code, .. } => code.clone(),
        Error::NotFound(_) => "not_found".into(),
        _ => {
            tracing::error!(error = %e, "a script's request failed");
            return Failure { code: "internal".into(), message: "the server had a problem".into() };
        }
    };
    Failure { code, message: e.to_string() }
}

fn wrong(e: impl std::fmt::Display) -> Failure {
    Failure { code: "invalid_request".into(), message: e.to_string() }
}

fn text(v: &impl serde::Serialize) -> Result<String, Failure> {
    serde_json::to_string(v).map_err(wrong)
}

#[derive(Deserialize)]
struct ListFilter {
    owner: Option<String>,
    collection: Option<String>,
    contains: Option<Value>,
    before: Option<i64>,
    limit: Option<i64>,
}

impl State {
    async fn list(&mut self, filter: &str) -> Result<String, Failure> {
        let f: ListFilter = serde_json::from_str(filter).map_err(wrong)?;
        let scope = match f.owner.as_deref() {
            None => Scope::Project,
            Some("*") => Scope::Everyone,
            Some(id) => Scope::Player(id.parse().map_err(wrong)?),
        };
        let filter = Filter {
            collection: f.collection.as_deref(),
            key: None,
            contains: f.contains.as_ref(),
            before: f.before,
            limit: f.limit.unwrap_or(50),
        };
        let page = storage::list(&self.scripts.db, &self.project, Caller::Server, scope, filter);
        text(&page.await.map_err(failure)?)
    }

    async fn get(
        &mut self,
        owner: Option<String>,
        c: &str,
        k: &str,
    ) -> Result<Option<String>, Failure> {
        let owner = owner.map(|o| o.parse()).transpose().map_err(wrong)?;
        match storage::get(&self.scripts.db, &self.project, Caller::Server, owner, c, k).await {
            Ok(o) => Ok(Some(text(&o)?)),
            Err(Error::NotFound(_)) => Ok(None),
            Err(e) => Err(failure(e)),
        }
    }

    async fn batch(&mut self, operations: &str) -> Result<String, Failure> {
        let ops = serde_json::from_str(operations).map_err(wrong)?;
        let done = storage::apply(&self.scripts.db, &self.project, Caller::Server, ops).await;
        text(&done.map_err(failure)?)
    }

    async fn player(&mut self, id: &str) -> Result<Option<String>, Failure> {
        let id = id.parse().map_err(wrong)?;
        match players::get(&self.scripts.db, &self.project, id).await {
            Ok(p) => Ok(Some(user_json(&p).to_string())),
            Err(Error::NotFound(_)) => Ok(None),
            Err(e) => Err(failure(e)),
        }
    }

    fn update(&mut self, change: Value) -> Result<(), Failure> {
        let Some(room) = &mut self.room else { return Ok(()) };
        room.update(serde_json::from_value(change).map_err(wrong)?).map_err(failure)
    }
}

impl Host for State {
    async fn log(&mut self, level: WitLevel, message: String) -> wasmtime::Result<()> {
        let level = match level {
            WitLevel::Debug => Level::Debug,
            WitLevel::Info => Level::Info,
            WitLevel::Warn => Level::Warn,
            WitLevel::Error => Level::Error,
        };
        self.scripts.log(&self.project, level, &self.source, &message);
        Ok(())
    }

    async fn storage_get(
        &mut self,
        owner: Option<String>,
        collection: String,
        key: String,
    ) -> wasmtime::Result<Result<Option<String>, Failure>> {
        Ok(self.get(owner, &collection, &key).await)
    }

    async fn storage_list(&mut self, filter: String) -> wasmtime::Result<Result<String, Failure>> {
        Ok(self.list(&filter).await)
    }

    async fn storage_batch(&mut self, ops: String) -> wasmtime::Result<Result<String, Failure>> {
        Ok(self.batch(&ops).await)
    }

    async fn player_get(
        &mut self,
        id: String,
    ) -> wasmtime::Result<Result<Option<String>, Failure>> {
        Ok(self.player(&id).await)
    }

    async fn room_send(&mut self, op: u16, to: u16, data: Vec<u8>) -> wasmtime::Result<()> {
        if let Some(room) = &self.room
            && !room.send(op, to, &data)
        {
            let text = format!("message {op} was not sent: it is over 64 KB");
            self.scripts.log(&self.project, Level::Error, &self.source, &text);
        }
        Ok(())
    }

    async fn room_set_state(&mut self, changes: String) -> wasmtime::Result<Result<(), Failure>> {
        let changes = serde_json::from_str::<Value>(&changes).map_err(wrong);
        Ok(changes.and_then(|c| self.update(serde_json::json!({ "state": c }))))
    }

    async fn room_update(&mut self, changes: String) -> wasmtime::Result<Result<(), Failure>> {
        Ok(serde_json::from_str(&changes).map_err(wrong).and_then(|c| self.update(c)))
    }

    async fn room_kick(&mut self, slot: u16) -> wasmtime::Result<()> {
        if let Some(room) = &self.room {
            room.kick(slot);
        }
        Ok(())
    }

    async fn room_close(&mut self) -> wasmtime::Result<()> {
        if let Some(room) = &self.room {
            room.close();
        }
        Ok(())
    }
}
