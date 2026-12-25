//! Rooms over HTTP (create, find, get a ticket) and WebSocket (play).
use crate::{
    AppState,
    api::Auth,
    http::{ApiResult, Body, Params, Search},
};
use axum::{
    Extension, Json,
    extract::{
        State,
        ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade},
    },
    http::StatusCode,
    response::Response,
};
use rustmesh_core::{Error, ProjectId, Result, audit, limiter::Limit, players, projects::Access};
use rustmesh_realtime::{
    Close, Connection, MAX_MESSAGE, NewRoom, Out, RoomInfo, Rooms, Update, Visitor, Which,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};
use uuid::Uuid;

const CREATE: Limit = Limit { max: 20, window_secs: 60 };
/// Also what stops someone from trying codes and passwords one after another.
const JOIN: Limit = Limit { max: 30, window_secs: 60 };

/// Close codes from 4000 mean "do not reconnect". The reason carries our error code.
const FINAL: u16 = 4000;
const TRY_AGAIN: u16 = 1013;

pub fn keep_tidy(rooms: &Arc<Rooms>) {
    let rooms = Arc::downgrade(rooms);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let Some(rooms) = rooms.upgrade() else { return };
            rooms.sweep(Instant::now());
        }
    });
}

fn visitor(auth: Auth) -> Visitor {
    let p = auth.player;
    Visitor {
        player: p.id,
        session: auth.session,
        name: p.display_name.or(p.username.clone()),
        username: p.username,
        avatar_url: p.avatar_url,
    }
}

fn entry(
    s: &AppState,
    project: &ProjectId,
    room: RoomInfo,
    player: Uuid,
) -> ApiResult<Json<Value>> {
    let ticket = s.signer.issue_ticket(project, room.id, player)?;
    // `server` will name another machine once rooms can live in a cluster.
    Ok(Json(json!({ "room": room, "ticket": ticket, "server": null })))
}

pub async fn create(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Extension(access): Extension<Access>,
    auth: Auth,
    Body(new): Body<NewRoom>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let player = auth.player.clone();
    let visitor = visitor(auth);
    s.limiter.hit(&format!("room-create:{project}:{}", visitor.player), CREATE).await?;
    let room = if new.kind.is_some() {
        let script = s.scripts.get(&project, access.script_version).await?;
        let script = script.ok_or(Error::NotFound("kind of room"))?;
        let creator = (&player, &visitor);
        s.scripts.create_room(&script, &s.rooms, &project, creator, new).await?
    } else {
        s.rooms.create(&project, &visitor, new)?
    };
    Ok((StatusCode::CREATED, entry(&s, &project, room, visitor.player)?))
}

#[derive(Deserialize)]
pub struct Join {
    room: Option<Uuid>,
    code: Option<String>,
    password: Option<String>,
}

pub async fn join(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    auth: Auth,
    Body(b): Body<Join>,
) -> ApiResult<Json<Value>> {
    let visitor = visitor(auth);
    s.limiter.hit(&format!("room-join:{project}:{}", visitor.player), JOIN).await?;
    let which = match (b.room, b.code.as_deref()) {
        (Some(id), None) => Which::Id(id),
        (None, Some(code)) => Which::Code(code),
        _ => return Err(Error::invalid("invalid_request", "send either room or code").into()),
    };
    let id = match which {
        Which::Id(id) => id,
        Which::Code(code) => s.rooms.id_of(&project, code)?,
    };
    // First what the server checks by itself, so that a wrong password never reaches the script.
    s.rooms.check(&project, id, &visitor, b.password.as_deref())?;
    if let Some(script) = s.rooms.script_of(&project, Which::Id(id))? {
        script.admit(&visitor).await?;
    }
    let which = Which::Id(id);
    let room = s.rooms.reserve(&project, which, &visitor, b.password.as_deref())?;
    entry(&s, &project, room, visitor.player)
}

#[derive(Deserialize)]
pub struct ListQuery {
    #[serde(rename = "where")]
    contains: Option<String>,
    /// Also rooms that are full or closed to new players.
    #[serde(default)]
    all: bool,
    limit: Option<usize>,
}

pub async fn list(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    _auth: Auth,
    Search(q): Search<ListQuery>,
) -> ApiResult<Json<Value>> {
    let wanted: Option<Value> = q
        .contains
        .map(|w| serde_json::from_str(&w))
        .transpose()
        .map_err(|_| Error::invalid("invalid_request", "where must be valid JSON"))?;
    let rooms = s.rooms.list(&project, wanted.as_ref(), q.all, q.limit.unwrap_or(50));
    Ok(Json(json!({ "rooms": rooms })))
}

pub async fn server_list(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
) -> Json<Value> {
    Json(json!({ "rooms": s.rooms.details(&project) }))
}

pub async fn server_close(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Params((_, room)): Params<(String, Uuid)>,
    crate::http::ClientIp(ip): crate::http::ClientIp,
) -> ApiResult<StatusCode> {
    s.rooms.close(&project, room)?;
    let target = room.to_string();
    audit::record(&s.db, "private key", "room.close", Some(&project), Some(&target), &ip).await?;
    Ok(StatusCode::NO_CONTENT)
}

// Socket ---------------------------------------------------------------------------

/// The ticket goes in the first message and not in the address, which ends up in logs.
pub async fn socket(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    ws: WebSocketUpgrade,
) -> Response {
    ws.max_message_size(MAX_MESSAGE + 4).max_frame_size(MAX_MESSAGE + 4).on_upgrade(
        async move |mut ws| {
            let (code, reason) = match hello(&s, &project, &mut ws).await {
                Ok(connection) => play(&s, &project, &mut ws, connection).await,
                Err(e) => (FINAL, code_of(&e)),
            };
            let frame = CloseFrame { code, reason: reason.into() };
            let _ = send(&mut ws, Message::Close(Some(frame))).await;
            // Gives the close frame time to arrive before the connection is cut.
            let _ = tokio::time::timeout(Duration::from_secs(2), async {
                while let Some(Ok(_)) = ws.recv().await {}
            })
            .await;
        },
    )
}

fn code_of(e: &Error) -> &'static str {
    match e {
        Error::Invalid { code, .. }
        | Error::Unauthorized { code, .. }
        | Error::Forbidden { code, .. }
        | Error::Conflict { code, .. } => code,
        Error::NotFound(_) => "not_found",
        Error::RateLimited { .. } => "rate_limited",
        _ => "internal",
    }
}

/// A send that does not finish means a dead connection, and must not hold the task.
async fn send(ws: &mut WebSocket, m: Message) -> bool {
    matches!(tokio::time::timeout(Duration::from_secs(10), ws.send(m)).await, Ok(Ok(())))
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Hello {
    Join { ticket: String },
    Resume { room: Uuid, token: String },
}

async fn hello(s: &AppState, project: &ProjectId, ws: &mut WebSocket) -> Result<Connection> {
    const EXPECTED: Error =
        Error::unauthorized("invalid_ticket", "the first message must be a ticket");
    let first = tokio::time::timeout(Duration::from_secs(10), ws.recv()).await;
    let Ok(Some(Ok(Message::Text(text)))) = first else { return Err(EXPECTED) };
    match serde_json::from_str(&text).map_err(|_| EXPECTED)? {
        Hello::Join { ticket } => {
            let t = s.signer.verify_ticket(project, &ticket)?;
            s.rooms.enter(project, t.room, t.sub)
        }
        Hello::Resume { room, token } => s.rooms.resume(project, room, &token),
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Command {
    Leave,
    Kick { slot: u16 },
    Update(Update),
    Ping { t: Value },
}

/// Allows bursts, and on average `RATE` messages and `BYTES` bytes per second.
struct Budget {
    messages: f64,
    bytes: f64,
    at: Instant,
}

impl Budget {
    const RATE: f64 = 120.0;
    const BYTES: f64 = 512.0 * 1024.0;

    fn new() -> Self {
        Self { messages: Self::RATE * 2.0, bytes: Self::BYTES * 2.0, at: Instant::now() }
    }

    fn spend(&mut self, bytes: usize) -> bool {
        let seconds = self.at.elapsed().as_secs_f64();
        self.at = Instant::now();
        self.messages = (self.messages + seconds * Self::RATE).min(Self::RATE * 2.0) - 1.0;
        self.bytes = (self.bytes + seconds * Self::BYTES).min(Self::BYTES * 2.0) - bytes as f64;
        self.messages >= 0.0 && self.bytes >= 0.0
    }
}

/// Runs until the connection ends, and says how to close it.
async fn play(
    s: &AppState,
    project: &ProjectId,
    ws: &mut WebSocket,
    mut connection: Connection,
) -> (u16, &'static str) {
    let mut budget = Budget::new();
    let mut heard = Instant::now();
    let mut beat = tokio::time::interval(Duration::from_secs(10));
    let mut beats = 0u32;
    loop {
        tokio::select! {
            out = connection.outgoing.recv() => {
                let message = match out {
                    Some(Out::Text(t)) => match Utf8Bytes::try_from(t) {
                        Ok(t) => Message::Text(t),
                        Err(_) => continue,
                    },
                    Some(Out::Binary(b)) => Message::Binary(b),
                    Some(Out::Close(Close::Restart)) => return (1012, Close::Restart.reason()),
                    Some(Out::Close(why)) => return (FINAL, why.reason()),
                    // The room cut us off for being slow. Coming back is fine.
                    None => return (TRY_AGAIN, "too_slow"),
                };
                if !send(ws, message).await {
                    return (TRY_AGAIN, "lost");
                }
            }
            incoming = ws.recv() => {
                let Some(Ok(message)) = incoming else { return (TRY_AGAIN, "lost") };
                heard = Instant::now();
                let result = match message {
                    Message::Binary(b) => {
                        if !budget.spend(b.len()) {
                            connection.leave();
                            return (FINAL, "rate_limited");
                        }
                        s.metrics.messages.fetch_add(1, Ordering::Relaxed);
                        connection.relay(&b)
                    }
                    Message::Text(t) => {
                        if !budget.spend(t.len()) {
                            connection.leave();
                            return (FINAL, "rate_limited");
                        }
                        match serde_json::from_str(&t) {
                            Ok(Command::Leave) => {
                                connection.leave();
                                return (FINAL, Close::Left.reason());
                            }
                            Ok(Command::Kick { slot }) => connection.kick(slot),
                            Ok(Command::Update(u)) => connection.update(u),
                            Ok(Command::Ping { t }) => {
                                let pong = json!({ "type": "pong", "t": t }).to_string();
                                if !send(ws, Message::Text(pong.into())).await {
                                    return (TRY_AGAIN, "lost");
                                }
                                Ok(())
                            }
                            Err(e) => Err(Error::invalid("invalid_message", e.to_string())),
                        }
                    }
                    // A close without "leave" may be a phone changing networks.
                    Message::Close(_) => return (1000, "lost"),
                    Message::Ping(_) | Message::Pong(_) => Ok(()),
                };
                if let Err(e) = result {
                    let error = json!({ "type": "error", "code": code_of(&e), "message": e.to_string() });
                    if !send(ws, Message::Text(error.to_string().into())).await {
                        return (TRY_AGAIN, "lost");
                    }
                }
            }
            _ = beat.tick() => {
                if heard.elapsed() > Duration::from_secs(25)
                    || !send(ws, Message::Ping(Default::default())).await
                {
                    return (TRY_AGAIN, "lost");
                }
                beats += 1;
                // Sign-outs act at once; this catches sessions that ended in other ways.
                if beats.is_multiple_of(6)
                    && let Some(id) = connection.session()
                    && let Ok(false) = players::session_open(&s.db, project, id).await
                {
                    connection.leave();
                    return (FINAL, Close::SignedOut.reason());
                }
            }
        }
    }
}
