//! Client for the [RustMesh](https://github.com/GameMasterx95/RustMesh) game backend.
//!
//! ```no_run
//! # async fn demo() -> Result<(), rustmesh_client::Error> {
//! use rustmesh_client::RustMesh;
//! use serde_json::{Value, json};
//!
//! let mesh = RustMesh::new("https://api.example.com", "prj_…")?;
//! mesh.login("ana", "her password").await?;
//! mesh.set("progress", "slot1", &json!({ "level": 7 })).await?;
//! let slot = mesh.get::<Value>("progress", "slot1").await?;
//! # Ok(()) }
//! ```
//!
//! Calls must run inside a Tokio runtime. A [`RustMesh`] is cheap to clone, and clones
//! share the session.
mod room;

use chrono::{DateTime, Utc};
use reqwest::Method;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};
use tokio::sync::Mutex;
use uuid::Uuid;

pub use room::{Event, MatchRequest, Near, NewRoom, Room, RoomInfo, RoomPlayer, Target, Update};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The server refused. Match on `code`, which is stable; see the API docs.
    #[error("{message} ({code})")]
    Api { status: u16, code: String, message: String, retry_after: Option<u64> },
    #[error("the server did not answer: {0}")]
    Offline(#[from] reqwest::Error),
    /// A room could not be entered, or the connection to it was lost.
    #[error("room connection ended: {0}")]
    Room(String),
    #[error("not signed in")]
    NotSignedIn,
    #[error("the value is not what was expected: {0}")]
    Value(#[from] serde_json::Error),
    #[error("the project ID must look like prj_…; never use the private key in a game")]
    InvalidProject,
}

impl Error {
    /// The server's error code, if it answered with one.
    pub fn code(&self) -> Option<&str> {
        match self {
            Self::Api { code, .. } | Self::Room(code) => Some(code),
            _ => None,
        }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, Clone, Deserialize)]
pub struct Player {
    pub id: Uuid,
    /// `None` for players without email and password.
    pub email: Option<String>,
    pub username: Option<String>,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    pub language: Option<String>,
    pub created_at: DateTime<Utc>,
    pub last_login_at: Option<DateTime<Utc>>,
    pub methods: Vec<LinkedMethod>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LinkedMethod {
    /// `email`, `google` or `guest`.
    pub method: String,
    pub label: Option<String>,
    pub linked_at: DateTime<Utc>,
}

/// What a player may know about another.
#[derive(Debug, Clone, Deserialize)]
pub struct PublicPlayer {
    pub id: Uuid,
    pub username: Option<String>,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
}

/// Only the fields set are changed; an empty text clears one.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Profile {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SignedIn {
    pub player: Player,
    /// True when the account was created just now.
    pub created: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LoginMethods {
    pub registration_open: bool,
    pub methods: Vec<LoginMethod>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LoginMethod {
    pub method: String,
    pub client_ids: Vec<String>,
}

/// A saved session. Store it somewhere private and pass it to [`RustMesh::restore`]
/// at the next start. It changes on every renewal, so save it again when the game closes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    access_token: String,
    refresh_token: String,
    expires: SystemTime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Read {
    Owner,
    Public,
    /// Hidden from players. Games cannot choose it.
    Server,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Object<T = Value> {
    pub collection: String,
    pub key: String,
    /// `None` for the project's own data.
    pub owner: Option<Uuid>,
    pub value: T,
    pub read: Read,
    /// `owner`, or `server` when the game cannot change it.
    pub write: String,
    pub version: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Page<T = Value> {
    pub objects: Vec<Object<T>>,
    /// Pass as [`List::before`] to get the next page.
    pub next: Option<i64>,
}

#[derive(Debug, Clone, Default)]
pub struct SetOptions {
    /// `None` keeps what it was; new objects are private.
    pub read: Option<Read>,
    /// Write only if this is still the version. `0`: only if it does not exist.
    pub if_version: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Owner {
    #[default]
    Me,
    Player(Uuid),
    Everyone,
}

#[derive(Debug, Clone, Default)]
pub struct List {
    pub owner: Owner,
    pub collection: Option<String>,
    /// Only objects whose value contains all of this.
    pub contains: Option<Value>,
    pub before: Option<i64>,
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Operation {
    Set {
        collection: String,
        key: String,
        value: Value,
        read: Option<Read>,
        if_version: Option<i64>,
    },
    Delete {
        collection: String,
        key: String,
        if_version: Option<i64>,
    },
}

#[derive(Debug, Clone, Deserialize)]
pub struct Written {
    pub collection: String,
    pub key: String,
    /// `None` once deleted.
    pub version: Option<i64>,
}

#[derive(Deserialize)]
struct SessionReply {
    player: Player,
    access_token: String,
    refresh_token: String,
    expires_in: u64,
    created: bool,
}

#[derive(Deserialize)]
struct RoomEntry {
    ticket: String,
    /// Another server of the cluster, or this one.
    server: Option<String>,
}

#[derive(Deserialize)]
struct ErrorReply {
    error: ErrorBody,
}

#[derive(Deserialize)]
struct ErrorBody {
    code: String,
    message: String,
}

/// Pings by server, and when they were taken.
type Measured = Option<(SystemTime, HashMap<String, u32>)>;

struct Inner {
    http: reqwest::Client,
    /// One for each server that may be in charge.
    bases: Vec<String>,
    /// The one that answered last.
    current: AtomicUsize,
    pings: Mutex<Measured>,
    /// Held during a renewal: refresh tokens work once, so only one may run.
    session: Mutex<Option<Session>>,
}

#[derive(Clone)]
pub struct RustMesh(Arc<Inner>);

impl RustMesh {
    /// `project` is the project ID, never the private key.
    pub fn new(url: &str, project: &str) -> Result<Self> {
        Self::with_standby(&[url], project)
    }

    /// For a cluster with a standby server: all the addresses that may be in charge, the main
    /// one first. The client moves to the right one.
    pub fn with_standby(urls: &[&str], project: &str) -> Result<Self> {
        let id = project.strip_prefix("prj_").ok_or(Error::InvalidProject)?;
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric()) || urls.is_empty() {
            return Err(Error::InvalidProject);
        }
        // Longer than the 20 seconds that waiting for a match can take.
        let http = reqwest::Client::builder().timeout(Duration::from_secs(30)).build()?;
        let bases =
            urls.iter().map(|u| format!("{}/v1/{project}", u.trim_end_matches('/'))).collect();
        Ok(Self(Arc::new(Inner {
            http,
            bases,
            current: AtomicUsize::new(0),
            pings: Mutex::new(None),
            session: Mutex::new(None),
        })))
    }

    fn base(&self) -> &str {
        &self.0.bases[self.0.current.load(Ordering::Relaxed)]
    }

    // Requests -----------------------------------------------------------------------

    async fn send(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
        token: Option<&str>,
    ) -> Result<Value> {
        let count = self.0.bases.len();
        let mut tries = 1;
        loop {
            let used = self.0.current.load(Ordering::Relaxed);
            let result = self.send_once(method.clone(), path, query, body, token).await;
            // `not_main` comes before anything is done, so asking another server is safe. When
            // nobody answers, the request may have arrived: only reading is safe to repeat,
            // and the next call already goes to the other server.
            let offline = matches!(result, Err(Error::Offline(_)));
            let not_main = matches!(&result, Err(e) if e.code() == Some("not_main"));
            if count < 2 || !(offline || not_main) {
                return result;
            }
            let next = (used + 1) % count;
            let _ =
                self.0.current.compare_exchange(used, next, Ordering::Relaxed, Ordering::Relaxed);
            if tries >= count || (offline && method != Method::GET) {
                return result;
            }
            tries += 1;
        }
    }

    async fn send_once(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
        token: Option<&str>,
    ) -> Result<Value> {
        let mut req = self.0.http.request(method, format!("{}{path}", self.base())).query(query);
        if let Some(body) = body {
            req = req.json(body);
        }
        if let Some(token) = token {
            req = req.bearer_auth(token);
        }
        let res = req.send().await?;
        let status = res.status();
        let retry_after =
            res.headers().get("retry-after").and_then(|v| v.to_str().ok()?.parse().ok());
        let bytes = res.bytes().await?;
        if status.is_success() {
            return Ok(if bytes.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&bytes)?
            });
        }
        let error =
            serde_json::from_slice::<ErrorReply>(&bytes).map(|e| e.error).unwrap_or(ErrorBody {
                code: "internal".into(),
                message: format!("unexpected reply: {status}"),
            });
        Err(Error::Api {
            status: status.as_u16(),
            code: error.code,
            message: error.message,
            retry_after,
        })
    }

    /// Returns a usable access token, renewing it if it is expired or is `stale`.
    async fn token(&self, stale: Option<&str>) -> Result<String> {
        let mut slot = self.0.session.lock().await;
        let session = slot.as_ref().ok_or(Error::NotSignedIn)?;
        let soon = SystemTime::now() + Duration::from_secs(30);
        if session.expires > soon && stale != Some(session.access_token.as_str()) {
            return Ok(session.access_token.clone());
        }
        let body = json!({ "refresh_token": session.refresh_token });
        match self.send(Method::POST, "/auth/refresh", &[], Some(&body), None).await {
            Ok(v) => {
                let (session, _) = open(v)?;
                let token = session.access_token.clone();
                *slot = Some(session);
                Ok(token)
            }
            Err(e) => {
                if matches!(e, Error::Api { status: 401, .. }) {
                    *slot = None;
                }
                Err(e)
            }
        }
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<Value>,
    ) -> Result<Value> {
        let token = self.token(None).await?;
        let first = self.send(method.clone(), path, query, body.as_ref(), Some(&token)).await;
        match first {
            // This computer's clock may be wrong: the server decides what has expired.
            Err(e) if e.code() == Some("invalid_token") => {
                let token = self.token(Some(&token)).await?;
                self.send(method, path, query, body.as_ref(), Some(&token)).await
            }
            other => other,
        }
    }

    async fn enter(&self, path: &str, body: Value) -> Result<SignedIn> {
        let reply = self.send(Method::POST, path, &[], Some(&body), None).await?;
        let (session, signed_in) = open(reply)?;
        *self.0.session.lock().await = Some(session);
        Ok(signed_in)
    }

    // Accounts -----------------------------------------------------------------------

    /// Ways to sign in that this project accepts.
    pub async fn login_methods(&self) -> Result<LoginMethods> {
        let v = self.send(Method::GET, "/auth/methods", &[], None, None).await?;
        Ok(serde_json::from_value(v)?)
    }

    pub async fn register(
        &self,
        email: &str,
        password: &str,
        username: Option<&str>,
    ) -> Result<SignedIn> {
        let body = json!({ "email": email, "password": password, "username": username });
        self.enter("/auth/register", body).await
    }

    /// `login` is an email or a username.
    pub async fn login(&self, login: &str, password: &str) -> Result<SignedIn> {
        self.enter("/auth/login", json!({ "login": login, "password": password })).await
    }

    /// Plays without an account. Create the id once with [`new_device_id`], keep it on the
    /// device and treat it as a password: whoever has it can enter as this player.
    pub async fn login_guest(&self, device_id: &str) -> Result<SignedIn> {
        self.enter("/auth/guest", json!({ "device_id": device_id })).await
    }

    /// `id_token` is what Google sign-in gives your game.
    pub async fn login_google(&self, id_token: &str) -> Result<SignedIn> {
        self.enter("/auth/google", json!({ "id_token": id_token })).await
    }

    async fn player(&self, method: Method, path: &str, body: Option<Value>) -> Result<Player> {
        Ok(serde_json::from_value(self.call(method, path, &[], body).await?)?)
    }

    pub async fn link_email(&self, email: &str, password: &str) -> Result<Player> {
        let body = json!({ "email": email, "password": password });
        self.player(Method::POST, "/auth/link/email", Some(body)).await
    }

    pub async fn link_guest(&self, device_id: &str) -> Result<Player> {
        self.player(Method::POST, "/auth/link/guest", Some(json!({ "device_id": device_id }))).await
    }

    pub async fn link_google(&self, id_token: &str) -> Result<Player> {
        self.player(Method::POST, "/auth/link/google", Some(json!({ "id_token": id_token }))).await
    }

    /// Removes `email`, `google` or `guest`. The last one cannot be removed.
    pub async fn unlink(&self, method: &str) -> Result<Player> {
        self.player(Method::DELETE, &format!("/auth/methods/{}", segment(method)), None).await
    }

    /// Signs out the player's other devices.
    pub async fn change_password(&self, current: &str, new: &str) -> Result<()> {
        let body = json!({ "current_password": current, "new_password": new });
        self.call(Method::POST, "/auth/password", &[], Some(body)).await?;
        Ok(())
    }

    /// Ends the session here, or on every device.
    pub async fn logout(&self, everywhere: bool) -> Result<()> {
        let body = json!({ "everywhere": everywhere });
        match self.call(Method::POST, "/auth/logout", &[], Some(body)).await {
            // An already closed session is what was asked for.
            Ok(_) | Err(Error::NotSignedIn) | Err(Error::Api { status: 401, .. }) => {
                *self.0.session.lock().await = None;
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    /// The current session, to keep it for the next start.
    pub async fn session(&self) -> Option<Session> {
        self.0.session.lock().await.clone()
    }

    pub async fn restore(&self, session: Session) {
        *self.0.session.lock().await = Some(session);
    }

    pub async fn me(&self) -> Result<Player> {
        self.player(Method::GET, "/me", None).await
    }

    pub async fn update_profile(&self, profile: &Profile) -> Result<Player> {
        self.player(Method::PATCH, "/me", Some(serde_json::to_value(profile)?)).await
    }

    pub async fn other_player(&self, id: Uuid) -> Result<PublicPlayer> {
        let v = self.call(Method::GET, &format!("/players/{id}"), &[], None).await?;
        Ok(serde_json::from_value(v)?)
    }

    // Data ---------------------------------------------------------------------------

    async fn find<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<Option<Object<T>>> {
        match self.call(Method::GET, path, query, None).await {
            Ok(v) => Ok(Some(serde_json::from_value(v)?)),
            Err(e) if e.code() == Some("not_found") => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// One of this player's objects.
    pub async fn get<T: DeserializeOwned>(
        &self,
        collection: &str,
        key: &str,
    ) -> Result<Option<Object<T>>> {
        self.find(&object_path("storage", collection, key)?, &[]).await
    }

    /// An object of another player, if it is public.
    pub async fn get_from<T: DeserializeOwned>(
        &self,
        owner: Uuid,
        collection: &str,
        key: &str,
    ) -> Result<Option<Object<T>>> {
        let query = [("owner", owner.to_string())];
        self.find(&object_path("storage", collection, key)?, &query).await
    }

    /// Saves an object and returns its new version.
    pub async fn set<T: Serialize + ?Sized>(
        &self,
        collection: &str,
        key: &str,
        value: &T,
    ) -> Result<i64> {
        self.set_with(collection, key, value, SetOptions::default()).await
    }

    pub async fn set_with<T: Serialize + ?Sized>(
        &self,
        collection: &str,
        key: &str,
        value: &T,
        options: SetOptions,
    ) -> Result<i64> {
        let body =
            json!({ "value": value, "read": options.read, "if_version": options.if_version });
        let path = object_path("storage", collection, key)?;
        let written: Written =
            serde_json::from_value(self.call(Method::PUT, &path, &[], Some(body)).await?)?;
        Ok(written.version.unwrap_or_default())
    }

    pub async fn delete(&self, collection: &str, key: &str) -> Result<()> {
        self.call(Method::DELETE, &object_path("storage", collection, key)?, &[], None).await?;
        Ok(())
    }

    pub async fn list<T: DeserializeOwned>(&self, options: List) -> Result<Page<T>> {
        self.page("/storage", options).await
    }

    /// Applies all the operations or none, up to 100.
    pub async fn batch(&self, operations: &[Operation]) -> Result<Vec<Written>> {
        let body = json!({ "operations": operations });
        let mut v = self.call(Method::POST, "/storage/batch", &[], Some(body)).await?;
        Ok(serde_json::from_value(v["results"].take())?)
    }

    /// One of the project's public objects.
    pub async fn data<T: DeserializeOwned>(
        &self,
        collection: &str,
        key: &str,
    ) -> Result<Option<Object<T>>> {
        self.find(&object_path("data", collection, key)?, &[]).await
    }

    /// The project's public objects. `owner` is ignored.
    pub async fn list_data<T: DeserializeOwned>(&self, options: List) -> Result<Page<T>> {
        self.page("/data", List { owner: Owner::Me, ..options }).await
    }

    /// Calls a function of the project's server script.
    pub async fn rpc<T: DeserializeOwned>(&self, name: &str, body: &impl Serialize) -> Result<T> {
        let path = format!("/rpc/{}", segment(name));
        let reply = self.call(Method::POST, &path, &[], Some(serde_json::to_value(body)?)).await?;
        Ok(serde_json::from_value(reply)?)
    }

    // Rooms --------------------------------------------------------------------------

    /// Creates a room and enters it as its host.
    pub async fn create_room(&self, options: &NewRoom) -> Result<Room> {
        let mut body = serde_json::to_value(options)?;
        body["pings"] = json!(self.measure().await);
        self.enter_room("/rooms", body).await
    }

    /// Waits for other players who want the same and enters a room with them. Dropping the
    /// future stops waiting.
    pub async fn find_match(&self, wanted: &MatchRequest) -> Result<Room> {
        let mut body = serde_json::to_value(wanted)?;
        body["pings"] = json!(self.measure().await);
        let ticket = self.call(Method::POST, "/matchmaking", &[], Some(body)).await?;
        let path = format!("/matchmaking/{}", ticket["id"].as_str().unwrap_or_default());
        loop {
            let mut v = self.call(Method::GET, &path, &[], None).await?;
            if !v["matched"].is_null() {
                return self.open_room(serde_json::from_value(v["matched"].take())?).await;
            }
        }
    }

    /// Milliseconds to each server of the cluster, by id. Creating rooms and finding matches
    /// use it to play on a near one, and it is measured again every five minutes.
    pub async fn measure(&self) -> HashMap<String, u32> {
        let mut pings = self.0.pings.lock().await;
        let fresh = Duration::from_secs(300);
        match &*pings {
            Some((at, known)) if at.elapsed().is_ok_and(|t| t < fresh) => known.clone(),
            _ => {
                // Playing far away is better than not playing.
                let now = self.measure_now().await.unwrap_or_default();
                *pings = Some((SystemTime::now(), now.clone()));
                now
            }
        }
    }

    async fn measure_now(&self) -> Result<HashMap<String, u32>> {
        let v = self.send(Method::GET, "/servers", &[], None, None).await?;
        let servers = v["servers"].as_array().cloned().unwrap_or_default();
        let mut pings = HashMap::new();
        // With one there is nothing to choose.
        if servers.len() < 2 {
            return Ok(pings);
        }
        let own = self.base().split("/v1/").next().unwrap_or_default().to_owned();
        let mut all = tokio::task::JoinSet::new();
        for s in servers {
            let url = format!("{}/ping", s["url"].as_str().unwrap_or(&own));
            let (http, id) = (self.0.http.clone(), s["id"].as_str().unwrap_or_default().to_owned());
            all.spawn(async move {
                let mut best = None;
                // The first one also opens the connection, so it takes longer.
                for _ in 0..4 {
                    let start = std::time::Instant::now();
                    http.get(&url).timeout(Duration::from_millis(1500)).send().await.ok()?;
                    let ms = start.elapsed().as_millis() as u32;
                    best = Some(best.map_or(ms, |b: u32| b.min(ms)));
                }
                Some((id, best?))
            });
        }
        while let Some(done) = all.join_next().await {
            pings.extend(done.ok().flatten());
        }
        Ok(pings)
    }

    pub async fn join_room(&self, id: Uuid, password: Option<&str>) -> Result<Room> {
        self.enter_room("/rooms/join", json!({ "room": id, "password": password })).await
    }

    pub async fn join_room_by_code(&self, code: &str, password: Option<&str>) -> Result<Room> {
        self.enter_room("/rooms/join", json!({ "code": code, "password": password })).await
    }

    /// Public rooms that can be entered, newest first. With `metadata`, only those whose
    /// metadata contains all of it.
    pub async fn list_rooms(&self, metadata: Option<&Value>) -> Result<Vec<RoomInfo>> {
        let query: Vec<_> = metadata.map(|m| ("where", m.to_string())).into_iter().collect();
        let mut v = self.call(Method::GET, "/rooms", &query, None).await?;
        Ok(serde_json::from_value(v["rooms"].take())?)
    }

    async fn enter_room(&self, path: &str, body: Value) -> Result<Room> {
        let entry = self.call(Method::POST, path, &[], Some(body)).await?;
        self.open_room(serde_json::from_value(entry)?).await
    }

    async fn open_room(&self, entry: RoomEntry) -> Result<Room> {
        let base = match entry.server {
            Some(server) => {
                let (_, rest) = self.base().split_once("/v1/").unwrap_or_default();
                format!("{}/v1/{rest}", server.trim_end_matches('/'))
            }
            None => self.base().to_owned(),
        };
        let url = format!("{}/rooms/socket", base.replacen("http", "ws", 1));
        Room::open(url, &entry.ticket).await
    }

    async fn page<T: DeserializeOwned>(&self, path: &str, o: List) -> Result<Page<T>> {
        let owner = match o.owner {
            Owner::Me => None,
            Owner::Player(id) => Some(id.to_string()),
            Owner::Everyone => Some("*".to_owned()),
        };
        let query: Vec<_> = [
            ("owner", owner),
            ("collection", o.collection),
            ("where", o.contains.map(|v| v.to_string())),
            ("before", o.before.map(|v| v.to_string())),
            ("limit", o.limit.map(|v| v.to_string())),
        ]
        .into_iter()
        .filter_map(|(k, v)| Some((k, v?)))
        .collect();
        Ok(serde_json::from_value(self.call(Method::GET, path, &query, None).await?)?)
    }
}

/// A random id for [`RustMesh::login_guest`].
pub fn new_device_id() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn open(reply: Value) -> Result<(Session, SignedIn)> {
    let r: SessionReply = serde_json::from_value(reply)?;
    let session = Session {
        access_token: r.access_token,
        refresh_token: r.refresh_token,
        expires: SystemTime::now() + Duration::from_secs(r.expires_in),
    };
    Ok((session, SignedIn { player: r.player, created: r.created }))
}

/// Escapes a path segment. The server then judges whether the name is valid.
fn segment(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b if b.is_ascii_alphanumeric() || b"_-~:.".contains(&b) => (b as char).to_string(),
            b => format!("%{b:02X}"),
        })
        .collect()
}

fn object_path(root: &str, collection: &str, key: &str) -> Result<String> {
    // "." and ".." would be resolved as folders and call something else.
    if [collection, key].iter().any(|s| s.trim_matches('.').is_empty()) {
        return Err(Error::Api {
            status: 400,
            code: "invalid_name".into(),
            message: "collections and keys need more than dots".into(),
            retry_after: None,
        });
    }
    Ok(format!("/{root}/{}/{}", segment(collection), segment(key)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_cannot_escape() {
        assert_eq!(object_path("storage", "a b", "x/../y").unwrap(), "/storage/a%20b/x%2F..%2Fy");
        assert_eq!(object_path("data", "v1.2", "k:1").unwrap(), "/data/v1.2/k:1");
        assert!(object_path("data", "..", "me").is_err());
    }

    #[test]
    fn refuses_the_private_key() {
        assert!(matches!(RustMesh::new("http://x", "sk_abc"), Err(Error::InvalidProject)));
    }
}
