//! What servers say to each other.
use crate::local::{Cluster, Standby};
use rustmesh_core::{ProjectId, storage};
use rustmesh_realtime::{NewRoom, RoomDetails, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

/// Servers with different numbers do not understand each other.
pub const PROTOCOL: u32 = 1;

/// Which of a player's sessions ended.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum Sessions {
    All,
    Only(Uuid),
    Except(Uuid),
}

impl Sessions {
    pub fn includes(self, session: Uuid) -> bool {
        match self {
            Self::All => true,
            Self::Only(id) => id == session,
            Self::Except(id) => id != session,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRoom {
    pub project: ProjectId,
    pub id: Uuid,
    pub code: String,
    /// The creator as scripts see them.
    pub user: Value,
    pub visitor: Visitor,
    pub new: NewRoom,
    pub script: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinRoom {
    pub project: ProjectId,
    pub room: Uuid,
    pub visitor: Visitor,
    pub password: Option<String>,
}

/// Calls to a node, by its main except where noted.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ToNode {
    /// From whoever has the link key.
    Link {
        secret: [u8; 32],
        protocol: u32,
        id: Uuid,
        term: u64,
        cluster: Cluster,
    },
    /// Every second. Also how a new main introduces itself.
    Status {
        term: u64,
        cluster: Cluster,
        everything: bool,
    },
    Unlink,
    Create(CreateRoom),
    Join(JoinRoom),
    SignOut {
        project: ProjectId,
        player: Uuid,
        sessions: Sessions,
    },
    CloseRoom {
        project: ProjectId,
        room: Uuid,
    },
    CloseProject {
        project: ProjectId,
    },
    Kick {
        project: ProjectId,
        room: Uuid,
        player: Uuid,
    },
    StartStandby(Standby),
    StopStandby,
    /// From the standby: how many seconds ago did you hear from the main?
    Heard,
    /// From the standby: may I take over?
    Vote {
        term: u64,
    },
}

/// Calls to the main from its nodes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ToMain {
    /// Answered with the manifest, and the code as the body.
    Script {
        project: ProjectId,
        version: i32,
    },
    Get {
        project: ProjectId,
        owner: Option<Uuid>,
        collection: String,
        key: String,
    },
    List {
        project: ProjectId,
        filter: storage::ListFilter,
    },
    Apply {
        project: ProjectId,
        ops: Vec<storage::Op>,
    },
    Player {
        project: ProjectId,
        id: Uuid,
    },
    SessionOpen {
        project: ProjectId,
        session: Uuid,
    },
    /// From the standby: becomes a tunnel to the main's database.
    Database,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Linked {
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomReport {
    pub project: ProjectId,
    pub room: RoomDetails,
    /// Whether it appears in lists, and whether someone else fits.
    pub listed: bool,
    pub free: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogLine {
    pub project: ProjectId,
    pub entry: Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StandbyState {
    /// The first copy is complete, so it could take over.
    pub ready: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Status {
    pub version: String,
    /// 0 to 100.
    pub cpu: f64,
    pub memory: u64,
    pub memory_total: u64,
    /// Rooms that changed since the last status, and those that are over.
    pub changed: Vec<RoomReport>,
    pub gone: Vec<(ProjectId, Uuid)>,
    pub logs: Vec<LogLine>,
    pub standby: Option<StandbyState>,
}
