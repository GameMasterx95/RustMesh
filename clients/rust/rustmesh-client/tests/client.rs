//! Against a real server. Start compose.test.yml first, or use scripts/test.sh.
use rustmesh_client::*;
use rustmesh_core::{methods, projects};
use rustmesh_server::{AppState, api, config::Config, google::CERTS_URL};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use std::net::SocketAddr;

const PG: &str = "postgres://postgres:test@127.0.0.1:55432";
const PASS: &str = "a-good-password";

/// Returns the server's address and a project with guests allowed.
async fn server() -> (String, String, AppState) {
    let name = format!("c{}", uuid::Uuid::now_v7().simple());
    let mut pg = PgConnection::connect(PG).await.expect("start compose.test.yml first");
    let create = format!("CREATE DATABASE {name}");
    sqlx::query(sqlx::AssertSqlSafe(create)).execute(&mut pg).await.unwrap();
    let state = AppState::start(&Config {
        database_url: format!("{PG}/{name}"),
        valkey_url: "redis://127.0.0.1:56379/2".into(),
        api_addr: "127.0.0.1:0".parse().unwrap(),
        console_addr: "127.0.0.1:0".parse().unwrap(),
        cluster_addr: "127.0.0.1:0".parse().unwrap(),
        replica_addr: "127.0.0.1:0".parse().unwrap(),
        replica_host: "127.0.0.1".into(),
        data_dir: std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(&name),
        public_url: None,
        admin_user: None,
        admin_password: None,
        google_certs_url: CERTS_URL.into(),
        trust_proxy: false,
    })
    .await
    .unwrap();
    let (project, _) = projects::create(&state.db, "Game").await.unwrap();
    let id = rustmesh_core::ProjectId::parse(&project.id).unwrap();
    methods::set(&state.db, &id, methods::GUEST, true, &[]).await.unwrap();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let app = api::router(state.clone()).into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (url, project.id, state)
}

#[tokio::test]
async fn accounts_and_data() {
    let (url, project, _) = server().await;
    let client = || RustMesh::new(&url, &project).unwrap();
    let phone = client();
    assert!(matches!(phone.me().await, Err(Error::NotSignedIn)));
    let ana = phone.register("ana@example.com", PASS, Some("ana")).await.unwrap();
    assert!(ana.created);
    let version = phone.set("progress", "slot1", &json!({"level": 7})).await.unwrap();

    let laptop = client();
    laptop.login("ana", PASS).await.unwrap();
    let slot = laptop.get::<Value>("progress", "slot1").await.unwrap().unwrap();
    assert_eq!((slot.version, &slot.value["level"]), (version, &json!(7)));
    phone.set("progress", "slot1", &json!({"level": 8})).await.unwrap();
    let stale = SetOptions { if_version: Some(version), ..Default::default() };
    let e = laptop.set_with("progress", "slot1", &1, stale).await.unwrap_err();
    assert_eq!(e.code(), Some("version_conflict"));

    // A guest sees only what is public.
    let device = new_device_id();
    let guest = client();
    let g = guest.login_guest(&device).await.unwrap();
    assert!(guest.get_from::<Value>(ana.player.id, "progress", "slot1").await.unwrap().is_none());
    let public = SetOptions { read: Some(Read::Public), ..Default::default() };
    phone.set_with("maps", "a", &json!({"stars": 3}), public).await.unwrap();
    let everyone =
        List { owner: Owner::Everyone, contains: Some(json!({"stars": 3})), ..Default::default() };
    assert_eq!(guest.list::<Value>(everyone).await.unwrap().objects[0].key, "a");
    let named = Profile { display_name: Some("Leo".into()), ..Default::default() };
    guest.update_profile(&named).await.unwrap();
    let seen = phone.other_player(g.player.id).await.unwrap();
    assert_eq!(seen.display_name.as_deref(), Some("Leo"));
    guest.link_email("leo@example.com", PASS).await.unwrap();
    assert_eq!(guest.unlink("guest").await.unwrap().methods.len(), 1);

    let set = |key: &str| Operation::Set {
        collection: "c".into(),
        key: key.into(),
        value: json!(1),
        read: None,
        if_version: None,
    };
    assert_eq!(guest.batch(&[set("a"), set("b")]).await.unwrap().len(), 2);
    guest.delete("c", "a").await.unwrap();
    assert!(guest.get::<i32>("c", "a").await.unwrap().is_none());
    assert!(guest.data::<Value>("shop", "sword").await.unwrap().is_none());
    assert_eq!(guest.get::<Value>("..", "me").await.unwrap_err().code(), Some("invalid_name"));
}

#[tokio::test]
async fn sessions_are_restored_and_renewed_once() {
    let (url, project, _) = server().await;
    let first = RustMesh::new(&url, &project).unwrap();
    let me = first.login_guest(&new_device_id()).await.unwrap().player.id;
    // Saved to disk and expired meanwhile.
    let mut saved = serde_json::to_value(first.session().await.unwrap()).unwrap();
    saved["expires"] = serde_json::to_value(std::time::SystemTime::UNIX_EPOCH).unwrap();
    let again = RustMesh::new(&url, &project).unwrap();
    again.restore(serde_json::from_value(saved.clone()).unwrap()).await;
    let calls: Vec<_> = (0..10)
        .map(|_| {
            let mesh = again.clone();
            tokio::spawn(async move { mesh.me().await.unwrap().id })
        })
        .collect();
    for c in calls {
        assert_eq!(c.await.unwrap(), me);
    }
    // Using the old copy again looks like theft, which ends the session for everyone.
    first.restore(serde_json::from_value(saved).unwrap()).await;
    assert_eq!(first.me().await.unwrap_err().code(), Some("token_reused"));
    assert!(first.session().await.is_none());
    assert!(again.me().await.is_err());
    again.logout(false).await.unwrap();
}

/// A line to the server that can be cut.
async fn tunnel(url: &str) -> (String, tokio::sync::watch::Sender<u32>) {
    let target = url.trim_start_matches("http://").to_owned();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", l.local_addr().unwrap());
    let (cut, cuts) = tokio::sync::watch::channel(0);
    tokio::spawn(async move {
        while let Ok((mut from, _)) = l.accept().await {
            let (mut cuts, target) = (cuts.clone(), target.clone());
            cuts.mark_unchanged();
            tokio::spawn(async move {
                let mut to = tokio::net::TcpStream::connect(target).await.unwrap();
                tokio::select! {
                    _ = tokio::io::copy_bidirectional(&mut from, &mut to) => {}
                    _ = cuts.changed() => {}
                }
            });
        }
    });
    (address, cut)
}

async fn until(room: &mut Room, wanted: impl Fn(&Event) -> bool) -> Event {
    let wait = async {
        loop {
            let e = room.next().await.expect("room still open");
            if wanted(&e) {
                return e;
            }
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), wait).await.expect("event within 5 s")
}

#[tokio::test]
async fn rooms_talk_and_reconnect() {
    let (url, project, _) = server().await;
    let (line, cut) = tunnel(&url).await;
    let ana = RustMesh::new(&url, &project).unwrap();
    let leo = RustMesh::new(&line, &project).unwrap();
    ana.login_guest(&new_device_id()).await.unwrap();
    leo.login_guest(&new_device_id()).await.unwrap();

    let metadata = json!({"map": "ice"});
    let new = NewRoom {
        name: Some("Duel".into()),
        max_players: 2,
        metadata: metadata.clone(),
        ..Default::default()
    };
    let mut a = ana.create_room(&new).await.unwrap();
    assert!(a.is_host());
    let found = leo.list_rooms(Some(&metadata)).await.unwrap();
    assert_eq!((found.len(), found[0].id), (1, a.info().id));
    let mut l = leo.join_room_by_code(&a.info().code, None).await.unwrap();
    until(&mut a, |e| matches!(e, Event::Joined(_))).await;
    assert_eq!((a.players().len(), l.players().len()), (2, 2));

    l.send(7, Target::Others, b"hi");
    let e = until(&mut a, |e| matches!(e, Event::Message { .. })).await;
    assert!(
        matches!(e, Event::Message { from, op: 7, data } if from == l.slot() && &data[..] == b"hi")
    );
    l.set_state(json!({"x": 1}));
    let e = until(&mut l, |e| matches!(e, Event::Refused { .. })).await;
    assert!(matches!(e, Event::Refused { code, .. } if code == "not_host"));

    cut.send(1).unwrap();
    until(&mut a, |e| matches!(e, Event::PlayerChanged(p) if !p.connected)).await;
    a.set_state(json!({"round": 2}));
    until(&mut l, |e| matches!(e, Event::Reconnected)).await;
    until(&mut a, |e| matches!(e, Event::PlayerChanged(p) if p.connected)).await;
    a.send(1, Target::One(l.slot()), []);
    until(&mut l, |e| matches!(e, Event::Message { op: 1, .. })).await;
    assert_eq!(l.state()["round"], 2);

    // Dropping the room means leaving it.
    drop(a);
    until(&mut l, |e| matches!(e, Event::HostChanged(_))).await;
    assert!(l.is_host());
    leo.logout(false).await.unwrap();
    let e = until(&mut l, |e| matches!(e, Event::Closed(_))).await;
    assert!(matches!(e, Event::Closed(why) if why == "signed_out"));
    assert!(l.next().await.is_none());
}

#[tokio::test]
async fn scripts_answer_and_run_rooms() {
    let (url, project, state) = server().await;
    let id = rustmesh_core::ProjectId::parse(&project).unwrap();
    let path = "../../../tests/script/target/wasm32-wasip2/release/test_script.wasm";
    let wasm = std::fs::read(path).expect("build tests/script first");
    state.scripts.deploy(&state.db, &id, wasm, None, "test").await.unwrap();
    let mesh = RustMesh::new(&url, &project).unwrap();
    mesh.register("ana@example.com", PASS, Some("ana")).await.unwrap();
    assert_eq!(mesh.rpc::<u32>("buy", &json!({"price": 30})).await.unwrap(), 70);
    let e = mesh.rpc::<u32>("buy", &json!({"price": 500})).await.unwrap_err();
    assert_eq!(e.code(), Some("not_enough_coins"));

    let new =
        NewRoom { kind: Some("arena".into()), params: json!({"level": 2}), ..Default::default() };
    let mut room = mesh.create_room(&new).await.unwrap();
    assert_eq!((room.info().kind.as_deref(), room.is_host()), (Some("arena"), false));
    let e = until(&mut room, |e| matches!(e, Event::Message { .. })).await;
    assert!(matches!(e, Event::Message { from: 0, op: 1, .. }));
}

#[tokio::test]
async fn finds_matches_and_the_server_in_charge() {
    let (url, project, _) = server().await;
    let urls = ["http://127.0.0.1:9", &url];
    let players: Vec<_> =
        (0..2).map(|_| RustMesh::with_standby(&urls, &project).unwrap()).collect();
    for p in &players {
        // Reading finds the right server by itself; the first write would only point to it.
        assert!(p.login_methods().await.unwrap().registration_open);
        p.login_guest(&new_device_id()).await.unwrap();
    }
    let wanted = MatchRequest { same: json!({"mode": "duel"}), ..MatchRequest::new(2, 2) };
    let (a, b) = tokio::join!(players[0].find_match(&wanted), players[1].find_match(&wanted));
    assert_eq!(a.unwrap().info().id, b.unwrap().info().id);
}
