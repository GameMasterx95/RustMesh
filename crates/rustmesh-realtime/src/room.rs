use crate::{
    Member, RoomDetails, RoomInfo, Update, Visitor, check_metadata, clean_name, json_size,
};
use bytes::{BufMut, Bytes, BytesMut};
use chrono::{DateTime, Utc};
use rustmesh_core::{Error, Result, ids};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use uuid::Uuid;

/// Frames waiting for one connection. A game at 60 messages per second from several
/// players fills it in about a second of silence, and then the connection is dropped.
const QUEUE: usize = 512;
/// Target meaning "everyone but me".
const OTHERS: u16 = 0;
/// Target meaning "everyone, me included".
const EVERYONE: u16 = u16::MAX;

#[derive(Debug, Clone, PartialEq)]
pub enum Out {
    /// JSON control message.
    Text(Bytes),
    /// Data from a player.
    Binary(Bytes),
    /// Last frame of the connection.
    Close(Close),
}

/// Why a connection ended for good.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Close {
    Left,
    Kicked,
    Closed,
    /// The player entered from somewhere else.
    Replaced,
    SignedOut,
    Restart,
}

impl Close {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Kicked => "kicked",
            Self::Closed => "room_closed",
            Self::Replaced => "replaced",
            Self::SignedOut => "signed_out",
            Self::Restart => "server_restart",
        }
    }
}

pub(crate) struct Seat {
    slot: u16,
    visitor: Visitor,
    /// Digest of the token that brings this player back.
    resume: Vec<u8>,
    connection: Option<(u64, mpsc::Sender<Out>)>,
    away_since: Option<Instant>,
}

pub(crate) struct State {
    pub name: Option<String>,
    pub password: Option<Vec<u8>>,
    pub private: bool,
    pub max_players: u16,
    pub metadata: Map<String, Value>,
    pub open: bool,
    pub shared: Map<String, Value>,
    pub members: Vec<Seat>,
    /// Seats held for players with a ticket.
    pub held: HashMap<Uuid, (Visitor, Instant)>,
    pub banned: HashSet<Uuid>,
    pub host: Option<u16>,
    pub last_slot: u16,
    pub closed: bool,
}

pub struct Room {
    pub(crate) id: Uuid,
    pub(crate) code: String,
    pub(crate) reconnect: Duration,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) state: Mutex<State>,
}

/// A player's live link to a room. Dropping it starts the time to come back.
pub struct Connection {
    room: Arc<Room>,
    slot: u16,
    id: u64,
    pub outgoing: mpsc::Receiver<Out>,
}

fn text(v: &Value) -> Out {
    Out::Text(v.to_string().into())
}

impl State {
    fn member(&self, seat: &Seat) -> Member {
        Member {
            slot: seat.slot,
            id: seat.visitor.player,
            name: seat.visitor.name.clone(),
            avatar_url: seat.visitor.avatar_url.clone(),
            host: self.host == Some(seat.slot),
            connected: seat.connection.is_some(),
        }
    }

    fn members(&self) -> Vec<Member> {
        self.members.iter().map(|m| self.member(m)).collect()
    }

    /// Sends to every connected player `to` accepts. One whose queue is full is cut off,
    /// so that a slow player never delays the others.
    fn send(&mut self, out: Out, to: impl Fn(u16) -> bool) {
        let mut cut = Vec::new();
        for m in &mut self.members {
            if to(m.slot)
                && let Some((_, tx)) = &m.connection
                && tx.try_send(out.clone()).is_err()
            {
                m.connection = None;
                m.away_since = Some(Instant::now());
                cut.push(m.slot);
            }
        }
        // Each round cuts at least one more player, so this ends.
        for slot in cut {
            self.announce(slot);
        }
    }

    /// Tells everyone how a player is now: new, away or back.
    fn announce(&mut self, slot: u16) {
        if let Some(m) = self.members.iter().find(|m| m.slot == slot) {
            let out = text(&json!({ "type": "player", "player": self.member(m) }));
            self.send(out, |s| s != slot);
        }
    }

    fn remove(&mut self, slot: u16, why: Close) {
        let Some(i) = self.members.iter().position(|m| m.slot == slot) else { return };
        let seat = self.members.remove(i);
        if let Some((_, tx)) = seat.connection {
            let _ = tx.try_send(Out::Close(why));
        }
        self.send(
            text(&json!({ "type": "player_left", "slot": slot, "reason": why.reason() })),
            |_| true,
        );
        if self.host == Some(slot) {
            // The one who has been here longest, if possible someone connected.
            let next = self.members.iter().find(|m| m.connection.is_some());
            self.host = next.or(self.members.first()).map(|m| m.slot);
            if let Some(host) = self.host {
                self.send(text(&json!({ "type": "host", "slot": host })), |_| true);
            }
        }
        if self.members.is_empty() && self.held.is_empty() {
            self.closed = true;
        }
    }

    fn free_slot(&mut self) -> u16 {
        // Not reused at once, so late messages are not taken for the new player's.
        loop {
            self.last_slot = self.last_slot % 60_000 + 1;
            if self.members.iter().all(|m| m.slot != self.last_slot) {
                return self.last_slot;
            }
        }
    }
}

impl Room {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("no panics while locked")
    }

    fn describe(&self, s: &State) -> RoomInfo {
        RoomInfo {
            id: self.id,
            code: self.code.clone(),
            name: s.name.clone(),
            private: s.private,
            has_password: s.password.is_some(),
            open: s.open,
            players: s.members.len(),
            max_players: s.max_players,
            metadata: s.metadata.clone(),
            reconnect_seconds: self.reconnect.as_secs(),
            created_at: self.created_at,
        }
    }

    pub(crate) fn info(&self) -> RoomInfo {
        self.describe(&self.lock())
    }

    pub(crate) fn details(&self) -> Option<RoomDetails> {
        let s = self.lock();
        (!s.closed && !s.members.is_empty())
            .then(|| RoomDetails { info: self.describe(&s), members: s.members() })
    }

    pub(crate) fn listed(&self, unavailable_too: bool) -> bool {
        let s = self.lock();
        let free = s.members.len() + s.held.len() < s.max_players.into();
        !s.closed && !s.private && !s.members.is_empty() && (unavailable_too || (s.open && free))
    }

    /// `None` if nobody is inside.
    pub(crate) fn connected(&self) -> Option<Vec<Uuid>> {
        let s = self.lock();
        let on = s.members.iter().filter(|m| m.connection.is_some()).map(|m| m.visitor.player);
        (!s.closed && !s.members.is_empty()).then(|| on.collect())
    }

    pub(crate) fn reserve(
        &self,
        visitor: &Visitor,
        password: Option<&str>,
        until: Instant,
    ) -> Result<()> {
        let mut s = self.lock();
        if s.closed {
            return Err(Error::NotFound("room"));
        }
        if s.banned.contains(&visitor.player) {
            return Err(Error::forbidden("kicked", "you were removed from this room"));
        }
        let inside = s.members.iter().any(|m| m.visitor.player == visitor.player);
        if !inside {
            if let Some(expected) = &s.password
                && password.map(ids::hash_secret).as_ref() != Some(expected)
            {
                return Err(Error::forbidden("wrong_room_password", "wrong room password"));
            }
            if !s.open {
                return Err(Error::forbidden("room_not_open", "the room admits no more players"));
            }
            let others = s.held.keys().filter(|p| **p != visitor.player).count();
            if s.members.len() + others >= s.max_players.into() {
                return Err(Error::Conflict { code: "room_full", message: "the room is full" });
            }
        }
        s.held.insert(visitor.player, (visitor.clone(), until));
        Ok(())
    }

    pub(crate) fn enter(self: &Arc<Self>, player: Uuid) -> Result<Connection> {
        let mut s = self.lock();
        // The seat is used up here, so a ticket works once.
        let (visitor, _) = s
            .held
            .remove(&player)
            .ok_or(Error::unauthorized("invalid_ticket", "the ticket is invalid or expired"))?;
        if s.closed {
            return Err(Error::NotFound("room"));
        }
        let slot = match s.members.iter_mut().find(|m| m.visitor.player == player) {
            Some(seat) => {
                if let Some((_, old)) = seat.connection.take() {
                    let _ = old.try_send(Out::Close(Close::Replaced));
                }
                seat.visitor = visitor;
                seat.slot
            }
            None => {
                let slot = s.free_slot();
                s.members.push(Seat {
                    slot,
                    visitor,
                    resume: Vec::new(),
                    connection: None,
                    away_since: None,
                });
                s.host.get_or_insert(slot);
                slot
            }
        };
        Ok(self.connect(&mut s, slot, Some(&ids::new_secret("rs"))))
    }

    pub(crate) fn resume(self: &Arc<Self>, token: &str) -> Result<Connection> {
        let mut s = self.lock();
        let digest = ids::hash_secret(token);
        let seat = s.members.iter_mut().find(|m| m.resume == digest);
        let seat = seat.ok_or(Error::NotFound("room"))?;
        // The server may not have noticed yet that the old connection died.
        if let Some((_, old)) = seat.connection.take() {
            let _ = old.try_send(Out::Close(Close::Replaced));
        }
        let slot = seat.slot;
        Ok(self.connect(&mut s, slot, None))
    }

    fn connect(self: &Arc<Self>, s: &mut State, slot: u16, new_token: Option<&str>) -> Connection {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let (tx, outgoing) = mpsc::channel(QUEUE);
        let seat = s.members.iter_mut().find(|m| m.slot == slot).expect("just found");
        if let Some(token) = new_token {
            seat.resume = ids::hash_secret(token);
        }
        seat.connection = Some((id, tx.clone()));
        seat.away_since = None;
        let hello = json!({
            "type": if new_token.is_some() { "joined" } else { "resumed" },
            "you": slot, "resume_token": new_token, "room": self.describe(s),
            "players": s.members(), "state": s.shared,
        });
        // First in a new queue, so it always fits and always arrives first.
        let _ = tx.try_send(text(&hello));
        s.announce(slot);
        Connection { room: self.clone(), slot, id, outgoing }
    }

    pub(crate) fn close(&self, why: Close) {
        let mut s = self.lock();
        s.closed = true;
        s.held.clear();
        for m in s.members.drain(..) {
            if let Some((_, tx)) = m.connection {
                let _ = tx.try_send(Out::Close(why));
            }
        }
    }

    pub(crate) fn kick(&self, player: Uuid) -> Result<()> {
        let mut s = self.lock();
        let slot = s.members.iter().find(|m| m.visitor.player == player).map(|m| m.slot);
        let slot = slot.ok_or(Error::NotFound("player"))?;
        s.banned.insert(player);
        s.held.remove(&player);
        s.remove(slot, Close::Kicked);
        Ok(())
    }

    pub(crate) fn sign_out(&self, player: Uuid, ended: &impl Fn(Uuid) -> bool) {
        let mut s = self.lock();
        if s.held.get(&player).is_some_and(|(v, _)| ended(v.session)) {
            s.held.remove(&player);
        }
        let slot = s
            .members
            .iter()
            .find(|m| m.visitor.player == player && ended(m.visitor.session))
            .map(|m| m.slot);
        if let Some(slot) = slot {
            s.remove(slot, Close::SignedOut);
        }
    }

    /// Returns true once the room is over.
    pub(crate) fn sweep(&self, now: Instant) -> bool {
        let mut s = self.lock();
        s.held.retain(|_, (_, until)| *until > now);
        let lost: Vec<u16> = s
            .members
            .iter()
            .filter(|m| m.away_since.is_some_and(|t| now >= t + self.reconnect))
            .map(|m| m.slot)
            .collect();
        for slot in lost {
            s.remove(slot, Close::Left);
        }
        s.closed |= s.members.is_empty() && s.held.is_empty();
        s.closed
    }
}

impl Connection {
    pub fn slot(&self) -> u16 {
        self.slot
    }

    /// The session that opened this seat, or `None` if this connection was replaced.
    pub fn session(&self) -> Option<Uuid> {
        let s = self.current()?;
        s.members.iter().find(|m| m.slot == self.slot).map(|m| m.visitor.session)
    }

    /// Locks the room if this connection is still the player's current one.
    fn current(&self) -> Option<MutexGuard<'_, State>> {
        let s = self.room.lock();
        let mine = s.members.iter().any(|m| {
            m.slot == self.slot && m.connection.as_ref().is_some_and(|(id, _)| *id == self.id)
        });
        mine.then_some(s)
    }

    /// Relays one frame: `[operation u16][target u16][payload]`, little-endian. Receivers get
    /// it with the sender's slot in place of the target.
    pub fn relay(&self, frame: &[u8]) -> Result<()> {
        let Some((head, payload)) = frame.split_first_chunk::<4>() else {
            return Err(Error::invalid("invalid_message", "messages start with 4 bytes"));
        };
        let target = u16::from_le_bytes([head[2], head[3]]);
        let mut out = BytesMut::with_capacity(frame.len());
        out.put_slice(&head[..2]);
        out.put_u16_le(self.slot);
        out.put_slice(payload);
        let out = Out::Binary(out.freeze());
        let me = self.slot;
        if let Some(mut s) = self.current() {
            s.send(out, |slot| match target {
                OTHERS => slot != me,
                EVERYONE => true,
                one => slot == one,
            });
        }
        Ok(())
    }

    fn as_host(&self) -> Result<Option<MutexGuard<'_, State>>> {
        match self.current() {
            Some(s) if s.host != Some(self.slot) => {
                Err(Error::forbidden("not_host", "only the host can do that"))
            }
            other => Ok(other),
        }
    }

    pub fn update(&self, u: Update) -> Result<()> {
        let name = u.name.as_deref().map(|n| clean_name(Some(n))).transpose()?;
        if let Some(m) = &u.metadata {
            check_metadata(m)?;
        }
        let Some(mut s) = self.as_host()? else { return Ok(()) };
        if let Some(changes) = u.state {
            let mut merged = s.shared.clone();
            for (k, v) in &changes {
                if v.is_null() {
                    merged.remove(k);
                } else {
                    merged.insert(k.clone(), v.clone());
                }
            }
            if json_size(&merged) > crate::MAX_STATE {
                return Err(Error::invalid("state_too_large", "the state can be up to 64 KB"));
            }
            s.shared = merged;
            s.send(text(&json!({ "type": "state", "changes": changes })), |_| true);
        }
        let changed = name.is_some() || u.open.is_some() || u.metadata.is_some();
        if let Some(name) = name {
            s.name = name;
        }
        s.open = u.open.unwrap_or(s.open);
        if let Some(m) = u.metadata {
            s.metadata = m;
        }
        if changed {
            let out = text(&json!({ "type": "room", "room": self.room.describe(&s) }));
            s.send(out, |_| true);
        }
        Ok(())
    }

    pub fn kick(&self, slot: u16) -> Result<()> {
        let Some(s) = self.as_host()? else { return Ok(()) };
        let player = s.members.iter().find(|m| m.slot == slot).map(|m| m.visitor.player);
        drop(s);
        if slot == self.slot {
            return Err(Error::invalid("invalid_request", "leave the room instead"));
        }
        self.room.kick(player.ok_or(Error::NotFound("player"))?)
    }

    /// Leaves on purpose: the seat is free at once.
    pub fn leave(&self) {
        if let Some(mut s) = self.current() {
            s.remove(self.slot, Close::Left);
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let Some(mut s) = self.current() else { return };
        if self.room.reconnect.is_zero() {
            return s.remove(self.slot, Close::Left);
        }
        let seat = s.members.iter_mut().find(|m| m.slot == self.slot).expect("just found");
        seat.connection = None;
        seat.away_since = Some(Instant::now());
        s.announce(self.slot);
    }
}
