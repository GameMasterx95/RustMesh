//! Rooms over HTTP (create, find, get a ticket) and WebSocket (play).
use crate::{
    AppState,
    api::Auth,
    cluster::Waiting,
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
use rustmesh_cluster::{balance::Pings, matchmaker::Wanted, messages::CreateRoom};
use rustmesh_core::{Error, ProjectId, Result, audit, limiter::Limit, projects::Access};
use rustmesh_realtime::{
    Close, Connection, MAX_MESSAGE, NewRoom, Out, Rooms, Update, Visitor, Which,
};
use rustmesh_runtime::user_json;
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

/// How to ask for a room: what it is like, and how far the servers are.
#[derive(Deserialize)]
pub struct Create {
    #[serde(flatten)]
    new: NewRoom,
    #[serde(default)]
    pings: Pings,
}

pub async fn create(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Extension(access): Extension<Access>,
    auth: Auth,
    Body(b): Body<Create>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let user = user_json(&auth.player);
    let visitor = visitor(auth);
    let player = visitor.player;
    s.limiter.hit(&format!("room-create:{project}:{player}"), CREATE).await?;
    let ask = CreateRoom {
        project: project.clone(),
        id: Uuid::nil(),
        code: String::new(),
        user,
        visitor,
        new: b.new,
        script: access.script_version,
    };
    let (room, url) = s.cluster.create_room(ask, &[b.pings], 1).await?;
    Ok((StatusCode::CREATED, Json(s.cluster.entry(&project, &room, url.as_deref(), player)?)))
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
    let player = visitor.player;
    s.limiter.hit(&format!("room-join:{project}:{player}"), JOIN).await?;
    let which = match (b.room, b.code.as_deref()) {
        (Some(id), None) => Which::Id(id),
        (None, Some(code)) => Which::Code(code),
        _ => return Err(Error::invalid("invalid_request", "send either room or code").into()),
    };
    let (room, url) = s.cluster.join_room(&project, which, visitor, b.password).await?;
    Ok(Json(s.cluster.entry(&project, &room, url.as_deref(), player)?))
}

/// Servers that may hold a room, for the game to measure.
pub async fn servers(State(s): State<AppState>) -> Json<Value> {
    Json(s.cluster.hosting())
}

// Matchmaking ----------------------------------------------------------------------

#[derive(Deserialize)]
pub struct FindMatch {
    #[serde(flatten)]
    wanted: Wanted,
    #[serde(default)]
    pings: Pings,
}

pub async fn find_match(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Extension(access): Extension<Access>,
    auth: Auth,
    Body(b): Body<FindMatch>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let user = user_json(&auth.player);
    let visitor = visitor(auth);
    let player = visitor.player;
    s.limiter.hit(&format!("room-join:{project}:{player}"), JOIN).await?;
    let who = Waiting { visitor, user, script: access.script_version };
    let now = Instant::now();
    let ticket = s.cluster.matchmaker.add(&project, player, who, b.wanted, b.pings, now)?;
    Ok((StatusCode::CREATED, Json(json!({ "id": ticket }))))
}

/// Answers when there is a match, or after 20 seconds to be asked again.
pub async fn wait_match(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    auth: Auth,
    Params((_, ticket)): Params<(String, Uuid)>,
) -> ApiResult<Json<Value>> {
    let player = auth.player.id;
    let mut outcome = s.cluster.matchmaker.watch(&project, player, ticket, Instant::now())?;
    let ready = outcome.wait_for(Option::is_some);
    let found = match tokio::time::timeout(Duration::from_secs(20), ready).await {
        Ok(Ok(found)) => found.clone(),
        // Replaced by another request of the same player.
        Ok(Err(_)) => return Err(Error::NotFound("matchmaking ticket").into()),
        Err(_) => None,
    };
    match found {
        None => Ok(Json(json!({ "matched": null }))),
        Some(result) => {
            s.cluster.matchmaker.cancel(&project, player);
            match result {
                Ok(entry) => Ok(Json(json!({ "matched": entry }))),
                Err((code, message)) => Err(Error::Refused { code, message }.into()),
            }
        }
    }
}

pub async fn cancel_match(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    auth: Auth,
) -> StatusCode {
    s.cluster.matchmaker.cancel(&project, auth.player.id);
    StatusCode::NO_CONTENT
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
    let rooms = s.cluster.list_rooms(&project, wanted.as_ref(), q.all, q.limit.unwrap_or(50));
    Ok(Json(json!({ "rooms": rooms })))
}

pub async fn server_list(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
) -> Json<Value> {
    Json(json!({ "rooms": s.cluster.room_details(&project) }))
}

pub async fn server_close(
    State(s): State<AppState>,
    Extension(project): Extension<ProjectId>,
    Params((_, room)): Params<(String, Uuid)>,
    crate::http::ClientIp(ip): crate::http::ClientIp,
) -> ApiResult<StatusCode> {
    s.cluster.close_room(&project, room).await?;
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
                Ok(connection) => {
                    let (code, why) = play(&s, &project, &mut ws, connection).await;
                    (code, why.to_owned())
                }
                Err(e) => (FINAL, e.status_and_code().1.to_owned()),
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
            let t = s.cluster.verify_ticket(project, &ticket)?;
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
                    let error = json!({ "type": "error", "code": e.status_and_code().1, "message": e.to_string() });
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
                    && !s.cluster.session_open(project, id).await
                {
                    connection.leave();
                    return (FINAL, Close::SignedOut.reason());
                }
            }
        }
    }
}
