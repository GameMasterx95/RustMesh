use crate::{Result, User, host};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

/// A room whose rules run on the server. Players' messages arrive here and nowhere else:
/// what the others get to know is what you send.
///
/// Everything happens one at a time. Reading or saving data pauses the room meanwhile, so
/// prefer doing it when players come and go, not on every tick.
pub trait Room: 'static {
    /// Return an error to refuse creating the room.
    fn create(ctx: &RoomCtx, options: &RoomOptions) -> Result<Self>
    where
        Self: Sized;

    /// Someone wants in. Return an error to refuse them.
    fn on_admit(&mut self, _ctx: &RoomCtx, _user: &User) -> Result<()> {
        Ok(())
    }
    fn on_join(&mut self, _ctx: &RoomCtx, _player: &RoomPlayer) {}
    /// The player left for good, or did not come back in time.
    fn on_leave(&mut self, _ctx: &RoomCtx, _player: &RoomPlayer, _reason: &str) {}
    /// The player lost the connection (`player.connected` is false) or came back.
    fn on_connection(&mut self, _ctx: &RoomCtx, _player: &RoomPlayer) {}
    /// Check everything here: a modified game can send anything.
    fn on_message(&mut self, _ctx: &RoomCtx, _from: &RoomPlayer, _op: u16, _data: &[u8]) {}
    /// `seconds` since the last tick. Multiply speeds by it.
    fn on_tick(&mut self, _ctx: &RoomCtx, _seconds: f32) {}
    /// The room is over. The last chance to save results.
    fn on_end(&mut self, _ctx: &RoomCtx) {}
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RoomPlayer {
    /// Short number that identifies the player in this room.
    pub slot: u16,
    /// The player's account id, to load and save their data.
    pub id: String,
    pub name: Option<String>,
    pub connected: bool,
}

/// What the player who created the room asked for.
#[derive(Debug, Clone, Deserialize)]
pub struct RoomOptions {
    pub kind: String,
    pub id: String,
    pub code: String,
    pub name: Option<String>,
    pub max_players: u16,
    pub private: bool,
    pub metadata: Value,
    /// Chosen by the player's game: check it.
    pub params: Value,
    pub creator: User,
}

/// Changes to the room. `None` leaves things as they are.
#[derive(Debug, Clone, Default, Serialize)]
pub struct RoomUpdate {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `false` stops new players from entering.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

const EVERYONE: u16 = u16::MAX;

/// The way to act on the room.
#[derive(Clone)]
pub struct RoomCtx {
    players: Rc<RefCell<BTreeMap<u16, RoomPlayer>>>,
}

impl RoomCtx {
    pub fn players(&self) -> Vec<RoomPlayer> {
        self.players.borrow().values().cloned().collect()
    }

    pub fn player(&self, slot: u16) -> Option<RoomPlayer> {
        self.players.borrow().get(&slot).cloned()
    }

    /// Sends a value as JSON to everyone.
    pub fn broadcast(&self, op: u16, value: &impl Serialize) {
        self.send(EVERYONE, op, value);
    }

    /// Sends a value as JSON to one player.
    pub fn send(&self, slot: u16, op: u16, value: &impl Serialize) {
        match serde_json::to_vec(value) {
            Ok(data) => host::room_send(op, slot, &data),
            Err(e) => crate::log::error(format!("message {op} cannot be sent: {e}")),
        }
    }

    /// Bytes are smaller and faster than JSON, which suits positions.
    pub fn broadcast_bytes(&self, op: u16, data: &[u8]) {
        host::room_send(op, EVERYONE, data);
    }

    pub fn send_bytes(&self, slot: u16, op: u16, data: &[u8]) {
        host::room_send(op, slot, data);
    }

    /// Merges a JSON object into the state that players see on entering; `null` removes a key.
    pub fn set_state(&self, changes: &Value) -> Result<()> {
        Ok(host::room_set_state(&changes.to_string())?)
    }

    pub fn update(&self, update: &RoomUpdate) -> Result<()> {
        Ok(host::room_update(&serde_json::to_string(update)?)?)
    }

    /// Takes a player out, who cannot come back to this room.
    pub fn kick(&self, slot: u16) {
        host::room_kick(slot);
    }

    /// Ends the room for everyone.
    pub fn close(&self) {
        host::room_close();
    }
}

type Create = fn(&RoomCtx, &RoomOptions) -> Result<Box<dyn Room>>;

pub(crate) struct Running {
    ctx: RoomCtx,
    room: Box<dyn Room>,
}

thread_local! {
    static ROOM: RefCell<Option<Running>> = const { RefCell::new(None) };
}

impl Running {
    pub fn start(create: Create, options: RoomOptions) -> Result<()> {
        let ctx = RoomCtx { players: Rc::default() };
        let room = create(&ctx, &options)?;
        ROOM.set(Some(Self { ctx, room }));
        Ok(())
    }

    pub fn with<R>(f: impl FnOnce(&RoomCtx, &mut dyn Room) -> R) -> Option<R> {
        ROOM.with_borrow_mut(|r| r.as_mut().map(|r| f(&r.ctx, r.room.as_mut())))
    }

    pub fn joined(player: &str) {
        let Ok(player) = serde_json::from_str::<RoomPlayer>(player) else { return };
        Self::with(|ctx, room| {
            ctx.players.borrow_mut().insert(player.slot, player.clone());
            room.on_join(ctx, &player);
        });
    }

    pub fn changed(player: &str) {
        let Ok(player) = serde_json::from_str::<RoomPlayer>(player) else { return };
        Self::with(|ctx, room| {
            ctx.players.borrow_mut().insert(player.slot, player.clone());
            room.on_connection(ctx, &player);
        });
    }

    pub fn left(slot: u16, reason: &str) {
        Self::with(|ctx, room| {
            let player = ctx.players.borrow_mut().remove(&slot);
            if let Some(player) = player {
                room.on_leave(ctx, &player, reason);
            }
        });
    }
}
