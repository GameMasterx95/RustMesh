//! This server's part in a cluster. Everything about rooms goes through here, because a room
//! may be on another server. Alone, a server is a cluster of one.
use crate::{metrics::Metrics, replica};
use rustmesh_cluster::{
    Fingerprint, Identity, Link, Local, Net, NodeKey, Role,
    balance::{self, Candidate, Pings},
    local::{self, LocalFile},
    matchmaker::{Match, Matchmaker, Outcome},
    messages::{
        CreateRoom, JoinRoom, Linked, LogLine, PROTOCOL, RoomReport, Sessions, StandbyState,
        Status, ToMain, ToNode,
    },
    net::Incoming,
};
use rustmesh_core::{
    Error, ProjectId, Result, players, scripts as versions,
    storage::{self, Caller, ListFilter, Object, Op, Written},
    tokens::{Signer, Ticket, verify_ticket_from},
};
use rustmesh_realtime::{
    NewRoom, Online, Place, RoomDetails, RoomInfo, Rooms, Visitor, Which, contains,
};
use rustmesh_runtime::{Answer, Backend, Entry, ScriptedRoom, Scripts};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::{
    collections::{HashMap, HashSet},
    hash::{DefaultHasher, Hash, Hasher},
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{sync::watch, task::AbortHandle};
use uuid::Uuid;

/// The main server itself, among the servers that run rooms.
pub const MAIN: Uuid = Uuid::nil();
/// Without a good answer for this long, a server gets no more rooms.
const ALIVE: Duration = Duration::from_secs(5);
/// With automatic takeover, the main stops this long after losing the majority…
const LEASE: Duration = Duration::from_secs(6);
/// …nodes only then agree to another one…
const SILENCE: Duration = Duration::from_secs(12);
/// …and the standby asks them after this.
const TAKE_OVER_AFTER: Duration = Duration::from_secs(15);
const SEAT_HOLD: Duration = Duration::from_secs(30);

type Key = (ProjectId, Uuid);

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct ServerRow {
    pub id: Uuid,
    pub name: String,
    pub region: String,
    pub address: String,
    pub public_url: String,
    #[serde(skip)]
    pub fingerprint: Vec<u8>,
    pub capacity: i32,
    pub draining: bool,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Settings {
    pub name: String,
    pub region: String,
    pub hosts: bool,
    pub capacity: i32,
    pub ping_weight: f64,
    pub standby: Option<Uuid>,
    pub automatic: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            name: "Main".into(),
            region: String::new(),
            hosts: true,
            capacity: 10_000,
            ping_weight: 0.6,
            standby: None,
            automatic: false,
        }
    }
}

struct Server {
    row: ServerRow,
    link: Option<Link>,
    /// Without its rooms and logs, which are put away on arrival.
    status: Option<Status>,
    /// When the last call that got a good answer was made.
    ok: Option<Instant>,
    tried: bool,
    problem: Option<String>,
    rooms: HashMap<Key, RoomReport>,
    task: AbortHandle,
}

impl Server {
    fn is_up(&self) -> bool {
        self.ok.is_some_and(|t| t.elapsed() < ALIVE)
    }
}

/// Seats of a new room, counted until its players show up.
struct Expected {
    server: Uuid,
    seats: u32,
    until: Instant,
}

/// What a player in the matchmaker needs to enter a room.
#[derive(Clone)]
pub struct Waiting {
    pub visitor: Visitor,
    pub user: Value,
    pub script: Option<i32>,
}

pub struct Cluster {
    pub local: LocalFile,
    net: Net,
    database_url: String,
    /// Where this server's PostgreSQL finds the tunnel to the main's.
    door: (SocketAddr, String),
    key_file: PathBuf,
    db: PgPool,
    signer: Arc<Signer>,
    rooms: Arc<Rooms>,
    metrics: Arc<Metrics>,
    scripts: OnceLock<Arc<Scripts>>,
    tasks: Mutex<Vec<AbortHandle>>,
    /// Set when this server changed its role and has to start again.
    restart: watch::Sender<bool>,
    /// Set before `restart`, while the last answers are on their way.
    leaving: AtomicBool,
    started: Instant,

    // As the main.
    settings: RwLock<Settings>,
    servers: RwLock<HashMap<Uuid, Server>>,
    expected: Mutex<HashMap<Uuid, Expected>>,
    pub matchmaker: Matchmaker<Waiting>,

    // As a node.
    main: watch::Sender<Option<Link>>,
    heard: Mutex<Option<Instant>>,
    reported: Mutex<HashMap<Key, u64>>,
    standby_state: Mutex<StandbyState>,
    /// Seconds that the main has said that this server is not its standby.
    dismissed: AtomicU32,
}

pub struct Parts {
    pub net: Net,
    pub local: LocalFile,
    pub database_url: String,
    pub door: (SocketAddr, String),
    pub key_file: PathBuf,
    pub db: PgPool,
    pub signer: Arc<Signer>,
    pub rooms: Arc<Rooms>,
    pub metrics: Arc<Metrics>,
}

fn replaced() -> Error {
    Error::Conflict { code: "replaced", message: "another server is the main now" }
}

fn not_linked() -> Error {
    Error::forbidden("not_linked", "these servers are not linked")
}

fn unavailable(e: &Error) -> bool {
    e.status_and_code().1 == "server_unavailable"
}

impl Cluster {
    pub fn new(p: Parts) -> Arc<Self> {
        Arc::new(Self {
            local: p.local,
            net: p.net,
            database_url: p.database_url,
            door: p.door,
            key_file: p.key_file,
            db: p.db,
            signer: p.signer,
            rooms: p.rooms,
            metrics: p.metrics,
            scripts: OnceLock::new(),
            tasks: Mutex::default(),
            restart: watch::channel(false).0,
            leaving: AtomicBool::new(false),
            started: Instant::now(),
            settings: RwLock::default(),
            servers: RwLock::default(),
            expected: Mutex::default(),
            matchmaker: Matchmaker::default(),
            main: watch::channel(None).0,
            heard: Mutex::default(),
            reported: Mutex::default(),
            standby_state: Mutex::default(),
            dismissed: AtomicU32::new(0),
        })
    }

    pub fn identity(data_dir: &std::path::Path) -> Result<(Identity, LocalFile)> {
        let identity = Identity::load_or_create(&data_dir.join("cluster.key"))?;
        Ok((identity, LocalFile::open(&data_dir.join("cluster.json"))?))
    }

    /// The link key, read from the files of a server that may be running.
    pub fn read_key(data_dir: &std::path::Path) -> Result<String> {
        let identity = Identity::load_or_create(&data_dir.join("cluster.key"))?;
        let local = LocalFile::read(&data_dir.join("cluster.json"))?;
        Ok(NodeKey { fingerprint: identity.fingerprint, secret: local.secret }.to_string())
    }

    /// Runs `work` until this server stops or changes its role.
    fn spawn(self: &Arc<Self>, work: impl Future<Output = ()> + Send + 'static) -> AbortHandle {
        let handle = tokio::spawn(work).abort_handle();
        let mut tasks = self.tasks.lock().expect("no panics while locked");
        tasks.retain(|t| !t.is_finished());
        tasks.push(handle.clone());
        handle
    }

    pub async fn start(self: &Arc<Self>, scripts: Arc<Scripts>) -> Result<()> {
        let _ = self.scripts.set(scripts);
        let me = self.clone();
        self.spawn(async move {
            let net = me.net.clone();
            net.accept(|link| {
                let me = me.clone();
                async move {
                    let task = me.clone();
                    me.spawn(async move { task.answer_as_node(link).await });
                }
            })
            .await;
        });
        match self.local.node() {
            None => self.start_as_main().await,
            Some(node) => self.start_as_node(node).await,
        }
    }

    pub async fn stop(&self) {
        for task in self.tasks.lock().expect("no panics while locked").drain(..) {
            task.abort();
        }
        self.net.close().await;
    }

    /// Resolves when this server has to start again in another role.
    pub async fn wants_restart(&self) {
        let _ = self.restart.subscribe().wait_for(|r| *r).await;
    }

    fn restart_soon(&self) {
        self.leaving.store(true, Ordering::Relaxed);
        let restart = self.restart.clone();
        // Leaves time for the answer that announces it.
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            restart.send_replace(true);
        });
    }

    fn scripts(&self) -> &Arc<Scripts> {
        self.scripts.get().expect("set at the start")
    }

    fn servers(&self) -> RwLockReadGuard<'_, HashMap<Uuid, Server>> {
        self.servers.read().expect("no panics while locked")
    }

    fn servers_mut(&self) -> RwLockWriteGuard<'_, HashMap<Uuid, Server>> {
        self.servers.write().expect("no panics while locked")
    }

    fn expected(&self) -> MutexGuard<'_, HashMap<Uuid, Expected>> {
        self.expected.lock().expect("no panics while locked")
    }

    pub fn settings(&self) -> Settings {
        self.settings.read().expect("no panics while locked").clone()
    }

    pub fn is_node(&self) -> bool {
        matches!(self.local.get().role, Role::Node(_))
    }

    // Being the main -------------------------------------------------------------------

    async fn start_as_main(self: &Arc<Self>) -> Result<()> {
        self.load_settings().await?;
        if self.settings().standby.is_some() {
            replica::refresh_offer(&self.db).await?;
        }
        let rows: Vec<ServerRow> =
            sqlx::query_as("SELECT * FROM servers").fetch_all(&self.db).await?;
        rows.into_iter().for_each(|row| self.tend(row));
        let me = self.clone();
        self.spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                me.make_matches().await;
            }
        });
        Ok(())
    }

    async fn load_settings(&self) -> Result<()> {
        let settings = sqlx::query_as("SELECT * FROM cluster_settings").fetch_optional(&self.db);
        let settings = settings.await?.unwrap_or_default();
        *self.settings.write().expect("no panics while locked") = settings;
        Ok(())
    }

    fn majority_answers(&self) -> bool {
        let servers = self.servers();
        let answer = servers.values().filter(|s| s.ok.is_some_and(|t| t.elapsed() < LEASE)).count();
        answer + 1 > servers.len().div_ceil(2)
    }

    /// Whether this server may use the data: false on nodes, and on a main that was replaced
    /// or could have been.
    pub fn is_serving(&self) -> bool {
        let local = self.local.get();
        if local.replaced || matches!(local.role, Role::Node(_)) {
            return false;
        }
        drop(local);
        if self.settings().automatic {
            // An older main needs up to a lease to notice that it lost its place.
            return self.started.elapsed() > LEASE + Duration::from_secs(1)
                && self.majority_answers();
        }
        // Gives the others a chance to say that there is a newer main.
        let servers = self.servers();
        servers.values().all(|s| s.tried) || self.started.elapsed() > Duration::from_secs(6)
    }

    pub fn check_serving(&self) -> Result<()> {
        if self.is_serving() { Ok(()) } else { Err(Error::NotMain) }
    }

    fn cluster_info(&self) -> local::Cluster {
        let settings = self.settings();
        let servers = self.servers();
        let standby = settings.standby.and_then(|id| servers.get(&id));
        local::Cluster {
            name: settings.name,
            main: self.net.fingerprint(),
            ticket_key: self.signer.public_key(),
            standby: standby.and_then(|s| Fingerprint::from_slice(&s.row.fingerprint)),
            automatic: settings.automatic,
        }
    }

    /// Keeps a node connected and informed for as long as it is in the list.
    fn tend(self: &Arc<Self>, row: ServerRow) {
        let (id, weak) = (row.id, Arc::downgrade(self));
        let task = self.spawn(async move { Self::tend_loop(weak, id).await });
        let server = Server {
            row,
            link: None,
            status: None,
            ok: None,
            tried: false,
            problem: None,
            rooms: HashMap::new(),
            task,
        };
        self.servers_mut().insert(id, server);
    }

    async fn tend_loop(me: Weak<Self>, id: Uuid) {
        let mut link: Option<Link> = None;
        let mut everything = true;
        loop {
            let Some(me) = me.upgrade() else { return };
            // Not in the list yet, right after `tend`.
            let Some(row) = me.servers().get(&id).map(|s| s.row.clone()) else {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            };
            let sent = Instant::now();
            let result = me.check_on(&row, &mut link, &mut everything).await;
            if !me.note(id, link.clone(), sent, result, &mut everything) {
                return;
            }
            drop(me);
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    /// Writes down how a call to a node went. Returns false if it is no longer in the list.
    fn note(
        &self,
        id: Uuid,
        link: Option<Link>,
        sent: Instant,
        result: Result<Status>,
        everything: &mut bool,
    ) -> bool {
        let mut servers = self.servers_mut();
        let Some(s) = servers.get_mut(&id) else { return false };
        s.tried = true;
        s.link = link;
        match result {
            Ok(status) => {
                s.ok = Some(sent);
                s.problem = None;
                let complete = std::mem::replace(everything, false);
                let logs = Self::absorb(s, status, complete);
                drop(servers);
                for line in logs {
                    if let Ok(entry) = serde_json::from_value::<Entry>(line.entry) {
                        self.scripts().add_log(&line.project, entry);
                    }
                }
            }
            Err(e) => {
                s.problem = Some(e.to_string());
                drop(servers);
                if e.status_and_code().1 == "replaced" && !self.local.get().replaced {
                    tracing::error!("another server took over: this one stops serving");
                    let _ = self.local.change(|l| l.replaced = true);
                    self.rooms.close_all();
                }
            }
        }
        true
    }

    async fn check_on(
        self: &Arc<Self>,
        row: &ServerRow,
        link: &mut Option<Link>,
        everything: &mut bool,
    ) -> Result<Status> {
        if link.as_ref().is_none_or(|l| !l.is_open()) {
            let peer = Fingerprint::from_slice(&row.fingerprint).ok_or_else(not_linked)?;
            let new = self.net.connect(&row.address, peer).await?;
            let (me, calls) = (self.clone(), new.clone());
            self.spawn(async move { me.answer_as_main(calls).await });
            *link = Some(new);
            *everything = true;
        }
        let link = link.as_ref().expect("just connected");
        let term = self.local.get().term;
        let ask = ToNode::Status { term, cluster: self.cluster_info(), everything: *everything };
        link.call(&ask, Duration::from_secs(3)).await
    }

    fn absorb(s: &mut Server, mut status: Status, complete: bool) -> Vec<LogLine> {
        if complete {
            s.rooms.clear();
        }
        for report in status.changed.drain(..) {
            s.rooms.insert((report.project.clone(), report.room.info.id), report);
        }
        for key in status.gone.drain(..) {
            s.rooms.remove(&key);
        }
        let logs = std::mem::take(&mut status.logs);
        s.status = Some(status);
        logs
    }

    /// Answers what nodes ask of the main.
    async fn answer_as_main(self: Arc<Self>, link: Link) {
        while let Some(call) = link.next().await {
            let (me, peer) = (self.clone(), link.peer);
            tokio::spawn(async move {
                let Ok(ask) = serde_json::from_slice::<ToMain>(&call.header) else { return };
                if let Err(e) = me.check_serving() {
                    return call.reply(Err::<(), _>(e), &[]).await;
                }
                match ask {
                    ToMain::Script { project, version } => {
                        match versions::load(&me.db, &project, version).await {
                            Ok((wasm, manifest)) => call.reply(Ok(manifest), &wasm).await,
                            Err(e) => call.reply(Err::<(), _>(e), &[]).await,
                        }
                    }
                    ToMain::Database => {
                        let allowed = me.cluster_info().standby == Some(peer);
                        if allowed && let Err(e) = me.lend_database(call).await {
                            tracing::warn!("the standby's connection to the data ended: {e}");
                        }
                    }
                    other => call.reply(me.look_up(other).await, &[]).await,
                }
            });
        }
    }

    async fn look_up(&self, ask: ToMain) -> Result<Value> {
        fn to_value(v: impl Serialize) -> Result<Value> {
            serde_json::to_value(v).map_err(Error::internal)
        }
        match ask {
            ToMain::Get { project, owner, collection, key } => to_value(
                storage::get(&self.db, &project, Caller::Server, owner, &collection, &key).await?,
            ),
            ToMain::List { project, filter } => {
                to_value(storage::list_for_server(&self.db, &project, &filter).await?)
            }
            ToMain::Apply { project, ops } => {
                to_value(storage::apply(&self.db, &project, Caller::Server, ops).await?)
            }
            ToMain::Player { project, id } => {
                Ok(rustmesh_runtime::user_json(&players::get(&self.db, &project, id).await?))
            }
            ToMain::SessionOpen { project, session } => {
                Ok(json!(players::session_open(&self.db, &project, session).await?))
            }
            ToMain::Script { .. } | ToMain::Database => Err(not_linked()),
        }
    }

    async fn lend_database(&self, call: Incoming) -> Result<()> {
        let (host, port) = replica::database_address(&self.database_url)?;
        let db = tokio::net::TcpStream::connect((host, port)).await;
        let mut db = db.map_err(Error::internal)?;
        let mut other = tokio::io::join(call.receive, call.send);
        tokio::io::copy_bidirectional(&mut db, &mut other).await.map_err(Error::internal)?;
        Ok(())
    }

    // Managing the list ------------------------------------------------------------------

    /// Links another server, which has to show the key it was given.
    pub async fn add_server(self: &Arc<Self>, mut row: ServerRow, key: &str) -> Result<Uuid> {
        let key = NodeKey::parse(key)?;
        if key.fingerprint == self.net.fingerprint() {
            return Err(Error::invalid("invalid_node_key", "that key is of this same server"));
        }
        row.fingerprint = key.fingerprint.0.to_vec();
        let link = self.net.connect(&row.address, key.fingerprint).await?;
        let ask = ToNode::Link {
            secret: key.secret,
            protocol: PROTOCOL,
            id: row.id,
            term: self.local.get().term,
            cluster: self.cluster_info(),
        };
        let known: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM servers WHERE fingerprint = $1)")
                .bind(&row.fingerprint)
                .fetch_one(&self.db)
                .await?;
        if known {
            return Err(Error::Conflict { code: "already_linked", message: "it is already here" });
        }
        let _: Linked = link.call(&ask, Duration::from_secs(5)).await?;
        link.close();
        sqlx::query(
            "INSERT INTO servers (id, name, region, address, public_url, fingerprint, capacity)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(row.id)
        .bind(&row.name)
        .bind(&row.region)
        .bind(&row.address)
        .bind(&row.public_url)
        .bind(&row.fingerprint)
        .bind(row.capacity)
        .execute(&self.db)
        .await?;
        let id = row.id;
        self.tend(row);
        Ok(id)
    }

    pub async fn update_server(&self, row: &ServerRow) -> Result<()> {
        let done = sqlx::query(
            "UPDATE servers SET name = $2, region = $3, address = $4, public_url = $5,
                 capacity = $6, draining = $7 WHERE id = $1",
        )
        .bind(row.id)
        .bind(&row.name)
        .bind(&row.region)
        .bind(&row.address)
        .bind(&row.public_url)
        .bind(row.capacity)
        .bind(row.draining)
        .execute(&self.db)
        .await?;
        if done.rows_affected() == 0 {
            return Err(Error::NotFound("server"));
        }
        if let Some(s) = self.servers_mut().get_mut(&row.id) {
            if s.row.address != row.address
                && let Some(link) = s.link.take()
            {
                link.close();
            }
            s.row = ServerRow { fingerprint: s.row.fingerprint.clone(), ..row.clone() };
        }
        Ok(())
    }

    pub fn server_row(&self, id: Uuid) -> Result<ServerRow> {
        self.servers().get(&id).map(|s| s.row.clone()).ok_or(Error::NotFound("server"))
    }

    /// Unlinks a server. Its rooms end, and it goes back to its own projects.
    pub async fn remove_server(&self, id: Uuid) -> Result<()> {
        self.server_row(id)?;
        if self.settings().standby == Some(id) {
            self.set_standby(None).await?;
        }
        let link = self.servers().get(&id).and_then(|s| s.link.clone());
        if let Some(link) = link {
            // If it is off, it stays waiting for a main that no longer calls; it can be told
            // to leave from its own console.
            let _ = link.call::<()>(&ToNode::Unlink, Duration::from_secs(5)).await;
        }
        sqlx::query("DELETE FROM servers WHERE id = $1").bind(id).execute(&self.db).await?;
        if let Some(s) = self.servers_mut().remove(&id) {
            s.task.abort();
        }
        if self.servers().len() < 2 && self.settings().automatic {
            self.set_automatic(false).await?;
        }
        Ok(())
    }

    pub async fn save_settings(&self, s: &Settings) -> Result<()> {
        sqlx::query(
            "INSERT INTO cluster_settings (name, region, hosts, capacity, ping_weight, standby, automatic)
             VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT (only_row) DO UPDATE SET name = $1,
                 region = $2, hosts = $3, capacity = $4, ping_weight = $5, standby = $6, automatic = $7",
        )
        .bind(&s.name)
        .bind(&s.region)
        .bind(s.hosts)
        .bind(s.capacity)
        .bind(s.ping_weight)
        .bind(s.standby)
        .bind(s.automatic)
        .execute(&self.db)
        .await?;
        self.load_settings().await
    }

    /// Chooses which server keeps a copy of the data, or none. Also starts the copy again.
    pub async fn set_standby(&self, id: Option<Uuid>) -> Result<()> {
        let call = async |id: Uuid, ask: ToNode| {
            let link = self.servers().get(&id).filter(|s| s.is_up()).and_then(|s| s.link.clone());
            let link =
                link.ok_or_else(|| Error::Unavailable("that server is not connected".into()))?;
            link.call::<()>(&ask, Duration::from_secs(60)).await
        };
        if let Some(id) = id {
            self.server_row(id)?;
        }
        if let Some(old) = self.settings().standby {
            let stopped = call(old, ToNode::StopStandby).await;
            if id == Some(old) {
                stopped?;
            }
            replica::withdraw(&self.db).await?;
        }
        let mut next = Settings { standby: None, automatic: false, ..self.settings() };
        self.save_settings(&next).await?;
        let Some(id) = id else { return Ok(()) };
        // First the list of who may read the database, and then the one who reads it.
        next.standby = Some(id);
        self.save_settings(&next).await?;
        let begin = async {
            let offer = replica::offer(&self.db, self.signer.seed()).await?;
            call(id, ToNode::StartStandby(offer)).await
        };
        if let Err(e) = begin.await {
            replica::withdraw(&self.db).await?;
            self.save_settings(&Settings { standby: None, ..next }).await?;
            return Err(e);
        }
        Ok(())
    }

    pub async fn set_automatic(&self, on: bool) -> Result<()> {
        let settings = self.settings();
        if on && (settings.standby.is_none() || self.servers().len() < 2) {
            return Err(Error::Conflict {
                code: "three_servers_needed",
                message: "automatic takeover needs a standby and at least one more server",
            });
        }
        self.save_settings(&Settings { automatic: on, ..settings }).await
    }

    // Rooms, wherever they are -------------------------------------------------------------

    fn candidates(&self) -> Vec<Candidate> {
        let settings = self.settings();
        let mut expected = self.expected();
        expected.retain(|_, e| e.until > Instant::now());
        // A room counts for its players or for those expected, whichever is more.
        let busy = |server: Uuid, rooms: &mut dyn Iterator<Item = (Uuid, usize)>| {
            let mut left: HashMap<Uuid, u32> = expected
                .iter()
                .filter(|(_, e)| e.server == server)
                .map(|(room, e)| (*room, e.seats))
                .collect();
            let seen: u32 =
                rooms.map(|(id, n)| (n as u32).max(left.remove(&id).unwrap_or(0))).sum();
            seen + left.values().sum::<u32>()
        };
        let mut list = Vec::new();
        if settings.hosts {
            let rooms = self.rooms.everything();
            list.push(Candidate {
                id: MAIN,
                capacity: settings.capacity as u32,
                players: busy(MAIN, &mut rooms.iter().map(|r| (r.1.info.id, r.1.info.players))),
                load: self.metrics.load(),
            });
        }
        for s in self.servers().values() {
            let Some(status) = &s.status else { continue };
            // The standby stays free, because it restarts when it takes over.
            if !s.is_up() || s.row.draining || settings.standby == Some(s.row.id) {
                continue;
            }
            let rooms = &mut s.rooms.values().map(|r| (r.room.info.id, r.room.info.players));
            let memory = status.memory as f64 / status.memory_total.max(1) as f64;
            list.push(Candidate {
                id: s.row.id,
                capacity: s.row.capacity as u32,
                players: busy(s.row.id, rooms),
                load: (status.cpu / 100.0).max(memory),
            });
        }
        list
    }

    /// Servers that games should measure, with their addresses. `null` is this one.
    pub fn hosting(&self) -> Value {
        let settings = self.settings();
        let candidates: HashSet<Uuid> = self.candidates().iter().map(|c| c.id).collect();
        let mut list = Vec::new();
        if candidates.contains(&MAIN) {
            list.push(json!({ "id": MAIN, "name": settings.name, "region": settings.region, "url": null }));
        }
        for s in self.servers().values().filter(|s| candidates.contains(&s.row.id)) {
            let r = &s.row;
            list.push(
                json!({ "id": r.id, "name": r.name, "region": r.region, "url": r.public_url }),
            );
        }
        json!({ "servers": list })
    }

    fn link_to(&self, server: Uuid) -> Result<(Link, String)> {
        let servers = self.servers();
        let s = servers.get(&server).ok_or(Error::NotFound("server"))?;
        let link = s.link.clone().filter(|_| s.is_up());
        let link = link.ok_or_else(|| Error::Unavailable("that server does not answer".into()))?;
        Ok((link, s.row.public_url.clone()))
    }

    /// Creates a room on the best server for these players. Returns its public address, or
    /// `None` if it is this one.
    pub async fn create_room(
        self: &Arc<Self>,
        mut ask: CreateRoom,
        pings: &[Pings],
        seats: u32,
    ) -> Result<(RoomInfo, Option<String>)> {
        let mut candidates = self.candidates();
        let mut last = Error::Conflict { code: "servers_full", message: "every server is full" };
        // The next best ones, if the best fails to answer.
        for _ in 0..4 {
            let weight = self.settings().ping_weight;
            let Some(server) = balance::choose(&candidates, pings, seats, weight) else { break };
            let place = Place::new();
            if self.locate(&ask.project, Which::Code(&place.code)).is_ok() {
                continue;
            }
            (ask.id, ask.code) = (place.id, place.code);
            let result = if server == MAIN {
                self.create_here(ask.clone()).await.map(|r| (r, None))
            } else {
                match self.link_to(server) {
                    Ok((link, url)) => link
                        .call(&ToNode::Create(ask.clone()), Duration::from_secs(10))
                        .await
                        .map(|r| (r, Some(url))),
                    Err(e) => Err(e),
                }
            };
            match result {
                Ok((room, url)) => {
                    let until = Instant::now() + SEAT_HOLD;
                    self.expected().insert(room.id, Expected { server, seats, until });
                    if let Some(s) = self.servers_mut().get_mut(&server) {
                        // Known at once, before the node reports it.
                        let details = RoomDetails { info: room.clone(), members: Vec::new() };
                        let key = (ask.project.clone(), room.id);
                        s.rooms.entry(key).or_insert(RoomReport {
                            project: ask.project.clone(),
                            room: details,
                            listed: false,
                            free: false,
                        });
                    }
                    return Ok((room, url));
                }
                Err(e) if unavailable(&e) || e.status_and_code().1 == "server_busy" => {
                    candidates.retain(|c| c.id != server);
                    last = e;
                }
                Err(e) => return Err(e),
            }
        }
        Err(last)
    }

    async fn create_here(&self, ask: CreateRoom) -> Result<RoomInfo> {
        let place = Some(Place { id: ask.id, code: ask.code });
        if ask.new.kind.is_none() {
            return self.rooms.create(&ask.project, place, &ask.visitor, ask.new);
        }
        let script = self.scripts().get(&ask.project, ask.script).await?;
        let script = script.ok_or(Error::NotFound("kind of room"))?;
        let wanted = ScriptedRoom { place, user: &ask.user, visitor: &ask.visitor, new: ask.new };
        self.scripts().create_room(&script, &self.rooms, &ask.project, wanted).await
    }

    /// Finds the server that has a room.
    fn locate(&self, project: &ProjectId, which: Which<'_>) -> Result<(Uuid, Uuid)> {
        let code = match which {
            Which::Id(id) if self.rooms.has(project, id) => return Ok((MAIN, id)),
            Which::Id(_) => None,
            Which::Code(code) => match self.rooms.id_of(project, code) {
                Ok(id) => return Ok((MAIN, id)),
                Err(_) => Some(code.trim().to_ascii_uppercase()),
            },
        };
        let servers = self.servers();
        let found = servers.values().filter(|s| s.is_up()).find_map(|s| {
            let id = match (which, &code) {
                (Which::Id(id), _) => s.rooms.contains_key(&(project.clone(), id)).then_some(id),
                (_, Some(code)) => s
                    .rooms
                    .values()
                    .find(|r| r.project == *project && r.room.info.code == *code)
                    .map(|r| r.room.info.id),
                _ => None,
            };
            Some((s.row.id, id?))
        });
        found.ok_or(Error::NotFound("room"))
    }

    /// Holds a seat in a room, on whichever server it is.
    pub async fn join_room(
        &self,
        project: &ProjectId,
        which: Which<'_>,
        visitor: Visitor,
        password: Option<String>,
    ) -> Result<(RoomInfo, Option<String>)> {
        let (server, room) = self.locate(project, which)?;
        let ask = JoinRoom { project: project.clone(), room, visitor, password };
        if server == MAIN {
            return Ok((self.join_here(ask).await?, None));
        }
        let (link, url) = self.link_to(server)?;
        Ok((link.call(&ToNode::Join(ask), Duration::from_secs(10)).await?, Some(url)))
    }

    async fn join_here(&self, ask: JoinRoom) -> Result<RoomInfo> {
        let JoinRoom { project, room, visitor, password } = ask;
        // First what the server checks by itself, so that a wrong password never reaches the
        // script.
        self.rooms.check(&project, room, &visitor, password.as_deref())?;
        if let Some(script) = self.rooms.script_of(&project, Which::Id(room))? {
            script.admit(&visitor).await?;
        }
        self.rooms.reserve(&project, Which::Id(room), &visitor, password.as_deref())
    }

    pub fn list_rooms(
        &self,
        project: &ProjectId,
        wanted: Option<&Value>,
        unavailable_too: bool,
        limit: usize,
    ) -> Vec<RoomInfo> {
        let limit = limit.clamp(1, 100);
        let mut list = self.rooms.list(project, wanted, unavailable_too, limit);
        for s in self.servers().values().filter(|s| s.is_up()) {
            let rooms = s.rooms.values().filter(|r| {
                r.project == *project
                    && r.listed
                    && (unavailable_too || r.free)
                    && wanted
                        .is_none_or(|w| contains(&Value::Object(r.room.info.metadata.clone()), w))
            });
            list.extend(rooms.map(|r| r.room.info.clone()));
        }
        list.sort_by_key(|r| std::cmp::Reverse(r.id));
        list.truncate(limit);
        list
    }

    /// Every room with people inside, and the name of its server.
    pub fn room_details(&self, project: &ProjectId) -> Vec<Value> {
        let named = |r: &RoomDetails, server: &str| {
            let mut v = json!(r);
            v["server"] = json!(server);
            v
        };
        let main = self.settings().name;
        let mut list: Vec<(Uuid, Value)> =
            self.rooms.details(project).iter().map(|r| (r.info.id, named(r, &main))).collect();
        for s in self.servers().values().filter(|s| s.is_up()) {
            let rooms = s.rooms.values().filter(|r| r.project == *project);
            let rooms = rooms.filter(|r| !r.room.members.is_empty());
            list.extend(rooms.map(|r| (r.room.info.id, named(&r.room, &s.row.name))));
        }
        list.sort_by_key(|(id, _)| std::cmp::Reverse(*id));
        list.into_iter().map(|(_, v)| v).collect()
    }

    pub fn online(&self) -> HashMap<String, Online> {
        let mut all = self.rooms.online();
        for s in self.servers().values().filter(|s| s.is_up()) {
            for r in s.rooms.values().filter(|r| !r.room.members.is_empty()) {
                let o = all.entry(r.project.to_string()).or_default();
                o.rooms += 1;
                o.players += r.room.members.iter().filter(|m| m.connected).count();
            }
        }
        all
    }

    pub async fn close_room(&self, project: &ProjectId, room: Uuid) -> Result<()> {
        let (server, room) = self.locate(project, Which::Id(room))?;
        if server == MAIN {
            return self.rooms.close(project, room);
        }
        let ask = ToNode::CloseRoom { project: project.clone(), room };
        self.link_to(server)?.0.call(&ask, Duration::from_secs(5)).await
    }

    pub async fn kick(&self, project: &ProjectId, room: Uuid, player: Uuid) -> Result<()> {
        let (server, room) = self.locate(project, Which::Id(room))?;
        if server == MAIN {
            return self.rooms.kick(project, room, player);
        }
        let ask = ToNode::Kick { project: project.clone(), room, player };
        self.link_to(server)?.0.call(&ask, Duration::from_secs(5)).await
    }

    /// Tells every node, without waiting for them.
    fn tell_all(&self, ask: &ToNode) {
        let links: Vec<Link> = self.servers().values().filter_map(|s| s.link.clone()).collect();
        for link in links {
            let ask = ask.clone();
            tokio::spawn(async move { link.call::<()>(&ask, Duration::from_secs(5)).await });
        }
    }

    pub fn sign_out(&self, project: &ProjectId, player: Uuid, sessions: Sessions) {
        self.matchmaker.cancel(project, player);
        self.rooms.sign_out(project, player, |s| sessions.includes(s));
        self.tell_all(&ToNode::SignOut { project: project.clone(), player, sessions });
    }

    pub fn close_project(&self, project: &ProjectId) {
        self.rooms.close_project(project);
        self.tell_all(&ToNode::CloseProject { project: project.clone() });
    }

    /// Checks a ticket, which on a node was signed by the main.
    pub fn verify_ticket(&self, project: &ProjectId, token: &str) -> Result<Ticket> {
        match &self.local.get().role {
            Role::Main => self.signer.verify_ticket(project, token),
            Role::Node(n) => verify_ticket_from(&n.cluster.ticket_key, project, token),
        }
    }

    pub async fn session_open(&self, project: &ProjectId, session: Uuid) -> bool {
        let open = if self.is_node() {
            self.ask_main(ToMain::SessionOpen { project: project.clone(), session }).await
        } else {
            players::session_open(&self.db, project, session).await
        };
        // Matches go on while the main is away.
        open.unwrap_or(true)
    }

    // Matchmaking ----------------------------------------------------------------------------

    async fn make_matches(self: &Arc<Self>) {
        for m in self.matchmaker.form(Instant::now()) {
            let me = self.clone();
            tokio::spawn(async move { me.make_match(m).await });
        }
    }

    async fn make_match(self: &Arc<Self>, m: Match<Waiting>) {
        let tickets: Vec<Uuid> = m.players.iter().map(|(id, _)| *id).collect();
        let first = &m.players[0].1;
        let mut metadata = serde_json::Map::new();
        metadata.insert("match".into(), m.wanted.same.clone());
        let new = NewRoom {
            max_players: m.wanted.max_players,
            private: true,
            metadata,
            kind: m.wanted.kind.clone(),
            params: m.wanted.params.clone(),
            ..NewRoom::default()
        };
        let ask = CreateRoom {
            project: m.project.clone(),
            id: Uuid::nil(),
            code: String::new(),
            user: first.user.clone(),
            visitor: first.visitor.clone(),
            new,
            script: first.script,
        };
        let seats = m.players.len() as u32;
        let (room, url) = match self.create_room(ask, &m.pings, seats).await {
            Ok(r) => r,
            Err(e) => {
                let (status, code) = e.status_and_code();
                tracing::warn!("a match could not start: {e}");
                if status == 503 || code == "servers_full" || code == "server_busy" {
                    // Not their fault, and it may pass.
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    return self.matchmaker.release(&tickets);
                }
                let outcome: Outcome = Err((code.to_owned(), e.to_string()));
                return tickets.iter().for_each(|t| self.matchmaker.finish(*t, outcome.clone()));
            }
        };
        for (i, (ticket, w)) in m.players.iter().enumerate() {
            let player = w.visitor.player;
            // The creator already has a seat.
            let seat = if i == 0 {
                Ok(())
            } else {
                let join = self.join_room(&m.project, Which::Id(room.id), w.visitor.clone(), None);
                join.await.map(|_| ())
            };
            let entry = seat.and_then(|()| self.entry(&m.project, &room, url.as_deref(), player));
            let outcome = entry.map_err(|e| (e.status_and_code().1.to_owned(), e.to_string()));
            self.matchmaker.finish(*ticket, outcome);
        }
    }

    /// What a game needs to enter a room.
    pub fn entry(
        &self,
        project: &ProjectId,
        room: &RoomInfo,
        url: Option<&str>,
        player: Uuid,
    ) -> Result<Value> {
        let ticket = self.signer.issue_ticket(project, room.id, player)?;
        Ok(json!({ "room": room, "ticket": ticket, "server": url }))
    }

    // Being a node ------------------------------------------------------------------------------

    async fn start_as_node(self: &Arc<Self>, node: local::Node) -> Result<()> {
        let (door, links) = (self.door.0, self.main.subscribe());
        self.spawn(async move {
            if let Err(e) = replica::carry(door, links).await {
                tracing::error!("the door to the main's data did not open: {e}");
            }
        });
        if let Some(s) = node.standby {
            let me = self.clone();
            self.spawn(async move {
                if let Err(e) = replica::resume(&me.database_url, &s).await {
                    tracing::error!("the copy of the main's data did not start: {e}");
                }
            });
        }
        let me = self.clone();
        self.spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                me.watch_the_main().await;
            }
        });
        Ok(())
    }

    /// The connection to the main, waiting a little if it is being restored.
    async fn main_link(&self) -> Option<Link> {
        let mut links = self.main.subscribe();
        let open = links.wait_for(|l| l.as_ref().is_some_and(Link::is_open));
        let link = tokio::time::timeout(Duration::from_secs(4), open).await.ok()?.ok()?;
        link.clone()
    }

    async fn ask_main<T: serde::de::DeserializeOwned>(&self, ask: ToMain) -> Result<T> {
        Ok(self.ask_main_with_body(ask).await?.0)
    }

    async fn ask_main_with_body<T: serde::de::DeserializeOwned>(
        &self,
        ask: ToMain,
    ) -> Result<(T, Vec<u8>)> {
        let link = self.main_link().await;
        let link = link.ok_or_else(|| Error::Unavailable("the main server is away".into()))?;
        link.call_with_body(&ask, Duration::from_secs(20)).await
    }

    fn silence(&self) -> Duration {
        let heard = *self.heard.lock().expect("no panics while locked");
        heard.unwrap_or(self.started).elapsed()
    }

    /// Answers calls from the main, from the standby, or from whoever wants to link us.
    async fn answer_as_node(self: Arc<Self>, link: Link) {
        while let Some(call) = link.next().await {
            let (me, link) = (self.clone(), link.clone());
            tokio::spawn(async move {
                let Ok(ask) = serde_json::from_slice::<ToNode>(&call.header) else { return };
                let result = me.obey(ask, &link).await;
                call.reply(result, &[]).await;
            });
        }
    }

    async fn obey(self: &Arc<Self>, ask: ToNode, link: &Link) -> Result<Value> {
        fn done(r: Result<()>) -> Result<Value> {
            r.map(|()| Value::Null)
        }
        fn to_value(v: impl Serialize) -> Result<Value> {
            serde_json::to_value(v).map_err(Error::internal)
        }
        if self.leaving.load(Ordering::Relaxed) {
            return Err(Error::Unavailable("it is starting again in its new role".into()));
        }
        match ask {
            ToNode::Link { secret, protocol, id, term, cluster } => {
                return self.accept_link(link, secret, protocol, id, term, cluster);
            }
            ToNode::Status { term, cluster, everything } => {
                self.accept_main(link, term, cluster)?;
                return to_value(self.report(everything));
            }
            _ => {}
        }
        let node = self.local.node().ok_or_else(not_linked)?;
        match ask {
            // Only the standby has reasons to ask these.
            ToNode::Heard | ToNode::Vote { .. } if node.cluster.standby != Some(link.peer) => {
                return Err(not_linked());
            }
            ToNode::Heard => return Ok(json!(self.silence().as_secs())),
            ToNode::Vote { term } => return Ok(json!(self.vote(term)?)),
            _ if node.cluster.main != link.peer => return Err(replaced()),
            _ => {}
        }
        match ask {
            ToNode::Create(ask) => to_value(self.create_here(ask).await?),
            ToNode::Join(ask) => to_value(self.join_here(ask).await?),
            ToNode::SignOut { project, player, sessions } => {
                self.rooms.sign_out(&project, player, |s| sessions.includes(s));
                Ok(Value::Null)
            }
            ToNode::CloseRoom { project, room } => done(self.rooms.close(&project, room)),
            ToNode::CloseProject { project } => {
                self.rooms.close_project(&project);
                Ok(Value::Null)
            }
            ToNode::Kick { project, room, player } => done(self.rooms.kick(&project, room, player)),
            ToNode::StartStandby(s) => {
                let door = &self.door;
                if let Err(e) = replica::start(&self.database_url, &s, &door.1, door.0.port()).await
                {
                    let _ = replica::stop(&self.database_url, &s).await;
                    return Err(Error::Unavailable(format!("the copy could not start: {e}")));
                }
                self.change_node(|n| n.standby = Some(s))?;
                Ok(Value::Null)
            }
            ToNode::StopStandby => done(self.stop_standby().await),
            ToNode::Unlink => done(self.leave().await),
            _ => Err(not_linked()),
        }
    }

    fn accept_link(
        &self,
        link: &Link,
        secret: [u8; 32],
        protocol: u32,
        id: Uuid,
        term: u64,
        cluster: local::Cluster,
    ) -> Result<Value> {
        let local = self.local.get().clone();
        // Of random values this long, the time a comparison takes says nothing useful.
        if secret != local.secret || cluster.main != link.peer {
            return Err(Error::invalid("invalid_node_key", "the link key is not valid"));
        }
        if protocol != PROTOCOL {
            return Err(Error::Conflict {
                code: "different_version",
                message: "both servers need the same version of RustMesh",
            });
        }
        if matches!(local.role, Role::Node(_)) {
            let message = "that server belongs to another cluster";
            return Err(Error::Conflict { code: "already_linked", message });
        }
        if !self.servers().is_empty() && !local.replaced {
            let message = "that server has servers of its own";
            return Err(Error::Conflict { code: "has_servers", message });
        }
        tracing::info!("now a node of {}", cluster.name);
        self.local.change(|l| {
            let node = local::Node { id, cluster, voted: 0, standby: None };
            // A new key, because this one has been used.
            *l = Local {
                secret: rustmesh_core::ids::random_bytes(),
                term,
                role: Role::Node(Box::new(node)),
                database: l.database.clone(),
                replaced: false,
            };
        })?;
        self.restart_soon();
        Ok(json!(Linked { version: env!("CARGO_PKG_VERSION").into() }))
    }

    /// Decides whether to follow the server that calls itself the main.
    fn accept_main(&self, link: &Link, term: u64, cluster: local::Cluster) -> Result<()> {
        let mine = self.local.get().term;
        let Some(node) = self.local.node() else {
            // This server took over from the caller, or was never linked.
            return Err(if term < mine { replaced() } else { not_linked() });
        };
        let known = node.cluster.main == link.peer;
        let successor = node.cluster.standby == Some(link.peer);
        if term < mine {
            return Err(replaced());
        }
        if !(known || (successor && term > mine)) || cluster.main != link.peer {
            return Err(not_linked());
        }
        if known && term < node.voted {
            // It may have been replaced: until the election settles, it gets no answer.
            if self.silence() < Duration::from_secs(60) {
                return Err(Error::Unavailable("an election is going on".into()));
            }
            // Nobody won: votes that old are no longer used.
            self.change_node(|n| n.voted = 0)?;
        }
        if term > mine || node.cluster != cluster {
            self.local.change(|l| {
                l.term = term;
                if let Role::Node(n) = &mut l.role {
                    n.cluster = cluster;
                }
            })?;
        }
        *self.heard.lock().expect("no panics while locked") = Some(Instant::now());
        self.main.send_if_modified(|current| {
            let same = current.as_ref().is_some_and(|l| l.is_open() && l.peer == link.peer);
            if !same {
                *current = Some(link.clone());
            }
            !same
        });
        Ok(())
    }

    fn report(&self, everything: bool) -> Status {
        let mut reported = self.reported.lock().expect("no panics while locked");
        if everything {
            reported.clear();
        }
        let mut now = HashMap::new();
        let mut changed = Vec::new();
        for (project, room, listed, free) in self.rooms.everything() {
            let key = (project.clone(), room.info.id);
            let mut hasher = DefaultHasher::new();
            json!([&room, listed, free]).to_string().hash(&mut hasher);
            let hash = hasher.finish();
            if reported.get(&key) != Some(&hash) {
                changed.push(RoomReport { project, room, listed, free });
            }
            now.insert(key, hash);
        }
        let gone = reported.keys().filter(|k| !now.contains_key(*k)).cloned().collect();
        *reported = now;
        let latest = self.metrics.samples().pop();
        let logs = self.scripts().take_logs();
        let is_standby = self.local.node().is_some_and(|n| n.standby.is_some());
        let standby = self.standby_state.lock().expect("no panics while locked").clone();
        Status {
            version: env!("CARGO_PKG_VERSION").into(),
            cpu: latest.as_ref().map_or(0.0, |s| s.cpu),
            memory: latest.as_ref().map_or(0, |s| s.memory),
            memory_total: self.metrics.machine().memory_total,
            changed,
            gone,
            logs: logs
                .into_iter()
                .map(|(project, entry)| LogLine { project, entry: json!(entry) })
                .collect(),
            standby: is_standby.then_some(standby),
        }
    }

    fn change_node(&self, f: impl FnOnce(&mut local::Node)) -> Result<()> {
        self.local.change(|l| {
            if let Role::Node(n) = &mut l.role {
                f(n);
            }
        })
    }

    async fn stop_standby(&self) -> Result<()> {
        if let Some(s) = self.local.node().and_then(|n| n.standby) {
            replica::stop(&self.database_url, &s).await?;
            self.change_node(|n| n.standby = None)?;
        }
        Ok(())
    }

    /// Goes back to being a server of its own, with the projects it had.
    pub async fn leave(&self) -> Result<()> {
        if !self.is_node() {
            return Err(not_linked());
        }
        if let Err(e) = self.stop_standby().await {
            tracing::warn!("the copy of the main's data stays behind: {e}");
        }
        self.local.change(|l| {
            l.term = 1;
            l.role = Role::Main;
        })?;
        self.restart_soon();
        Ok(())
    }

    // Taking over -----------------------------------------------------------------------------

    /// One vote per term, and only after the main has been silent for longer than its lease.
    fn vote(&self, term: u64) -> Result<bool> {
        let Some(node) = self.local.node() else { return Ok(false) };
        if term <= node.voted || term <= self.local.get().term || self.silence() < SILENCE {
            return Ok(false);
        }
        self.change_node(|n| n.voted = term)?;
        Ok(true)
    }

    async fn watch_the_main(&self) {
        let Some(node) = self.local.node() else { return };
        let Some(standby) = &node.standby else { return };
        if node.cluster.standby == Some(self.net.fingerprint()) {
            self.dismissed.store(0, Ordering::Relaxed);
        } else if self.dismissed.fetch_add(1, Ordering::Relaxed) > 30 {
            // The main chose another one while this server was away.
            if let Err(e) = self.stop_standby().await {
                tracing::warn!("cannot remove the old copy of the main's data: {e}");
            }
            return;
        }
        let state = replica::state(&self.database_url, standby).await;
        let ready = state.ready;
        *self.standby_state.lock().expect("no panics while locked") = state;
        if !node.cluster.automatic || !ready || self.silence() < TAKE_OVER_AFTER {
            return;
        }
        let term = self.local.get().term.max(node.voted) + 1;
        tracing::warn!("the main is silent: asking the others to take over in term {term}");
        let begun = Instant::now();
        match self.win(&node, standby, term).await {
            // Votes are good for a short while only.
            Ok(true) if begun.elapsed() < Duration::from_secs(8) => {
                if let Err(e) = self.become_main(&node, standby, term).await {
                    tracing::error!("taking over failed: {e}");
                }
            }
            Ok(_) => tracing::warn!("not enough servers agreed"),
            Err(e) => tracing::error!("the election failed: {e}"),
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }

    /// The other nodes, from the copy of the main's list.
    async fn others(&self, node: &local::Node, s: &local::Standby) -> Result<Vec<ServerRow>> {
        let db = replica::pool(&self.database_url, s).await?;
        let rows: Vec<ServerRow> = sqlx::query_as("SELECT * FROM servers").fetch_all(&db).await?;
        db.close().await;
        Ok(rows.into_iter().filter(|r| r.id != node.id).collect())
    }

    async fn ask_others<T: serde::de::DeserializeOwned + Send + 'static>(
        &self,
        others: &[ServerRow],
        ask: &ToNode,
    ) -> Vec<T> {
        let mut calls = tokio::task::JoinSet::new();
        for row in others {
            let (net, address, ask) = (self.net.clone(), row.address.clone(), ask.clone());
            let Some(peer) = Fingerprint::from_slice(&row.fingerprint) else { continue };
            calls.spawn(async move {
                let work = async {
                    let link = net.connect(&address, peer).await?;
                    let answer = link.call::<T>(&ask, Duration::from_secs(2)).await;
                    link.close();
                    answer
                };
                tokio::time::timeout(Duration::from_secs(4), work).await
            });
        }
        let results = calls.join_all().await;
        results.into_iter().filter_map(|r| r.ok()?.ok()).collect()
    }

    async fn win(&self, node: &local::Node, s: &local::Standby, term: u64) -> Result<bool> {
        let others = self.others(node, s).await?;
        if !self.vote(term)? {
            return Ok(false);
        }
        let votes = self.ask_others::<bool>(&others, &ToNode::Vote { term }).await;
        let votes = 1 + votes.into_iter().filter(|v| *v).count();
        // The others, this server and the main.
        Ok(votes > (others.len() + 2) / 2)
    }

    /// Takes over because a person asked. Refused while anyone still hears the main.
    pub async fn promote(&self) -> Result<()> {
        let node = self.local.node().ok_or_else(not_linked)?;
        let no_copy = Error::Conflict {
            code: "standby_not_ready",
            message: "this server does not have a complete copy of the data",
        };
        let Some(standby) = node.standby.clone() else { return Err(no_copy) };
        if !replica::state(&self.database_url, &standby).await.ready {
            return Err(no_copy);
        }
        let others = self.others(&node, &standby).await?;
        let mut silences = self.ask_others::<u64>(&others, &ToNode::Heard).await;
        silences.push(self.silence().as_secs());
        if silences.iter().any(|s| *s < 10) {
            return Err(Error::Conflict {
                code: "main_is_alive",
                message: "the main server still answers: turn it off first",
            });
        }
        let term = self.local.get().term.max(node.voted) + 1;
        self.become_main(&node, &standby, term).await
    }

    async fn become_main(
        &self,
        node: &local::Node,
        standby: &local::Standby,
        term: u64,
    ) -> Result<()> {
        replica::take_over(&self.database_url, standby, node.id).await?;
        rustmesh_cluster::identity::write_private(&self.key_file, &standby.signing_seed)
            .map_err(Error::internal)?;
        self.local.change(|l| {
            l.term = term;
            l.role = Role::Main;
            l.database = Some(standby.database.clone());
            l.replaced = false;
        })?;
        tracing::warn!("this server is the main now, in term {term}");
        self.restart_soon();
        Ok(())
    }

    // For the console ----------------------------------------------------------------------------

    pub async fn describe(&self) -> Result<Value> {
        let local = self.local.get().clone();
        let key = NodeKey { fingerprint: self.net.fingerprint(), secret: local.secret };
        if let Role::Node(n) = local.role {
            let state = self.standby_state.lock().expect("no panics while locked").clone();
            return Ok(json!({
                "role": "node", "main": n.cluster.name, "silent_seconds": self.silence().as_secs(),
                "standby": n.standby.map(|_| state), "automatic": n.cluster.automatic,
            }));
        }
        let settings = self.settings();
        let behind = match settings.standby {
            Some(_) => replica::behind(&self.db).await?,
            None => None,
        };
        let load: HashMap<Uuid, u32> =
            self.candidates().into_iter().map(|c| (c.id, c.players)).collect();
        let mut servers: Vec<Value> = self
            .servers()
            .values()
            .map(|s| {
                let mut v = json!(s.row);
                let players: usize = s.rooms.values().map(|r| r.room.members.len()).sum();
                v["up"] = json!(s.is_up());
                v["problem"] = json!(s.problem);
                v["players"] = json!(load.get(&s.row.id).copied().unwrap_or(players as u32));
                v["rooms"] = json!(s.rooms.values().filter(|r| !r.room.members.is_empty()).count());
                v["ping_ms"] = json!(s.link.as_ref().map(|l| l.round_trip().as_secs_f64() * 1e3));
                if let Some(st) = &s.status {
                    v["cpu"] = json!(st.cpu);
                    v["memory"] = json!(st.memory);
                    v["memory_total"] = json!(st.memory_total);
                    v["version"] = json!(st.version);
                    v["copy"] = json!(st.standby);
                }
                v
            })
            .collect();
        servers.sort_by_key(|s| s["name"].to_string());
        let rooms = self.rooms.online().values().map(|o| o.rooms).sum::<usize>();
        Ok(json!({
            "role": "main", "serving": self.is_serving(), "replaced": local.replaced,
            "key": key.to_string(), "settings": settings, "servers": servers, "behind_bytes": behind,
            "players": load.get(&MAIN).copied().unwrap_or(0), "rooms": rooms,
        }))
    }
}

/// Scripts on a node get their code and data from the main.
pub struct FromMain(pub Weak<Cluster>);

impl FromMain {
    async fn ask<T: serde::de::DeserializeOwned>(&self, ask: ToMain) -> Result<(T, Vec<u8>)> {
        let cluster = self.0.upgrade().ok_or(Error::NotMain)?;
        cluster.ask_main_with_body(ask).await
    }
}

impl Backend for FromMain {
    fn script<'a>(
        &'a self,
        p: &'a ProjectId,
        version: i32,
    ) -> Answer<'a, (Vec<u8>, versions::Manifest)> {
        Box::pin(async move {
            let ask = ToMain::Script { project: p.clone(), version };
            let (manifest, wasm) = self.ask(ask).await?;
            Ok((wasm, manifest))
        })
    }
    fn get<'a>(
        &'a self,
        p: &'a ProjectId,
        owner: Option<Uuid>,
        collection: &'a str,
        key: &'a str,
    ) -> Answer<'a, Object> {
        let (collection, key) = (collection.to_owned(), key.to_owned());
        Box::pin(async move {
            Ok(self.ask(ToMain::Get { project: p.clone(), owner, collection, key }).await?.0)
        })
    }
    fn list<'a>(&'a self, p: &'a ProjectId, filter: ListFilter) -> Answer<'a, storage::Page> {
        Box::pin(async move { Ok(self.ask(ToMain::List { project: p.clone(), filter }).await?.0) })
    }
    fn apply<'a>(&'a self, p: &'a ProjectId, ops: Vec<Op>) -> Answer<'a, Vec<Written>> {
        Box::pin(async move { Ok(self.ask(ToMain::Apply { project: p.clone(), ops }).await?.0) })
    }
    fn player<'a>(&'a self, p: &'a ProjectId, id: Uuid) -> Answer<'a, Value> {
        Box::pin(async move { Ok(self.ask(ToMain::Player { project: p.clone(), id }).await?.0) })
    }
}
