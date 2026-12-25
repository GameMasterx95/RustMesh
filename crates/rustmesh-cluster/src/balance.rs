//! Chooses the server for a room: near for everyone in it, and not busy.
use std::collections::HashMap;
use uuid::Uuid;

/// Milliseconds from one player to each server they measured.
pub type Pings = HashMap<Uuid, u32>;

/// Pings from here on are equally bad.
const WORST: f64 = 250.0;
/// Assumed when a player did not measure a server.
const UNKNOWN: u32 = 150;

#[derive(Debug, Clone, Copy)]
pub struct Candidate {
    pub id: Uuid,
    /// Players it may hold, and those it has or expects.
    pub capacity: u32,
    pub players: u32,
    /// The busier of processor and memory, 0 to 1.
    pub load: f64,
}

/// `ping_weight` goes from 0, only load matters, to 1, only distance does.
pub fn choose(
    servers: &[Candidate],
    pings: &[Pings],
    seats: u32,
    ping_weight: f64,
) -> Option<Uuid> {
    let score = |s: &Candidate| {
        // The whole room waits for its slowest player, so the average would mislead.
        let worst = pings.iter().map(|p| *p.get(&s.id).unwrap_or(&UNKNOWN)).max();
        let distance = (f64::from(worst.unwrap_or(UNKNOWN)) / WORST).min(1.0);
        let full = f64::from(s.players + seats) / f64::from(s.capacity.max(1));
        ping_weight * distance + (1.0 - ping_weight) * s.load.max(full).clamp(0.0, 1.0)
    };
    servers
        .iter()
        .filter(|s| s.players + seats <= s.capacity)
        .min_by(|a, b| score(a).total_cmp(&score(b)).then(a.players.cmp(&b.players)))
        .map(|s| s.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::slice::from_ref;

    fn server(n: u128, players: u32, load: f64) -> Candidate {
        Candidate { id: Uuid::from_u128(n), capacity: 100, players, load }
    }
    fn pings(list: &[(u128, u32)]) -> Pings {
        list.iter().map(|(n, ms)| (Uuid::from_u128(*n), *ms)).collect()
    }
    fn pick(servers: &[Candidate], p: &[Pings], seats: u32) -> Option<u128> {
        choose(servers, p, seats, 0.6).map(|id| id.as_u128())
    }

    #[test]
    fn near_wins_unless_it_is_too_busy_or_full() {
        let near = pings(&[(1, 20), (2, 90)]);
        assert_eq!(pick(&[server(1, 10, 0.2), server(2, 10, 0.2)], from_ref(&near), 4), Some(1));
        assert_eq!(pick(&[server(1, 10, 0.95), server(2, 10, 0.1)], from_ref(&near), 4), Some(2));
        assert_eq!(pick(&[server(1, 97, 0.0), server(2, 10, 0.9)], from_ref(&near), 4), Some(2));
        assert_eq!(pick(&[server(1, 97, 0.0)], from_ref(&near), 4), None);
    }

    #[test]
    fn a_room_goes_where_its_farthest_player_is_best() {
        // Server 1 is perfect for one and awful for the other; 2 is fair for both.
        let group = [pings(&[(1, 10), (2, 80)]), pings(&[(1, 240), (2, 90)])];
        assert_eq!(pick(&[server(1, 0, 0.0), server(2, 0, 0.0)], &group, 2), Some(2));
    }

    #[test]
    fn without_pings_the_load_decides() {
        assert_eq!(pick(&[server(1, 50, 0.5), server(2, 10, 0.1)], &[], 1), Some(2));
        assert_eq!(pick(&[server(1, 9, 0.0), server(2, 3, 0.0)], &[Pings::new()], 1), Some(2));
    }
}
