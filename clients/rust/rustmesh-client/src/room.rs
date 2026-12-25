use crate::{Error, Result};
use bytes::{BufMut, Bytes, BytesMut};
use chrono::{DateTime, Utc};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::{
    net::TcpStream,
    sync::mpsc,
    time::{Instant, sleep, timeout},
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::Message};
use uuid::Uuid;

#[derive(Debug, Clone, Deserialize)]
pub struct RoomInfo {
    pub id: Uuid,
    /// Six characters to share with friends.
    pub code: String,
    pub name: Option<String>,
    /// Set when the project's script runs the room. Then nobody is the host.
    pub kind: Option<String>,
    pub private: bool,
    pub has_password: bool,
    /// Whether new players may enter.
    pub open: bool,
    pub players: u16,
    pub max_players: u16,
    pub metadata: Value,
    pub reconnect_seconds: u64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NewRoom {
    pub name: Option<String>,
    /// 1 to 100.
    pub max_players: u16,
    /// Not listed: players enter with the code.
    pub private: bool,
    pub password: Option<String>,
    /// A JSON object shown in the list, to search by map, mode…
    pub metadata: Value,
    /// How long a lost player keeps their place, up to 300.
    pub reconnect_seconds: u16,
    /// A kind of room of the project's script, whose rules run on the server.
    pub kind: Option<String>,
    /// For the script that runs the room.
    pub params: Value,
}

impl Default for NewRoom {
    fn default() -> Self {
        Self {
            name: None,
            max_players: 8,
            private: false,
            password: None,
            metadata: json!({}),
            reconnect_seconds: 30,
            kind: None,
            params: Value::Null,
        }
    }
}

/// A number that has to be close to the others', such as a rating.
#[derive(Debug, Clone, Serialize)]
pub struct Near {
    pub value: f64,
    pub within: f64,
    /// Accepts this much more for every second of waiting.
    pub widen_per_second: f64,
}

/// The players to look for.
#[derive(Debug, Clone, Serialize)]
pub struct MatchRequest {
    pub min_players: u16,
    pub max_players: u16,
    /// With `min_players` reached, how many seconds to hope for more.
    pub patience_seconds: f64,
    /// Players only meet others with exactly the same: mode, map, version…
    pub same: Value,
    pub near: BTreeMap<String, Near>,
    /// A kind of room of the project's script.
    pub kind: Option<String>,
    /// For the script. Only players with the same meet.
    pub params: Value,
}

impl MatchRequest {
    pub fn new(min_players: u16, max_players: u16) -> Self {
        Self {
            min_players,
            max_players,
            patience_seconds: 5.0,
            same: Value::Null,
            near: BTreeMap::new(),
            kind: None,
            params: Value::Null,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct RoomPlayer {
    /// Short number that identifies the player in this room.
    pub slot: u16,
    pub id: Uuid,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub host: bool,
    /// False while they are trying to come back.
    pub connected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Others,
    /// Everyone, including yourself.
    All,
    One(u16),
}

/// Changes to a room by its host. `None` leaves things as they are.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Update {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

#[derive(Debug, Clone)]
pub enum Event {
    /// `from` is a slot, or 0 for the script that runs the room.
    Message {
        from: u16,
        op: u16,
        data: Bytes,
    },
    Joined(RoomPlayer),
    /// Someone lost the connection or came back.
    PlayerChanged(RoomPlayer),
    Left {
        player: RoomPlayer,
        reason: String,
    },
    HostChanged(RoomPlayer),
    /// The host changed these keys of the shared state; `null` means removed.
    StateChanged(Value),
    InfoChanged,
    Reconnecting,
    /// Back in the room. Messages sent meanwhile are lost.
    Reconnected,
    /// The server refused something, e.g. `not_host`.
    Refused {
        code: String,
        message: String,
    },
    /// The last event: `kicked`, `room_closed`, `replaced`, `signed_out`, `lost`…
    Closed(String),
}

struct Shared {
    slot: u16,
    info: RoomInfo,
    players: Vec<RoomPlayer>,
    state: Map<String, Value>,
}

/// A place in a room. It reconnects on its own. Dropping it leaves the room.
pub struct Room {
    shared: Arc<Mutex<Shared>>,
    outgoing: mpsc::UnboundedSender<Message>,
    events: mpsc::Receiver<Event>,
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Deserialize)]
struct Hello {
    you: u16,
    resume_token: Option<String>,
    room: RoomInfo,
    players: Vec<RoomPlayer>,
    state: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Control {
    Player {
        player: RoomPlayer,
    },
    PlayerLeft {
        slot: u16,
        reason: String,
    },
    Host {
        slot: u16,
    },
    State {
        changes: Map<String, Value>,
    },
    Room {
        room: RoomInfo,
    },
    Error {
        code: String,
        message: String,
    },
    #[serde(other)]
    Other,
}

enum Failure {
    /// The server will not have us back, and why.
    Final(String),
    Lost,
}

async fn connect(url: &str, hello: Value) -> Result<(Socket, Hello), Failure> {
    let attempt = async {
        let (mut ws, _) = tokio_tungstenite::connect_async(url).await.map_err(|_| Failure::Lost)?;
        ws.send(Message::text(hello.to_string())).await.map_err(|_| Failure::Lost)?;
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(t))) => {
                    let hello = serde_json::from_str(&t).map_err(|_| Failure::Lost)?;
                    return Ok((ws, hello));
                }
                Some(Ok(m)) => {
                    if let Some(why) = final_reason(&m) {
                        return Err(Failure::Final(why));
                    }
                }
                _ => return Err(Failure::Lost),
            }
        }
    };
    timeout(Duration::from_secs(10), attempt).await.unwrap_or(Err(Failure::Lost))
}

/// Close codes from 4000, and the one for a restart, mean there is no way back.
fn final_reason(m: &Message) -> Option<String> {
    match m {
        Message::Close(Some(c)) if u16::from(c.code) >= 4000 || u16::from(c.code) == 1012 => {
            Some(c.reason.to_string())
        }
        _ => None,
    }
}

impl Room {
    pub(crate) async fn open(url: String, ticket: &str) -> Result<Self> {
        let hello = json!({ "type": "join", "ticket": ticket });
        let (ws, hello) = connect(&url, hello).await.map_err(|e| {
            Error::Room(match e {
                Failure::Final(why) => why,
                Failure::Lost => "offline".into(),
            })
        })?;
        let token = hello.resume_token.unwrap_or_default();
        let shared = Arc::new(Mutex::new(Shared {
            slot: hello.you,
            info: hello.room,
            players: hello.players,
            state: hello.state,
        }));
        let (outgoing, commands) = mpsc::unbounded_channel();
        let (tx, events) = mpsc::channel(1024);
        let driver = Driver { url, token, shared: shared.clone(), events: tx };
        tokio::spawn(driver.run(ws, commands));
        Ok(Self { shared, outgoing, events })
    }

    fn shared(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().expect("no panics while locked")
    }

    /// This player's slot.
    pub fn slot(&self) -> u16 {
        self.shared().slot
    }

    pub fn info(&self) -> RoomInfo {
        self.shared().info.clone()
    }

    pub fn players(&self) -> Vec<RoomPlayer> {
        self.shared().players.clone()
    }

    pub fn is_host(&self) -> bool {
        let s = self.shared();
        s.players.iter().any(|p| p.slot == s.slot && p.host)
    }

    /// Shared by everyone and changed by the host.
    pub fn state(&self) -> Map<String, Value> {
        self.shared().state.clone()
    }

    /// Waits for the next event. `None` after [`Event::Closed`]. Keep calling it: a game that
    /// stops reading is cut off after a while.
    pub async fn next(&mut self) -> Option<Event> {
        self.events.recv().await
    }

    /// The next event if there is one now. Handy once per frame in a game loop.
    pub fn try_next(&mut self) -> Option<Event> {
        self.events.try_recv().ok()
    }

    /// Sends data to other players. `op` is a number you choose for each kind of message.
    /// What is sent while reconnecting is lost.
    pub fn send(&self, op: u16, to: Target, data: impl AsRef<[u8]>) {
        let data = data.as_ref();
        let mut frame = BytesMut::with_capacity(4 + data.len());
        frame.put_u16_le(op);
        frame.put_u16_le(match to {
            Target::Others => 0,
            Target::All => u16::MAX,
            Target::One(slot) => slot,
        });
        frame.put_slice(data);
        let _ = self.outgoing.send(Message::Binary(frame.freeze()));
    }

    fn command(&self, v: Value) {
        let _ = self.outgoing.send(Message::text(v.to_string()));
    }

    /// Host only. Merges a JSON object into the shared state; `null` removes a key.
    pub fn set_state(&self, changes: Value) {
        self.command(json!({ "type": "update", "state": changes }));
    }

    /// Host only.
    pub fn update(&self, update: &Update) {
        let mut v = serde_json::to_value(update).unwrap_or_default();
        v["type"] = "update".into();
        self.command(v);
    }

    /// Host only. The player cannot come back.
    pub fn kick(&self, slot: u16) {
        self.command(json!({ "type": "kick", "slot": slot }));
    }

    /// Leaves and frees the place. The same as dropping the room.
    pub fn leave(self) {}
}

/// Owns the socket and brings it back when it is lost.
struct Driver {
    url: String,
    token: String,
    shared: Arc<Mutex<Shared>>,
    events: mpsc::Sender<Event>,
}

impl Driver {
    async fn run(mut self, mut ws: Socket, mut commands: mpsc::UnboundedReceiver<Message>) {
        let why = loop {
            match self.pump(&mut ws, &mut commands).await {
                Ok(()) => return,
                Err(Failure::Final(why)) => break why,
                Err(Failure::Lost) => {}
            }
            self.emit(Event::Reconnecting).await;
            match self.reconnect().await {
                Ok(new) => ws = new,
                Err(why) => break why,
            }
            // Old positions and shots would only confuse the others now.
            while commands.try_recv().is_ok() {}
            if commands.is_closed() {
                let _ = ws.send(Message::text(json!({ "type": "leave" }).to_string())).await;
                return;
            }
            self.emit(Event::Reconnected).await;
        };
        self.emit(Event::Closed(why)).await;
    }

    async fn emit(&self, e: Event) {
        let _ = self.events.send(e).await;
    }

    /// `Ok` when the game let go of the room.
    async fn pump(
        &mut self,
        ws: &mut Socket,
        commands: &mut mpsc::UnboundedReceiver<Message>,
    ) -> Result<(), Failure> {
        loop {
            tokio::select! {
                command = commands.recv() => match command {
                    Some(m) => ws.send(m).await.map_err(|_| Failure::Lost)?,
                    None => {
                        let bye = json!({ "type": "leave" }).to_string();
                        let _ = ws.send(Message::text(bye)).await;
                        let _ = ws.close(None).await;
                        return Ok(());
                    }
                },
                // The server pings every 10 seconds, so a longer silence is a dead line.
                incoming = timeout(Duration::from_secs(22), ws.next()) => {
                    let Ok(Some(Ok(m))) = incoming else { return Err(Failure::Lost) };
                    if let Some(why) = final_reason(&m) {
                        return Err(Failure::Final(why));
                    }
                    match m {
                        Message::Binary(b) if b.len() >= 4 => {
                            let number = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
                            let (op, from) = (number(0), number(2));
                            self.emit(Event::Message { from, op, data: b.slice(4..) }).await;
                        }
                        Message::Text(t) => {
                            if let Some(e) = serde_json::from_str(&t).ok().and_then(|c| self.apply(c)) {
                                self.emit(e).await;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    async fn reconnect(&mut self) -> Result<Socket, String> {
        let (id, seconds) = {
            let s = self.shared.lock().expect("no panics while locked");
            (s.info.id, s.info.reconnect_seconds)
        };
        let give_up = Instant::now() + Duration::from_secs(seconds);
        let mut wait = Duration::from_millis(250);
        loop {
            if Instant::now() + wait > give_up {
                return Err("lost".into());
            }
            sleep(wait).await;
            wait = (wait * 2).min(Duration::from_secs(3));
            let hello = json!({ "type": "resume", "room": id, "token": self.token });
            match connect(&self.url, hello).await {
                Ok((ws, hello)) => {
                    let mut s = self.shared.lock().expect("no panics while locked");
                    (s.slot, s.info, s.players, s.state) =
                        (hello.you, hello.room, hello.players, hello.state);
                    return Ok(ws);
                }
                Err(Failure::Final(why)) if why == "not_found" => return Err("lost".into()),
                Err(Failure::Final(why)) => return Err(why),
                Err(Failure::Lost) => {}
            }
        }
    }

    fn apply(&self, c: Control) -> Option<Event> {
        let mut s = self.shared.lock().expect("no panics while locked");
        Some(match c {
            Control::Player { player } => {
                let event = match s.players.iter_mut().find(|p| p.slot == player.slot) {
                    Some(p) => {
                        *p = player.clone();
                        Event::PlayerChanged(player)
                    }
                    None => {
                        s.players.push(player.clone());
                        Event::Joined(player)
                    }
                };
                s.info.players = s.players.len() as u16;
                event
            }
            Control::PlayerLeft { slot, reason } => {
                let i = s.players.iter().position(|p| p.slot == slot)?;
                let player = s.players.remove(i);
                s.info.players = s.players.len() as u16;
                Event::Left { player, reason }
            }
            Control::Host { slot } => {
                s.players.iter_mut().for_each(|p| p.host = p.slot == slot);
                Event::HostChanged(s.players.iter().find(|p| p.host)?.clone())
            }
            Control::State { changes } => {
                for (k, v) in &changes {
                    if v.is_null() {
                        s.state.remove(k);
                    } else {
                        s.state.insert(k.clone(), v.clone());
                    }
                }
                Event::StateChanged(Value::Object(changes))
            }
            Control::Room { room } => {
                s.info = room;
                Event::InfoChanged
            }
            Control::Error { code, message } => Event::Refused { code, message },
            Control::Other => return None,
        })
    }
}
