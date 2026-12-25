use crate::{MAX_MESSAGE, Member, Update, Visitor, room::Close, room::Room};
use bytes::Bytes;
use rustmesh_core::{Error, Result};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

/// Players' messages waiting for a script. More than this and it is not keeping up: new ones
/// are dropped, but never who comes and goes.
const WAITING: usize = 2048;

/// What a room tells the script that runs it.
#[derive(Debug)]
pub enum ScriptEvent {
    /// Someone wants in: the answer decides.
    Admit {
        visitor: Visitor,
        answer: oneshot::Sender<Result<()>>,
    },
    Join(Member),
    /// Lost the connection or came back.
    Player(Member),
    Leave {
        slot: u16,
        reason: &'static str,
    },
    Message {
        slot: u16,
        op: u16,
        data: Bytes,
    },
    /// Nothing comes after this.
    End,
}

#[derive(Clone)]
pub(crate) struct Link {
    events: mpsc::UnboundedSender<ScriptEvent>,
    waiting: Arc<AtomicUsize>,
}

impl Link {
    pub fn new(events: mpsc::UnboundedSender<ScriptEvent>) -> Self {
        Self { events, waiting: Arc::default() }
    }

    pub fn tell(&self, event: ScriptEvent) {
        // Fails only when the script is gone, and then the room is closing.
        let _ = self.events.send(event);
    }

    pub fn message(&self, slot: u16, op: u16, data: &[u8]) {
        if self.waiting.load(Ordering::Relaxed) < WAITING {
            self.waiting.fetch_add(1, Ordering::Relaxed);
            self.tell(ScriptEvent::Message { slot, op, data: Bytes::copy_from_slice(data) });
        }
    }
}

/// A script's way to act on its room.
#[derive(Clone)]
pub struct ScriptRoom(pub(crate) Arc<Room>);

impl ScriptRoom {
    pub fn id(&self) -> Uuid {
        self.0.id
    }

    pub fn code(&self) -> &str {
        &self.0.code
    }

    /// Asks the script whether this visitor may enter.
    pub async fn admit(&self, visitor: &Visitor) -> Result<()> {
        let link = self.0.script_link().ok_or(Error::NotFound("room"))?;
        let (answer, wait) = oneshot::channel();
        link.tell(ScriptEvent::Admit { visitor: visitor.clone(), answer });
        match tokio::time::timeout(Duration::from_secs(5), wait).await {
            Ok(Ok(result)) => result,
            _ => Err(Error::ScriptFailed),
        }
    }

    /// Call it for every message taken from the queue.
    pub fn took_message(&self) {
        if let Some(link) = self.0.script_link() {
            link.waiting.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// To one slot, or to everyone with 65535. Returns false if it is too large.
    pub fn send(&self, op: u16, to: u16, data: &[u8]) -> bool {
        let fits = data.len() <= MAX_MESSAGE;
        if fits {
            self.0.script_send(op, to, data);
        }
        fits
    }

    pub fn update(&self, update: Update) -> Result<()> {
        self.0.script_update(update)
    }

    pub fn kick(&self, slot: u16) {
        self.0.kick_slot(slot);
    }

    pub fn close(&self) {
        self.0.close(Close::Closed);
    }

    /// Ends the room because its script stopped working.
    pub fn fail(&self) {
        self.0.close(Close::ScriptFailed);
    }
}
