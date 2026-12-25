use chrono::{DateTime, Utc};
use rustmesh_core::ProjectId;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
};

/// Kept in memory, per project.
const KEEP: usize = 1000;
const MAX_MESSAGE: usize = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    /// Grows by one: ask for the entries after the last you have.
    pub seq: u64,
    pub at: DateTime<Utc>,
    pub level: Level,
    /// The function, hook or room that wrote it.
    pub source: String,
    pub message: String,
}

#[derive(Default)]
struct Project {
    last: u64,
    entries: VecDeque<Entry>,
}

pub struct Logs {
    projects: Mutex<HashMap<ProjectId, Project>>,
    /// Lines to send to another server.
    outbox: Option<Mutex<VecDeque<(ProjectId, Entry)>>>,
}

impl Logs {
    pub fn new(ship: bool) -> Self {
        Self { projects: Mutex::default(), outbox: ship.then(Mutex::default) }
    }

    pub fn add(&self, project: &ProjectId, level: Level, source: &str, message: &str) {
        let entry = Entry {
            seq: 0,
            at: Utc::now(),
            level,
            source: source.into(),
            message: message.chars().take(MAX_MESSAGE).collect(),
        };
        if let Some(outbox) = &self.outbox {
            let mut outbox = outbox.lock().expect("no panics while locked");
            if outbox.len() == KEEP {
                outbox.pop_front();
            }
            outbox.push_back((project.clone(), entry.clone()));
        }
        self.insert(project, entry);
    }

    pub fn insert(&self, project: &ProjectId, mut entry: Entry) {
        let mut map = self.projects.lock().expect("no panics while locked");
        let p = map.entry(project.clone()).or_default();
        p.last += 1;
        entry.seq = p.last;
        if p.entries.len() == KEEP {
            p.entries.pop_front();
        }
        p.entries.push_back(entry);
    }

    pub fn take(&self) -> Vec<(ProjectId, Entry)> {
        let Some(outbox) = &self.outbox else { return Vec::new() };
        outbox.lock().expect("no panics while locked").drain(..).collect()
    }

    /// Oldest first. A number larger than the last means the server restarted: everything
    /// is new again.
    pub fn after(&self, project: &ProjectId, seq: u64) -> Vec<Entry> {
        let map = self.projects.lock().expect("no panics while locked");
        let Some(p) = map.get(project) else { return Vec::new() };
        let seq = if seq > p.last { 0 } else { seq };
        p.entries.iter().filter(|e| e.seq > seq).cloned().collect()
    }
}
