//! How busy the machine and the game are, sampled in the background and kept in memory so
//! the dashboard opens with its charts already drawn. Linux only: it reads `/proc`.
use rustmesh_realtime::Rooms;
use serde::Serialize;
use std::{
    collections::VecDeque,
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

const EVERY: Duration = Duration::from_secs(2);
/// Five minutes.
const KEEP: usize = 150;

#[derive(Debug, Clone, Serialize)]
pub struct Sample {
    /// Unix time in milliseconds.
    pub t: i64,
    /// Percent of the whole machine, and the part used by this process.
    pub cpu: f64,
    pub cpu_self: f64,
    pub memory: u64,
    pub memory_self: u64,
    /// Bytes per second through the network interface that leads outside.
    pub received: f64,
    pub sent: f64,
    pub online: usize,
    pub rooms: usize,
    /// Messages per second that players sent in rooms.
    pub messages: f64,
}

#[derive(Debug, Serialize)]
pub struct Machine {
    pub cores: usize,
    pub memory_total: u64,
    pub disk_total: u64,
    pub disk_used: u64,
    pub uptime_seconds: u64,
    /// How TCP paces what it sends: `cubic`, `bbr`…
    pub congestion_control: String,
}

pub struct Metrics {
    /// Counted by the room sockets.
    pub messages: AtomicU64,
    samples: Mutex<VecDeque<Sample>>,
    started: Instant,
    data_dir: PathBuf,
}

/// Counters that only grow; the difference between two readings gives a rate.
#[derive(Default, Clone, Copy)]
struct Counters {
    cpu_total: u64,
    cpu_idle: u64,
    cpu_self: u64,
    received: u64,
    sent: u64,
    messages: u64,
}

/// `cpu  user nice system idle iowait irq softirq steal …`. Guest time is already in user.
fn parse_cpu(stat: &str) -> Option<(u64, u64)> {
    let n: Vec<u64> =
        stat.lines().next()?.split_whitespace().skip(1).filter_map(|v| v.parse().ok()).collect();
    Some((n.iter().take(8).sum(), n.get(3)? + n.get(4)?))
}

/// User and system time of a process. Its name may contain spaces and parentheses.
fn parse_self(stat: &str) -> Option<u64> {
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace().skip(11);
    Some(fields.next()?.parse::<u64>().ok()? + fields.next()?.parse::<u64>().ok()?)
}

/// A `Name:   123 kB` line, in bytes.
fn parse_kb(text: &str, name: &str) -> Option<u64> {
    let line = text.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))?;
    Some(line.split_whitespace().next()?.parse::<u64>().ok()? * 1024)
}

/// Bytes received and sent by the interface with the default route. Inside Docker that
/// leaves out the private network to the databases.
fn parse_network(route: &str, dev: &str) -> Option<(u64, u64)> {
    let name = route.lines().skip(1).find_map(|l| {
        let mut f = l.split_whitespace();
        let name = f.next()?;
        (f.next()? == "00000000").then_some(name)
    })?;
    let line = dev.lines().find_map(|l| l.trim().strip_prefix(name)?.strip_prefix(':'))?;
    let n: Vec<u64> = line.split_whitespace().filter_map(|v| v.parse().ok()).collect();
    Some((*n.first()?, *n.get(8)?))
}

fn read(path: &str) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

impl Metrics {
    pub fn start(data_dir: PathBuf, rooms: &Arc<Rooms>) -> Arc<Self> {
        let metrics = Arc::new(Self {
            messages: AtomicU64::new(0),
            samples: Mutex::default(),
            started: Instant::now(),
            data_dir,
        });
        let (weak, rooms) = (Arc::downgrade(&metrics), Arc::downgrade(rooms));
        tokio::spawn(async move {
            let mut timer = tokio::time::interval(EVERY);
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut last: Option<(Instant, Counters)> = None;
            loop {
                timer.tick().await;
                // Ends together with the server's state.
                let (Some(m), Some(rooms)) = (weak.upgrade(), rooms.upgrade()) else { return };
                let now = m.counters();
                if let Some((at, before)) = last {
                    m.push(before, now, at.elapsed().as_secs_f64(), &rooms);
                }
                last = Some((Instant::now(), now));
            }
        });
        metrics
    }

    fn counters(&self) -> Counters {
        let (cpu_total, cpu_idle) = parse_cpu(&read("/proc/stat")).unwrap_or_default();
        let (received, sent) =
            parse_network(&read("/proc/net/route"), &read("/proc/net/dev")).unwrap_or_default();
        Counters {
            cpu_total,
            cpu_idle,
            cpu_self: parse_self(&read("/proc/self/stat")).unwrap_or_default(),
            received,
            sent,
            messages: self.messages.load(Ordering::Relaxed),
        }
    }

    fn push(&self, a: Counters, b: Counters, seconds: f64, rooms: &Rooms) {
        let delta = |a: u64, b: u64| b.saturating_sub(a) as f64;
        let rate = |a, b| delta(a, b) / seconds.max(0.001);
        let ticks = delta(a.cpu_total, b.cpu_total).max(1.0);
        let percent = |v: f64| (v / ticks * 100.0).clamp(0.0, 100.0);
        let info = read("/proc/meminfo");
        let total = parse_kb(&info, "MemTotal").unwrap_or_default();
        let online = rooms.online();
        let sample = Sample {
            t: chrono::Utc::now().timestamp_millis(),
            cpu: percent(ticks - delta(a.cpu_idle, b.cpu_idle)),
            cpu_self: percent(delta(a.cpu_self, b.cpu_self)),
            memory: total.saturating_sub(parse_kb(&info, "MemAvailable").unwrap_or_default()),
            memory_self: parse_kb(&read("/proc/self/status"), "VmRSS").unwrap_or_default(),
            received: rate(a.received, b.received),
            sent: rate(a.sent, b.sent),
            online: online.values().map(|o| o.players).sum(),
            rooms: online.values().map(|o| o.rooms).sum(),
            messages: rate(a.messages, b.messages),
        };
        let mut samples = self.samples.lock().expect("no panics while locked");
        if samples.len() == KEEP {
            samples.pop_front();
        }
        samples.push_back(sample);
    }

    pub fn samples(&self) -> Vec<Sample> {
        self.samples.lock().expect("no panics while locked").iter().cloned().collect()
    }

    /// The busier of processor and memory now, 0 to 1.
    pub fn load(&self) -> f64 {
        let samples = self.samples.lock().expect("no panics while locked");
        let Some(s) = samples.back() else { return 0.0 };
        let total = parse_kb(&read("/proc/meminfo"), "MemTotal").unwrap_or(1).max(1);
        (s.cpu / 100.0).max(s.memory as f64 / total as f64)
    }

    pub fn machine(&self) -> Machine {
        let (disk_total, disk_used) = rustix::fs::statvfs(&self.data_dir)
            .map(|v| (v.f_blocks * v.f_frsize, (v.f_blocks - v.f_bfree) * v.f_frsize))
            .unwrap_or_default();
        Machine {
            cores: std::thread::available_parallelism().map_or(1, |n| n.get()),
            memory_total: parse_kb(&read("/proc/meminfo"), "MemTotal").unwrap_or_default(),
            disk_total,
            disk_used,
            uptime_seconds: self.started.elapsed().as_secs(),
            congestion_control: read("/proc/sys/net/ipv4/tcp_congestion_control").trim().into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_formats_of_proc() {
        assert_eq!(parse_cpu("cpu  10 0 5 80 5 0 0 0 7 0\ncpu0 1"), Some((100, 85)));
        assert_eq!(parse_self("42 (a) b) S 1 2 3 4 5 6 7 8 9 10 30 12 0"), Some(42));
        assert_eq!(parse_kb("MemTotal:  2 kB\nMemFree: 1 kB", "MemFree"), Some(1024));
        let route = "Iface Destination Gateway\neth1 000013AC 0\neth0 00000000 010014AC\n";
        let dev = "x\n eth1: 1 0 0 0 0 0 0 0 2 0\n  eth0:500 0 0 0 0 0 0 0 900 0\n";
        assert_eq!(parse_network(route, dev), Some((500, 900)));
        assert!(parse_cpu(&read("/proc/stat")).is_some());
        assert!(parse_self(&read("/proc/self/stat")).is_some());
    }
}
