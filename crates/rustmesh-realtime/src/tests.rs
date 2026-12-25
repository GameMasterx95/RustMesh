use super::*;
use bytes::Bytes;
use serde_json::json;

fn visitor() -> Visitor {
    Visitor {
        player: Uuid::now_v7(),
        session: Uuid::now_v7(),
        name: None,
        username: None,
        avatar_url: None,
    }
}

struct World {
    rooms: Rooms,
    project: ProjectId,
}

impl World {
    fn new() -> Self {
        Self { rooms: Rooms::default(), project: ProjectId::generate() }
    }
    fn create(&self, new: NewRoom) -> (RoomInfo, Visitor, Connection) {
        let host = visitor();
        let room = self.rooms.create(&self.project, None, &host, new).unwrap();
        let c = self.rooms.enter(&self.project, room.id, host.player).unwrap();
        (room, host, c)
    }
    fn join(&self, room: Uuid) -> Result<(Visitor, Connection)> {
        let v = visitor();
        self.rooms.reserve(&self.project, Which::Id(room), &v, None)?;
        Ok((v.clone(), self.rooms.enter(&self.project, room, v.player)?))
    }
    fn later(&self, secs: u64) {
        self.rooms.sweep(Instant::now() + Duration::from_secs(secs));
    }
}

fn drain(c: &mut Connection) -> Vec<Out> {
    std::iter::from_fn(|| c.outgoing.try_recv().ok()).collect()
}
fn texts(c: &mut Connection) -> Vec<Value> {
    drain(c)
        .into_iter()
        .filter_map(|o| match o {
            Out::Text(t) => serde_json::from_slice(&t).ok(),
            _ => None,
        })
        .collect()
}
fn token(c: &mut Connection) -> String {
    texts(c)[0]["resume_token"].as_str().unwrap().to_owned()
}
fn code<T>(r: Result<T>) -> &'static str {
    match r.err().expect("should fail") {
        Error::Invalid { code, .. }
        | Error::Unauthorized { code, .. }
        | Error::Forbidden { code, .. }
        | Error::Conflict { code, .. } => code,
        Error::NotFound(_) => "not_found",
        e => panic!("{e}"),
    }
}

#[test]
fn messages_reach_their_target_with_the_real_sender() {
    let w = World::new();
    let (room, _, mut a) = w.create(NewRoom::default());
    let (_, mut b) = w.join(room.id).unwrap();
    let (_, mut c) = w.join(room.id).unwrap();
    for x in [&mut a, &mut b, &mut c] {
        drain(x);
    }
    let from_a = vec![Out::Binary(Bytes::from_static(&[7, 0, 1, 0, 9]))];
    a.relay(&[7, 0, 0, 0, 9]).unwrap();
    assert_eq!(
        (drain(&mut a), drain(&mut b), drain(&mut c)),
        (vec![], from_a.clone(), from_a.clone())
    );
    a.relay(&[7, 0, 255, 255, 9]).unwrap();
    assert_eq!((drain(&mut a), drain(&mut b)), (from_a.clone(), from_a.clone()));
    drain(&mut c);
    a.relay(&[7, 0, c.slot() as u8, 0, 9]).unwrap();
    assert_eq!((drain(&mut b), drain(&mut c)), (vec![], from_a));
    assert_eq!(code(a.relay(&[1, 2, 3])), "invalid_message");
}

#[test]
fn seats_are_counted_before_anyone_connects() {
    let w = World::new();
    let (room, _, _a) = w.create(NewRoom { max_players: 2, ..Default::default() });
    let (p, which) = (&w.project, || Which::Id(room.id));
    let (b, c) = (visitor(), visitor());
    w.rooms.reserve(p, which(), &b, None).unwrap();
    assert_eq!(code(w.rooms.reserve(p, which(), &c, None)), "room_full");
    assert!(w.rooms.list(p, None, false, 50).is_empty());
    assert_eq!(w.rooms.list(p, None, true, 50).len(), 1);
    // The one who never arrives does not keep the seat for ever.
    w.later(31);
    w.rooms.reserve(p, which(), &c, None).unwrap();
    assert_eq!(code(w.rooms.enter(p, room.id, b.player)), "invalid_ticket");
    let _c = w.rooms.enter(p, room.id, c.player).unwrap();
    assert_eq!(code(w.rooms.enter(p, room.id, c.player)), "invalid_ticket");
}

#[test]
fn a_lost_player_comes_back_to_the_same_place() {
    let w = World::new();
    let (room, _, mut a) = w.create(NewRoom::default());
    let (_, mut b) = w.join(room.id).unwrap();
    let (slot, first) = (b.slot(), token(&mut b));
    a.update(Update { state: json!({"round": 2}).as_object().cloned(), ..Default::default() })
        .unwrap();
    drain(&mut a);
    drop(b);
    assert_eq!(texts(&mut a)[0]["player"]["connected"], false);
    w.later(29);
    let mut b = w.rooms.resume(&w.project, room.id, &first).unwrap();
    let hello = texts(&mut b).remove(0);
    assert_eq!((hello["type"].as_str(), b.slot()), (Some("resumed"), slot));
    assert_eq!(hello["state"]["round"], 2);
    assert_eq!(texts(&mut a)[0]["player"]["connected"], true);
    // The same token works again, until the time is up.
    drop(b);
    w.later(31);
    assert_eq!(texts(&mut a)[1]["type"], "player_left");
    assert_eq!(code(w.rooms.resume(&w.project, room.id, &first)), "not_found");
}

#[test]
fn an_old_connection_cannot_act_or_disturb_the_new_one() {
    let w = World::new();
    let (room, _, mut a) = w.create(NewRoom::default());
    let (_, mut old) = w.join(room.id).unwrap();
    let token = token(&mut old);
    let new = w.rooms.resume(&w.project, room.id, &token).unwrap();
    assert_eq!(drain(&mut old), [Out::Close(Close::Replaced)]);
    drain(&mut a);
    old.relay(&[1, 0, 0, 0]).unwrap();
    old.leave();
    drop(old);
    assert!(drain(&mut a).is_empty());
    new.relay(&[1, 0, 0, 0]).unwrap();
    assert_eq!(drain(&mut a).len(), 1);
}

#[test]
fn the_host_passes_on_and_only_the_host_rules() {
    let w = World::new();
    let (room, host, a) = w.create(NewRoom::default());
    let (bv, mut b) = w.join(room.id).unwrap();
    let (cv, c) = w.join(room.id).unwrap();
    assert_eq!(code(b.update(Update { open: Some(false), ..Default::default() })), "not_host");
    assert_eq!(code(b.kick(a.slot())), "not_host");
    assert_eq!(code(a.kick(a.slot())), "invalid_request");
    a.kick(c.slot()).unwrap();
    assert_eq!(code(w.rooms.reserve(&w.project, Which::Id(room.id), &cv, None)), "kicked");
    a.update(Update { open: Some(false), ..Default::default() }).unwrap();
    assert_eq!(code(w.join(room.id)), "room_not_open");
    drain(&mut b);
    a.leave();
    let seen = texts(&mut b);
    assert_eq!(
        (&seen[0]["type"], &seen[1]),
        (&json!("player_left"), &json!({"type": "host", "slot": b.slot()}))
    );
    b.update(Update { open: Some(true), ..Default::default() }).unwrap();
    // Those who are inside can always get back in, and sign-out takes them out.
    w.rooms.reserve(&w.project, Which::Id(room.id), &host, None).unwrap();
    w.rooms.sign_out(&w.project, bv.player, |s| s == Uuid::nil());
    assert_eq!(w.rooms.online()[w.project.as_str()].players, 1);
    w.rooms.sign_out(&w.project, bv.player, |s| s == bv.session);
    assert!(matches!(drain(&mut b).last(), Some(Out::Close(Close::SignedOut))));
}

#[test]
fn a_slow_player_is_cut_off_without_hurting_the_rest() {
    let w = World::new();
    let (room, _, a) = w.create(NewRoom::default());
    let (_, mut slow) = w.join(room.id).unwrap();
    let (_, mut fast) = w.join(room.id).unwrap();
    let mut got = 0;
    for _ in 0..2000 {
        a.relay(&[1, 0, 0, 0]).unwrap();
        got += drain(&mut fast).iter().filter(|o| matches!(o, Out::Binary(_))).count();
    }
    assert_eq!(got, 2000);
    let slow_got = drain(&mut slow).len();
    assert!(slow_got <= 512);
    assert!(matches!(
        slow.outgoing.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
    ));
}

#[test]
fn rooms_are_found_by_code_password_and_content_in_their_project_only() {
    let w = World::new();
    let metadata =
        json!({"map": "ice", "modes": ["ctf", "duel"], "level": 3}).as_object().cloned().unwrap();
    let (room, _, _a) = w.create(NewRoom { metadata, ..Default::default() });
    let (secret, _, _b) =
        w.create(NewRoom { private: true, password: Some("hunter2".into()), ..Default::default() });
    let found = |v: Value| w.rooms.list(&w.project, Some(&v), false, 50).len();
    assert_eq!(found(json!({"map": "ice", "modes": ["duel"], "level": 3.0})), 1);
    assert_eq!(found(json!({"map": "lava"})), 0);
    assert_eq!(w.rooms.list(&w.project, None, true, 50).len(), 1);
    let v = visitor();
    let try_code = |code: &str, pass| w.rooms.reserve(&w.project, Which::Code(code), &v, pass);
    assert_eq!(code(try_code(&secret.code, None)), "wrong_room_password");
    assert_eq!(code(try_code(&secret.code, Some("no"))), "wrong_room_password");
    assert_eq!(
        try_code(&format!(" {} ", secret.code.to_lowercase()), Some("hunter2")).unwrap().id,
        secret.id
    );
    let other = ProjectId::generate();
    assert_eq!(code(w.rooms.reserve(&other, Which::Id(room.id), &v, None)), "not_found");
    assert_eq!(code(w.rooms.close(&other, room.id)), "not_found");
    assert!(w.rooms.details(&other).is_empty());
}

#[test]
fn empty_rooms_disappear() {
    let w = World::new();
    let abandoned = w.rooms.create(&w.project, None, &visitor(), NewRoom::default()).unwrap();
    let (room, _, a) = w.create(NewRoom::default());
    a.leave();
    assert_eq!(code(w.join(room.id)), "not_found");
    w.later(31);
    assert!(w.rooms.index().rooms.is_empty() && w.rooms.index().codes.is_empty());
    assert_eq!(code(w.join(abandoned.id)), "not_found");
}
