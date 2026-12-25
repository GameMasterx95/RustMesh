//! Rooms, kept in memory. This crate knows nothing about sockets: each connection is a
//! channel of outgoing [`Out`] frames, and the server crate plugs WebSockets into them.
//!
//! Locks: a room's lock is never held while taking the list's, so they cannot deadlock.
//! Nothing here waits, so ordinary mutexes are enough.
mod room;
mod script;

use chrono::{DateTime, Utc};
use room::{Room, State};
use rustmesh_core::{Error, ProjectId, Result, ids};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, RwLock, RwLockReadGuard},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use uuid::Uuid;

pub use room::{Close, Connection, Out};
pub use script::{ScriptEvent, ScriptRoom};

pub const MAX_PLAYERS: u16 = 100;
/// Largest payload of one message between players.
pub const MAX_MESSAGE: usize = 64 * 1024;
const MAX_METADATA: usize = 4 * 1024;
const MAX_STATE: usize = 64 * 1024;
/// A seat is held this long for someone who has a ticket but is not connected yet.
const SEAT_HOLD: Duration = Duration::from_secs(30);

/// Who is entering.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Visitor {
    pub player: Uuid,
    /// The player's session: closing it also takes them out of the room.
    pub session: Uuid,
    /// The name shown to others.
    pub name: Option<String>,
    pub username: Option<String>,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NewRoom {
    pub name: Option<String>,
    pub max_players: u16,
    /// Not listed: players enter with the code.
    pub private: bool,
    pub password: Option<String>,
    /// Shown in the list, to search by map, mode…
    pub metadata: Map<String, Value>,
    /// How long a lost player keeps their place.
    pub reconnect_seconds: u16,
    /// A kind of room defined by the project's script, whose rules then run on the server.
    pub kind: Option<String>,
    /// Passed to the script as it is.
    pub params: Value,
}

impl Default for NewRoom {
    fn default() -> Self {
        Self {
            name: None,
            max_players: 8,
            private: false,
            password: None,
            metadata: Map::new(),
            reconnect_seconds: 30,
            kind: None,
            params: Value::Null,
        }
    }
}

/// Changes by the host. Fields left out stay as they are.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Update {
    pub name: Option<String>,
    /// Closed rooms admit nobody new, for example once the match starts.
    pub open: Option<bool>,
    pub metadata: Option<Map<String, Value>>,
    /// Merged into the shared state; `null` removes a key.
    pub state: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomInfo {
    pub id: Uuid,
    pub code: String,
    pub name: Option<String>,
    /// Set when a script runs the room.
    pub kind: Option<String>,
    pub private: bool,
    pub has_password: bool,
    pub open: bool,
    pub players: usize,
    pub max_players: u16,
    pub metadata: Map<String, Value>,
    pub reconnect_seconds: u64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Member {
    /// Short number that identifies the player inside the room.
    pub slot: u16,
    pub id: Uuid,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub host: bool,
    /// False while they are trying to come back.
    pub connected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomDetails {
    #[serde(flatten)]
    pub info: RoomInfo,
    pub members: Vec<Member>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct Online {
    pub players: usize,
    pub rooms: usize,
}

/// Identity of a new room, chosen by the main server of a cluster so that codes are unique
/// in all of it.
#[derive(Debug, Clone)]
pub struct Place {
    pub id: Uuid,
    pub code: String,
}

impl Place {
    #[allow(clippy::new_without_default, reason = "each one is different")]
    pub fn new() -> Self {
        Self { id: Uuid::now_v7(), code: new_code() }
    }
}

/// How a player names the room they want.
#[derive(Debug, Clone, Copy)]
pub enum Which<'a> {
    Id(Uuid),
    Code(&'a str),
}

type Key = (ProjectId, Uuid);

#[derive(Default)]
struct Index {
    rooms: HashMap<Key, Arc<Room>>,
    codes: HashMap<(ProjectId, String), Uuid>,
}

#[derive(Default)]
pub struct Rooms {
    index: RwLock<Index>,
}

pub(crate) fn json_size(map: &Map<String, Value>) -> usize {
    serde_json::to_vec(map).map_or(usize::MAX, |v| v.len())
}

fn clean_name(name: Option<&str>) -> Result<Option<String>> {
    let name = name.map(str::trim).filter(|n| !n.is_empty());
    if name.is_some_and(|n| n.chars().count() > 60 || n.contains(char::is_control)) {
        return Err(Error::invalid("invalid_name", "room names have up to 60 characters"));
    }
    Ok(name.map(str::to_owned))
}

fn check_metadata(map: &Map<String, Value>) -> Result<()> {
    if json_size(map) > MAX_METADATA {
        return Err(Error::invalid("metadata_too_large", "metadata can be up to 4 KB"));
    }
    Ok(())
}

/// No vowels or look-alikes: easy to read aloud, and no accidental words.
pub fn new_code() -> String {
    const ALPHABET: &[u8; 28] = b"BCDFGHJKLMNPQRSTVWXYZ2346789";
    // Rejection keeps every letter equally likely.
    let mut code = String::with_capacity(6);
    while code.len() < 6 {
        for b in ids::random_bytes::<16>() {
            if b < 252 && code.len() < 6 {
                code.push(ALPHABET[(b % 28) as usize] as char);
            }
        }
    }
    code
}

/// Same meaning as PostgreSQL's `@>`, which filters saved data.
pub fn contains(value: &Value, wanted: &Value) -> bool {
    match (value, wanted) {
        (Value::Object(v), Value::Object(w)) => {
            w.iter().all(|(k, w)| v.get(k).is_some_and(|v| contains(v, w)))
        }
        (Value::Array(v), Value::Array(w)) => w.iter().all(|w| v.iter().any(|v| contains(v, w))),
        (Value::Number(v), Value::Number(w)) => v == w || v.as_f64() == w.as_f64(),
        _ => value == wanted,
    }
}

impl Rooms {
    fn index(&self) -> RwLockReadGuard<'_, Index> {
        self.index.read().expect("no panics while locked")
    }

    fn of_project(&self, project: &ProjectId) -> Vec<Arc<Room>> {
        self.index().rooms.iter().filter(|(k, _)| k.0 == *project).map(|(_, r)| r.clone()).collect()
    }

    fn find(&self, project: &ProjectId, which: Which<'_>) -> Result<Arc<Room>> {
        let index = self.index();
        let id = match which {
            Which::Id(id) => Some(id),
            Which::Code(c) => {
                index.codes.get(&(project.clone(), c.trim().to_ascii_uppercase())).copied()
            }
        };
        id.and_then(|id| index.rooms.get(&(project.clone(), id)).cloned())
            .ok_or(Error::NotFound("room"))
    }

    /// Creates a room and holds a seat in it for its creator, who will be the host.
    pub fn create(
        &self,
        project: &ProjectId,
        place: Option<Place>,
        creator: &Visitor,
        new: NewRoom,
    ) -> Result<RoomInfo> {
        Ok(self.add(project, place, creator, new, None)?.info())
    }

    /// Creates a room without a host: `events` go to the script that runs it.
    pub fn create_scripted(
        &self,
        project: &ProjectId,
        place: Option<Place>,
        creator: &Visitor,
        new: NewRoom,
        events: mpsc::UnboundedSender<ScriptEvent>,
    ) -> Result<(RoomInfo, ScriptRoom)> {
        let room = self.add(project, place, creator, new, Some(script::Link::new(events)))?;
        Ok((room.info(), ScriptRoom(room)))
    }

    /// The script of a room, to ask it about newcomers.
    pub fn script_of(&self, project: &ProjectId, which: Which<'_>) -> Result<Option<ScriptRoom>> {
        let room = self.find(project, which)?;
        Ok(room.is_scripted().then(|| ScriptRoom(room)))
    }

    fn add(
        &self,
        project: &ProjectId,
        place: Option<Place>,
        creator: &Visitor,
        new: NewRoom,
        script: Option<script::Link>,
    ) -> Result<Arc<Room>> {
        if !(1..=MAX_PLAYERS).contains(&new.max_players) {
            return Err(Error::invalid("invalid_max_players", "a room has 1 to 100 players"));
        }
        if new.reconnect_seconds > 300 {
            return Err(Error::invalid("invalid_request", "reconnect_seconds is at most 300"));
        }
        check_metadata(&new.metadata)?;
        let password = new.password.filter(|p| !p.is_empty()).map(|p| ids::hash_secret(&p));
        let name = clean_name(new.name.as_deref())?;
        let mut index = self.index.write().expect("no panics while locked");
        let Place { id, code } = match place {
            Some(place) => {
                if index.codes.contains_key(&(project.clone(), place.code.clone())) {
                    return Err(Error::Conflict {
                        code: "code_taken",
                        message: "the code is taken",
                    });
                }
                place
            }
            None => loop {
                let place = Place::new();
                if !index.codes.contains_key(&(project.clone(), place.code.clone())) {
                    break place;
                }
            },
        };
        let mut state = State {
            name,
            password,
            private: new.private,
            max_players: new.max_players,
            metadata: new.metadata,
            open: true,
            shared: Map::new(),
            members: Vec::new(),
            held: HashMap::new(),
            banned: Default::default(),
            host: None,
            last_slot: 0,
            closed: false,
            script,
        };
        state.held.insert(creator.player, (creator.clone(), Instant::now() + SEAT_HOLD));
        let room = Arc::new(Room {
            id,
            code: code.clone(),
            kind: new.kind,
            reconnect: Duration::from_secs(new.reconnect_seconds.into()),
            created_at: Utc::now(),
            state: Mutex::new(state),
        });
        index.codes.insert((project.clone(), code), id);
        index.rooms.insert((project.clone(), id), room.clone());
        Ok(room)
    }

    pub fn id_of(&self, project: &ProjectId, code: &str) -> Result<Uuid> {
        Ok(self.find(project, Which::Code(code))?.id)
    }

    /// Whether the visitor could enter now, without holding a seat.
    pub fn check(
        &self,
        project: &ProjectId,
        room: Uuid,
        visitor: &Visitor,
        password: Option<&str>,
    ) -> Result<()> {
        self.find(project, Which::Id(room))?.check(visitor, password)
    }

    /// Checks that the visitor may enter and holds a seat for them.
    pub fn reserve(
        &self,
        project: &ProjectId,
        which: Which<'_>,
        visitor: &Visitor,
        password: Option<&str>,
    ) -> Result<RoomInfo> {
        let room = self.find(project, which)?;
        room.reserve(visitor, password, Instant::now() + SEAT_HOLD)?;
        Ok(room.info())
    }

    /// Connects a player who holds a seat, or who is inside from another connection.
    pub fn enter(&self, project: &ProjectId, room: Uuid, player: Uuid) -> Result<Connection> {
        Room::enter(&self.find(project, Which::Id(room))?, player)
    }

    /// Brings back a player who lost the connection.
    pub fn resume(&self, project: &ProjectId, room: Uuid, token: &str) -> Result<Connection> {
        Room::resume(&self.find(project, Which::Id(room))?, token)
    }

    /// Public rooms, newest first. Full and closed ones only if asked.
    pub fn list(
        &self,
        project: &ProjectId,
        wanted: Option<&Value>,
        unavailable_too: bool,
        limit: usize,
    ) -> Vec<RoomInfo> {
        let mut list: Vec<_> = self
            .of_project(project)
            .iter()
            .filter(|r| r.listed(unavailable_too))
            .map(|r| r.info())
            .filter(|r| wanted.is_none_or(|w| contains(&Value::Object(r.metadata.clone()), w)))
            .collect();
        list.sort_by_key(|r| std::cmp::Reverse(r.id));
        list.truncate(limit.clamp(1, 100));
        list
    }

    /// Everything about every room, for administrators.
    pub fn details(&self, project: &ProjectId) -> Vec<RoomDetails> {
        let mut list: Vec<_> =
            self.of_project(project).iter().filter_map(|r| r.details()).collect();
        list.sort_by_key(|r| std::cmp::Reverse(r.info.id));
        list
    }

    pub fn has(&self, project: &ProjectId, room: Uuid) -> bool {
        self.find(project, Which::Id(room)).is_ok()
    }

    /// Every room, empty ones too: its details, whether it is listed and whether it has room
    /// for someone else.
    pub fn everything(&self) -> Vec<(ProjectId, RoomDetails, bool, bool)> {
        let rooms: Vec<_> =
            self.index().rooms.iter().map(|((p, _), r)| (p.clone(), r.clone())).collect();
        rooms
            .into_iter()
            .filter_map(|(p, r)| Some((p, r.whole()?, r.listed(true), r.listed(false))))
            .collect()
    }

    /// Players connected and rooms in use, by project.
    pub fn online(&self) -> HashMap<String, Online> {
        let rooms: Vec<_> =
            self.index().rooms.iter().map(|((p, _), r)| (p.to_string(), r.clone())).collect();
        let mut found: HashMap<String, (HashSet<Uuid>, usize)> = HashMap::new();
        for (project, room) in rooms {
            if let Some(connected) = room.connected() {
                // Someone in two rooms is still one player.
                let (players, rooms) = found.entry(project).or_default();
                players.extend(connected);
                *rooms += 1;
            }
        }
        found
            .into_iter()
            .map(|(p, (set, rooms))| (p, Online { players: set.len(), rooms }))
            .collect()
    }

    pub fn close(&self, project: &ProjectId, room: Uuid) -> Result<()> {
        self.find(project, Which::Id(room))?.close(Close::Closed);
        Ok(())
    }

    pub fn close_project(&self, project: &ProjectId) {
        self.of_project(project).iter().for_each(|r| r.close(Close::Closed));
    }

    pub fn close_all(&self) {
        let rooms: Vec<_> = self.index().rooms.values().cloned().collect();
        rooms.iter().for_each(|r| r.close(Close::Restart));
    }

    pub fn kick(&self, project: &ProjectId, room: Uuid, player: Uuid) -> Result<()> {
        self.find(project, Which::Id(room))?.kick(player)
    }

    /// Takes a player out of every room when their session ends. `ended` picks sessions.
    pub fn sign_out(&self, project: &ProjectId, player: Uuid, ended: impl Fn(Uuid) -> bool) {
        self.of_project(project).iter().for_each(|r| r.sign_out(player, &ended));
    }

    /// Lets go of expired seats, players who did not come back and empty rooms. Call it
    /// about once a second.
    pub fn sweep(&self, now: Instant) {
        let rooms: Vec<_> =
            self.index().rooms.iter().map(|(k, r)| (k.clone(), r.clone())).collect();
        let gone: Vec<_> = rooms.into_iter().filter(|(_, r)| r.sweep(now)).collect();
        if !gone.is_empty() {
            let mut index = self.index.write().expect("no panics while locked");
            for (key, room) in gone {
                index.codes.remove(&(key.0.clone(), room.code.clone()));
                index.rooms.remove(&key);
            }
        }
    }
}

#[cfg(test)]
mod tests;
