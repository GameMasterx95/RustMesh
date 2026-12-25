//! What this server remembers about its place in a cluster. It is a file and not a table,
//! because it also says which database to open.
use crate::identity::{Fingerprint, write_private};
use rustmesh_core::{Error, Result, ids};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{RwLock, RwLockReadGuard},
};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum Role {
    /// Alone or at the head of a cluster.
    Main,
    Node(Box<Node>),
}

/// What a node knows about its cluster.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Node {
    /// This server's id in the cluster.
    pub id: Uuid,
    pub cluster: Cluster,
    /// The term this node last voted in, so that it votes once.
    #[serde(default)]
    pub voted: u64,
    /// Set if this node keeps a copy of the main's data.
    #[serde(default)]
    pub standby: Option<Standby>,
}

/// Told by the main and refreshed with every heartbeat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cluster {
    /// Name of the main server, for people.
    pub name: String,
    pub main: Fingerprint,
    /// Public half of the key that signs room tickets.
    pub ticket_key: [u8; 32],
    /// May become the main.
    pub standby: Option<Fingerprint>,
    /// The standby takes over by itself.
    pub automatic: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Standby {
    /// Name of the main's database, reached through the link.
    pub source: String,
    /// The copy, on this server.
    pub database: String,
    pub slot: String,
    pub user: String,
    pub password: String,
    /// Signs sessions and tickets, so that they stay valid after taking over.
    pub signing_seed: [u8; 32],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Local {
    /// Half of the link key.
    pub secret: [u8; 32],
    /// Grows each time a standby takes over. Whoever has the highest is the main.
    pub term: u64,
    #[serde(flatten)]
    pub role: Role,
    /// Database to use instead of the configured one, after taking over.
    #[serde(default)]
    pub database: Option<String>,
    /// Another server took over while this one was away: it must not serve again.
    #[serde(default)]
    pub replaced: bool,
}

pub struct LocalFile {
    path: PathBuf,
    state: RwLock<Local>,
}

impl LocalFile {
    pub fn open(path: &Path) -> Result<Self> {
        let state = match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| Error::Internal(format!("{}: {e}", path.display())))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Local {
                secret: ids::random_bytes(),
                term: 1,
                role: Role::Main,
                database: None,
                replaced: false,
            },
            Err(e) => return Err(Error::Internal(format!("{}: {e}", path.display()))),
        };
        let file = Self { path: path.to_owned(), state: RwLock::new(state) };
        file.change(|_| ())?;
        Ok(file)
    }

    /// Without touching the file, for commands that run beside the server.
    pub fn read(path: &Path) -> Result<Local> {
        let bytes =
            fs::read(path).map_err(|e| Error::Internal(format!("{}: {e}", path.display())))?;
        serde_json::from_slice(&bytes).map_err(Error::internal)
    }

    pub fn get(&self) -> RwLockReadGuard<'_, Local> {
        self.state.read().expect("no panics while locked")
    }

    /// Saved to disk before anyone sees it, so that a vote is never forgotten in a crash.
    pub fn change<T>(&self, f: impl FnOnce(&mut Local) -> T) -> Result<T> {
        let mut state = self.state.write().expect("no panics while locked");
        let mut next = state.clone();
        let result = f(&mut next);
        let bytes = serde_json::to_vec_pretty(&next).map_err(Error::internal)?;
        write_private(&self.path, &bytes)
            .map_err(|e| Error::Internal(format!("{}: {e}", self.path.display())))?;
        *state = next;
        Ok(result)
    }

    pub fn node(&self) -> Option<Node> {
        match &self.get().role {
            Role::Node(n) => Some((**n).clone()),
            Role::Main => None,
        }
    }
}
