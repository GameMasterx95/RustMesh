use chrono::{DateTime, Utc};
use rustmesh_core::ProjectId;
use serde::Serialize;
use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
};

/// Kept in memory, per project.
const KEEP: usize = 1000;
const MAX_MESSAGE: usize = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, Serialize)]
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

#[derive(Default)]
pub struct Logs(Mutex<HashMap<ProjectId, Project>>);

impl Logs {
    pub fn add(&self, project: &ProjectId, level: Level, source: &str, message: &str) {
        let mut map = self.0.lock().expect("no panics while locked");
        let p = map.entry(project.clone()).or_default();
        p.last += 1;
        if p.entries.len() == KEEP {
            p.entries.pop_front();
        }
        p.entries.push_back(Entry {
            seq: p.last,
            at: Utc::now(),
            level,
            source: source.into(),
            message: message.chars().take(MAX_MESSAGE).collect(),
        });
    }

    /// Oldest first. A number larger than the last means the server restarted: everything
    /// is new again.
    pub fn after(&self, project: &ProjectId, seq: u64) -> Vec<Entry> {
        let map = self.0.lock().expect("no panics while locked");
        let Some(p) = map.get(project) else { return Vec::new() };
        let seq = if seq > p.last { 0 } else { seq };
        p.entries.iter().filter(|e| e.seq > seq).cloned().collect()
    }
}
