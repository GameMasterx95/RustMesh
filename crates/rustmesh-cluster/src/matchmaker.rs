//! Puts players who want the same game together. Only the main server runs it, in memory.
use crate::balance::Pings;
use rustmesh_core::{Error, ProjectId, Result};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::sync::watch;
use uuid::Uuid;

/// Someone who stopped asking has closed the game.
const FORGET: Duration = Duration::from_secs(40);
const MAX_TICKETS: usize = 100_000;

/// A number that has to be close to the others', such as a skill rating.
#[derive(Debug, Clone, Deserialize)]
pub struct Range {
    pub value: f64,
    pub within: f64,
    /// Accepts this much more for every second of waiting.
    #[serde(default)]
    pub widen_per_second: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Wanted {
    pub min_players: u16,
    pub max_players: u16,
    /// With `min_players` reached, how long to hope for more.
    #[serde(default = "patience")]
    pub patience_seconds: f64,
    /// Players only meet others with exactly the same: mode, map, version…
    #[serde(default)]
    pub same: Value,
    #[serde(default)]
    pub near: BTreeMap<String, Range>,
    /// The room to create, also equal for all.
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub params: Value,
}

fn patience() -> f64 {
    5.0
}

impl Wanted {
    pub fn check(&self) -> Result<()> {
        let bad = |m: &str| Err(Error::invalid("invalid_request", m));
        if self.min_players < 2 || self.min_players > self.max_players || self.max_players > 100 {
            return bad("a match has 2 to 100 players, and min_players is not above max_players");
        }
        let finite =
            |r: &Range| r.value.is_finite() && r.within >= 0.0 && r.widen_per_second >= 0.0;
        if self.near.len() > 8 || !self.near.values().all(finite) {
            return bad("near takes up to 8 numbers, with ranges of zero or more");
        }
        if self.same.to_string().len() + self.params.to_string().len() > 4096 {
            return bad("same and params take up to 4 KB");
        }
        if !(0.0..=300.0).contains(&self.patience_seconds) {
            return bad("patience_seconds goes from 0 to 300");
        }
        Ok(())
    }

    /// Players with different groups never meet.
    fn group(&self, project: &ProjectId) -> String {
        let names: Vec<_> = self.near.keys().collect();
        serde_json::json!([
            project,
            self.min_players,
            self.max_players,
            self.same,
            self.kind,
            self.params,
            names
        ])
        .to_string()
    }
}

/// What a player gets in the end: how to enter the room, or why not.
pub type Outcome = Result<Value, (String, String)>;

struct Ticket<P> {
    group: String,
    project: ProjectId,
    who: P,
    player: Uuid,
    wanted: Wanted,
    pings: Pings,
    since: Instant,
    asked: Instant,
    /// Already in a match that is being prepared.
    taken: bool,
    outcome: watch::Sender<Option<Outcome>>,
}

/// Players who will play together, longest wait first.
pub struct Match<P> {
    pub project: ProjectId,
    pub wanted: Wanted,
    pub players: Vec<(Uuid, P)>,
    pub pings: Vec<Pings>,
}

pub struct Matchmaker<P>(Mutex<HashMap<Uuid, Ticket<P>>>);

impl<P> Default for Matchmaker<P> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

fn compatible<P>(a: &Ticket<P>, b: &Ticket<P>, now: Instant) -> bool {
    let reach = |t: &Ticket<P>, r: &Range| {
        r.within + r.widen_per_second * now.duration_since(t.since).as_secs_f64()
    };
    // Same group, so both have the same names.
    a.wanted.near.iter().zip(b.wanted.near.values()).all(|((_, x), y)| {
        // Both have to accept the difference.
        (x.value - y.value).abs() <= reach(a, x).min(reach(b, y))
    })
}

impl<P: Clone> Matchmaker<P> {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, Ticket<P>>> {
        self.0.lock().expect("no panics while locked")
    }

    /// A player waits in one place: this replaces what they asked before.
    pub fn add(
        &self,
        project: &ProjectId,
        player: Uuid,
        who: P,
        wanted: Wanted,
        pings: Pings,
        now: Instant,
    ) -> Result<Uuid> {
        wanted.check()?;
        let mut tickets = self.lock();
        tickets.retain(|_, t| t.player != player || t.project != *project);
        if tickets.len() >= MAX_TICKETS {
            return Err(Error::Conflict {
                code: "server_busy",
                message: "too many players waiting",
            });
        }
        let id = Uuid::now_v7();
        let ticket = Ticket {
            group: wanted.group(project),
            project: project.clone(),
            who,
            player,
            wanted,
            pings,
            since: now,
            asked: now,
            taken: false,
            outcome: watch::channel(None).0,
        };
        tickets.insert(id, ticket);
        Ok(id)
    }

    /// Lets the player wait for the outcome, and notes that they are still there.
    pub fn watch(
        &self,
        project: &ProjectId,
        player: Uuid,
        ticket: Uuid,
        now: Instant,
    ) -> Result<watch::Receiver<Option<Outcome>>> {
        let mut tickets = self.lock();
        let t = tickets.get_mut(&ticket).filter(|t| t.player == player && t.project == *project);
        let t = t.ok_or(Error::NotFound("matchmaking ticket"))?;
        t.asked = now;
        Ok(t.outcome.subscribe())
    }

    pub fn cancel(&self, project: &ProjectId, player: Uuid) {
        self.lock().retain(|_, t| t.player != player || t.project != *project);
    }

    pub fn waiting(&self, project: &ProjectId) -> usize {
        self.lock().values().filter(|t| t.project == *project && !t.taken).count()
    }

    /// Forms every match that is possible now. Tell each player with [`Self::finish`].
    pub fn form(&self, now: Instant) -> Vec<Match<P>> {
        let mut tickets = self.lock();
        tickets.retain(|_, t| now.duration_since(t.asked) < FORGET);
        let mut groups: HashMap<&str, Vec<(&Uuid, &Ticket<P>)>> = HashMap::new();
        for (id, t) in tickets.iter().filter(|(_, t)| !t.taken) {
            groups.entry(&t.group).or_default().push((id, t));
        }
        let mut found: Vec<Vec<Uuid>> = Vec::new();
        for mut waiting in groups.into_values() {
            // Ids are ordered in time, which settles ties.
            waiting.sort_by_key(|(id, t)| (t.since, **id));
            while let Some((_, first)) = waiting.first().copied() {
                let (min, max) = (first.wanted.min_players.into(), first.wanted.max_players.into());
                let mut team: Vec<(&Uuid, &Ticket<P>)> = Vec::new();
                for t in &waiting {
                    if team.len() < max && team.iter().all(|m| compatible(m.1, t.1, now)) {
                        team.push(*t);
                    }
                }
                let waited = now.duration_since(first.since).as_secs_f64();
                if team.len() == max
                    || (team.len() >= min && waited >= first.wanted.patience_seconds)
                {
                    let ids: Vec<Uuid> = team.iter().map(|(id, _)| **id).collect();
                    waiting.retain(|(id, _)| !ids.contains(id));
                    found.push(ids);
                } else {
                    // Others may fit among themselves without this one.
                    waiting.remove(0);
                }
            }
        }
        found
            .into_iter()
            .map(|ids| {
                let mut m = None;
                for id in ids {
                    let t = tickets.get_mut(&id).expect("just listed");
                    t.taken = true;
                    let m = m.get_or_insert_with(|| Match {
                        project: t.project.clone(),
                        wanted: t.wanted.clone(),
                        players: Vec::new(),
                        pings: Vec::new(),
                    });
                    m.players.push((id, t.who.clone()));
                    m.pings.push(t.pings.clone());
                }
                m.expect("teams are not empty")
            })
            .collect()
    }

    pub fn finish(&self, ticket: Uuid, outcome: Outcome) {
        if let Some(t) = self.lock().get(&ticket) {
            t.outcome.send_replace(Some(outcome));
        }
    }

    /// Puts players back in line when their room could not be made.
    pub fn release(&self, tickets: &[Uuid]) {
        let mut all = self.lock();
        for id in tickets {
            if let Some(t) = all.get_mut(id) {
                t.taken = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Queue {
        m: Matchmaker<u32>,
        project: ProjectId,
        start: Instant,
    }

    impl Queue {
        fn new() -> Self {
            Self { m: Matchmaker::default(), project: ProjectId::generate(), start: Instant::now() }
        }
        fn at(&self, seconds: f64) -> Instant {
            self.start + Duration::from_secs_f64(seconds)
        }
        fn add(&self, who: u32, at: f64, wanted: Value) -> Uuid {
            let wanted = serde_json::from_value(wanted).unwrap();
            let player = Uuid::from_u128(who.into());
            self.m.add(&self.project, player, who, wanted, Pings::new(), self.at(at)).unwrap()
        }
        fn form(&self, at: f64) -> Vec<Vec<u32>> {
            let teams = self.m.form(self.at(at));
            teams.into_iter().map(|t| t.players.into_iter().map(|p| p.1).collect()).collect()
        }
    }

    fn duel(same: &str) -> Value {
        json!({ "min_players": 2, "max_players": 2, "same": { "mode": same } })
    }

    #[test]
    fn equal_wishes_meet_in_order_of_arrival() {
        let q = Queue::new();
        q.add(1, 0.0, duel("a"));
        q.add(2, 1.0, duel("b"));
        q.add(3, 2.0, duel("a"));
        q.add(4, 3.0, duel("a"));
        assert_eq!(q.form(4.0), [[1, 3]]);
        assert!(q.form(5.0).is_empty());
        q.add(5, 6.0, duel("a"));
        assert_eq!(q.form(7.0), [[4, 5]]);
    }

    #[test]
    fn waits_for_a_full_match_but_not_for_ever() {
        let q = Queue::new();
        let wanted = json!({ "min_players": 2, "max_players": 4, "patience_seconds": 10 });
        for n in 1..=3 {
            q.add(n, 0.0, wanted.clone());
        }
        assert!(q.form(9.0).is_empty());
        assert_eq!(q.form(10.0), [[1, 2, 3]]);
        for n in 4..=8 {
            q.add(n, 11.0, wanted.clone());
        }
        assert_eq!(q.form(11.0), [[4, 5, 6, 7]]);
        assert!(q.form(30.0).is_empty(), "one is not enough");
    }

    #[test]
    fn skill_ranges_widen_with_the_wait() {
        let q = Queue::new();
        let rated = |value: u32| {
            json!({ "min_players": 2, "max_players": 2,
                    "near": { "skill": { "value": value, "within": 50, "widen_per_second": 10 } } })
        };
        q.add(1, 0.0, rated(1000));
        q.add(2, 0.0, rated(1200));
        q.add(3, 0.0, rated(1230));
        assert_eq!(q.form(1.0), [[2, 3]]);
        q.add(4, 1.0, rated(1100));
        assert!(q.form(5.0).is_empty());
        assert_eq!(q.form(6.0), [[1, 4]]);
    }

    #[test]
    fn those_who_leave_or_ask_again_are_not_matched_twice() {
        let q = Queue::new();
        q.add(1, 0.0, duel("a"));
        q.add(1, 1.0, duel("a"));
        assert!(q.form(2.0).is_empty());
        assert!(q.m.watch(&q.project, Uuid::from_u128(9), Uuid::now_v7(), q.at(2.0)).is_err());
        q.add(2, 45.0, duel("a"));
        assert!(q.form(45.0).is_empty(), "the first one is gone");
        q.add(3, 46.0, duel("a"));
        q.m.cancel(&q.project, Uuid::from_u128(2));
        assert!(q.form(47.0).is_empty());
        let other = ProjectId::generate();
        let wanted = serde_json::from_value(duel("a")).unwrap();
        q.m.add(&other, Uuid::from_u128(4), 4, wanted, Pings::new(), q.at(47.0)).unwrap();
        assert!(q.form(48.0).is_empty(), "projects never mix");
    }

    #[test]
    fn a_failed_room_puts_players_back() {
        let q = Queue::new();
        let (a, b) = (q.add(1, 0.0, duel("a")), q.add(2, 0.0, duel("a")));
        assert_eq!(q.form(1.0).len(), 1);
        assert!(q.form(1.0).is_empty());
        q.m.release(&[a, b]);
        assert_eq!(q.form(2.0), [[1, 2]]);
        q.m.finish(a, Ok(json!("room")));
        let w = q.m.watch(&q.project, Uuid::from_u128(1), a, q.at(3.0)).unwrap();
        assert_eq!(*w.borrow(), Some(Ok(json!("room"))));
    }
}
