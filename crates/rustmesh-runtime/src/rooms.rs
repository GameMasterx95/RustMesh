//! Rooms run by a script: one instance each, fed with what happens in the room.
use crate::{
    Loaded, Scripts, THREADS,
    host::{Script, State},
    logs::Level,
    refused,
};
use rustmesh_core::{Error, ProjectId, Result};
use rustmesh_realtime::{NewRoom, Place, RoomInfo, Rooms, ScriptEvent, ScriptRoom, Visitor};
use serde_json::{Value, json};
use std::{
    future::Future,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, oneshot},
    time::{MissedTickBehavior, timeout},
};
use wasmtime::Store;

/// For each thing that happens in a room. A game that takes this long is already broken.
const EVENT_TIME: Duration = Duration::from_secs(2);
const MAX_ROOMS: usize = 1000;

/// Counts a running room for as long as it lives.
struct Counted(Arc<Scripts>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.rooms.fetch_sub(1, Ordering::Relaxed);
    }
}

struct Running {
    script: Script,
    store: Store<State>,
    room: ScriptRoom,
    _counted: Counted,
}

/// A room to be run by a script.
pub struct ScriptedRoom<'a> {
    /// `None` lets this server choose its id and code.
    pub place: Option<Place>,
    /// The creator as scripts see them, from [`crate::user_json`].
    pub user: &'a Value,
    pub visitor: &'a Visitor,
    pub new: NewRoom,
}

impl Scripts {
    /// Creates a room of a kind the script defines, and waits for the script to accept it.
    pub async fn create_room(
        self: &Arc<Self>,
        script: &Arc<Loaded>,
        rooms: &Rooms,
        project: &ProjectId,
        wanted: ScriptedRoom<'_>,
    ) -> Result<RoomInfo> {
        let ScriptedRoom { place, user, visitor, new } = wanted;
        let kind = new.kind.clone().unwrap_or_default();
        let kind = script.manifest.rooms.iter().find(|r| r.kind == kind).cloned();
        let kind = kind.ok_or(Error::NotFound("kind of room"))?;
        if self.rooms.fetch_add(1, Ordering::Relaxed) >= MAX_ROOMS {
            self.rooms.fetch_sub(1, Ordering::Relaxed);
            return Err(Error::Conflict { code: "server_busy", message: "too many rooms now" });
        }
        let counted = Counted(self.clone());
        let params = new.params.clone();
        let (events, queue) = mpsc::unbounded_channel();
        let (info, room) = rooms.create_scripted(project, place, visitor, new, events)?;
        let options = json!({
            "kind": kind.kind, "id": info.id, "code": info.code, "name": info.name,
            "max_players": info.max_players, "private": info.private, "metadata": info.metadata,
            "params": params, "creator": user,
        });
        let (ready, started) = oneshot::channel();
        let (scripts, loaded) = (self.clone(), script.clone());
        THREADS.spawn(async move {
            let source = format!("{} {}", kind.kind, room.code());
            match scripts.start(&loaded, room.clone(), counted, &source, options).await {
                Ok(running) => {
                    let _ = ready.send(Ok(()));
                    let end = running.live(queue, kind.tick_rate).await;
                    if let Err(why) = end {
                        scripts.log(&loaded.project, Level::Error, &source, &why);
                        room.fail();
                    }
                }
                Err(e) => {
                    room.fail();
                    let _ = ready.send(Err(e));
                }
            }
        });
        started.await.map_err(|_| Error::ScriptFailed)??;
        Ok(info)
    }

    async fn start(
        self: &Arc<Self>,
        loaded: &Loaded,
        room: ScriptRoom,
        counted: Counted,
        source: &str,
        options: Value,
    ) -> Result<Running> {
        let mut store = self.store(loaded, source);
        store.data_mut().room = Some(room.clone());
        let begin = async {
            let script = loaded.code.instantiate_async(&mut store).await?;
            let answer = script.call_room_create(&mut store, &options.to_string()).await?;
            Ok::<_, wasmtime::Error>((script, answer))
        };
        let result = timeout(EVENT_TIME, begin).await;
        let (script, answer) = self.explain(&loaded.project, source, Some(result))?;
        answer.map_err(refused)?;
        Ok(Running { script, store, room, _counted: counted })
    }
}

/// Runs one step within the time limit; the error is a line for the log.
async fn step<T>(work: impl Future<Output = wasmtime::Result<T>>) -> Result<T, String> {
    match timeout(EVENT_TIME, work).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(format!("the room stopped: {}", e.root_cause())),
        Err(_) => Err("the room stopped: it took too long".into()),
    }
}

impl Running {
    async fn live(
        mut self,
        mut queue: mpsc::UnboundedReceiver<ScriptEvent>,
        tick_rate: u16,
    ) -> Result<(), String> {
        let every = Duration::from_secs_f64(1.0 / f64::from(tick_rate.max(1)));
        let mut ticks = tokio::time::interval(every);
        // A late tick is not made up for: it only reports more seconds.
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut last = Instant::now();
        loop {
            tokio::select! {
                event = queue.recv() => {
                    let Some(event) = event else { return Ok(()) };
                    if !self.event(event).await? {
                        return Ok(());
                    }
                }
                _ = ticks.tick(), if tick_rate > 0 => {
                    let seconds = last.elapsed().as_secs_f32();
                    last = Instant::now();
                    step(self.script.call_room_tick(&mut self.store, seconds)).await?;
                }
            }
        }
    }

    /// Returns false after the last event.
    async fn event(&mut self, event: ScriptEvent) -> Result<bool, String> {
        let (script, store) = (&self.script, &mut self.store);
        let person = |m: rustmesh_realtime::Member| {
            json!({ "slot": m.slot, "id": m.id, "name": m.name, "connected": m.connected })
                .to_string()
        };
        match event {
            ScriptEvent::Admit { visitor, answer } => {
                let user = json!({
                    "id": visitor.player, "display_name": visitor.name,
                    "username": visitor.username, "email": null,
                });
                let result = step(script.call_room_admit(store, &user.to_string())).await?;
                let _ = answer.send(result.map_err(refused));
            }
            ScriptEvent::Join(m) => step(script.call_room_join(store, &person(m))).await?,
            ScriptEvent::Player(m) => step(script.call_room_player(store, &person(m))).await?,
            ScriptEvent::Leave { slot, reason } => {
                step(script.call_room_leave(store, slot, reason)).await?;
            }
            ScriptEvent::Message { slot, op, data } => {
                self.room.took_message();
                step(script.call_room_message(store, slot, op, &data)).await?;
            }
            ScriptEvent::End => {
                step(script.call_room_end(store)).await?;
                return Ok(false);
            }
        }
        Ok(true)
    }
}
