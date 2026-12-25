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
