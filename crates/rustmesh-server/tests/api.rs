//! End-to-end tests over HTTP against real PostgreSQL and Valkey.
//! Start them with `docker compose -f compose.test.yml up -d --wait`.
use reqwest::{Client, Method, StatusCode, header};
use rustmesh_server::{AppState, api, config::Config, console};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use std::{
    net::SocketAddr,
    sync::atomic::{AtomicU32, Ordering},
};
use uuid::Uuid;

const PG: &str = "postgres://postgres:test@127.0.0.1:55432";
const PASS: &str = "a-good-password";

struct Server {
    state: AppState,
    api: String,
    console: String,
    http: Client,
    /// Each test pretends to be another client, so rate limits do not collide.
    ip: String,
    cookie: String,
}

async fn listen(app: axum::Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let app = app.into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{addr}")
}

impl Server {
    /// A server on its own empty database, with the default credentials.
    async fn fresh() -> Self {
        Self::with_google(rustmesh_server::google::CERTS_URL.into()).await
    }

    async fn with_google(google_certs_url: String) -> Self {
        static N: AtomicU32 = AtomicU32::new(1);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let name = format!("t{}", Uuid::now_v7().simple());
        let mut pg = PgConnection::connect(PG).await.expect("start compose.test.yml first");
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&mut pg)
            .await
            .unwrap();
        let config = Config {
            database_url: format!("{PG}/{name}"),
            valkey_url: "redis://127.0.0.1:56379".into(),
            api_addr: "127.0.0.1:0".parse().unwrap(),
            console_addr: "127.0.0.1:0".parse().unwrap(),
            cluster_addr: "127.0.0.1:0".parse().unwrap(),
            replica_addr: "127.0.0.1:0".parse().unwrap(),
            replica_host: "127.0.0.1".into(),
            data_dir: std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(&name),
            public_url: None,
            admin_user: None,
            admin_password: None,
            trust_proxy: true,
            google_certs_url,
        };
        let state = AppState::start(&config).await.unwrap();
        let p = std::process::id();
        Self {
            api: listen(api::router(state.clone())).await,
            console: listen(console::router(state.clone())).await,
            http: Client::new(),
            ip: format!("10.{}.{}.{n}", (p >> 8) & 255, p & 255),
            cookie: String::new(),
            state,
        }
    }

    /// Same, with the administrator past the forced password change.
    async fn ready() -> Self {
        Self::fresh().await.past_first_login().await
    }

    async fn past_first_login(mut self) -> Self {
        let s = &mut self;
        s.sign_in("admin", "rustmesh").await;
        let (st, _) = s
            .console(
                Method::PUT,
                "/account",
                json!({"current_password": "rustmesh", "username": "boss", "new_password": PASS}),
            )
            .await;
        assert_eq!(st, 200);
        self
    }

    async fn sign_in(&mut self, user: &str, pass: &str) -> Value {
        let r = self
            .http
            .post(format!("{}/api/login", self.console))
            .header("x-rustmesh-console", "1")
            .header("x-forwarded-for", &self.ip)
            .json(&json!({"username": user, "password": pass}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let set = r.headers()[header::SET_COOKIE].to_str().unwrap();
        assert!(set.contains("HttpOnly") && set.contains("SameSite=Strict"));
        self.cookie = set.split(';').next().unwrap().to_owned();
        r.json().await.unwrap()
    }

    async fn console(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let req = self
            .http
            .request(method, format!("{}/api{path}", self.console))
            .header("x-rustmesh-console", "1")
            .header("cookie", &self.cookie);
        self.send(req, body).await
    }

    async fn api(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Value,
    ) -> (StatusCode, Value) {
        let mut req = self.http.request(method, format!("{}/v1/{path}", self.api));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        self.send(req, body).await
    }

    async fn send(&self, req: reqwest::RequestBuilder, body: Value) -> (StatusCode, Value) {
        let req = req.header("x-forwarded-for", &self.ip);
        let req = if body.is_null() { req } else { req.json(&body) };
        let r = req.send().await.unwrap();
        let status = r.status();
        (status, serde_json::from_str(&r.text().await.unwrap()).unwrap_or(Value::Null))
    }

    /// Returns the project id and its private key.
    async fn project(&self, name: &str) -> (String, String) {
        let (st, v) = self.console(Method::POST, "/projects", json!({"name": name})).await;
        assert_eq!(st, 201, "{v}");
        (text(&v["project"]["id"]), text(&v["private_key"]))
    }

    async fn register(&self, project: &str, email: &str, username: Option<&str>) -> Value {
        let body = json!({"email": email, "password": PASS, "username": username});
        let (st, v) = self.api(Method::POST, &format!("{project}/auth/register"), None, body).await;
        assert_eq!(st, 201, "{v}");
        v
    }

    async fn login(&self, project: &str, login: &str, pass: &str) -> (StatusCode, Value) {
        let body = json!({"login": login, "password": pass});
        self.api(Method::POST, &format!("{project}/auth/login"), None, body).await
    }

    async fn me(&self, project: &str, session: &Value) -> StatusCode {
        let token = text(&session["access_token"]);
        self.api(Method::GET, &format!("{project}/me"), Some(&token), Value::Null).await.0
    }
}

impl Server {
    async fn method(&self, project: &str, method: &str, body: Value) -> (StatusCode, Value) {
        self.console(Method::PUT, &format!("/projects/{project}/login/{method}"), body).await
    }

    /// Call as a player and return the status and the error code or the body.
    async fn play(
        &self,
        method: Method,
        project: &str,
        path: &str,
        who: &Value,
        body: Value,
    ) -> (u16, Value) {
        let token = text(&who["access_token"]);
        let (st, v) = self.api(method, &format!("{project}{path}"), Some(&token), body).await;
        (st.as_u16(), v)
    }
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_else(|| panic!("expected a string, got {v}")).to_owned()
}

fn code(v: &Value) -> &str {
    v["error"]["code"].as_str().unwrap_or("")
}

#[tokio::test]
async fn default_password_must_be_replaced_first() {
    let mut s = Server::fresh().await;
    let v = s.sign_in("admin", "rustmesh").await;
    assert_eq!(v["admin"]["must_change_password"], true);
    let intruder = s.cookie.clone();
    s.sign_in("admin", "rustmesh").await;

    let (st, v) = s.console(Method::GET, "/projects", Value::Null).await;
    assert_eq!((st.as_u16(), code(&v)), (403, "password_change_required"));

    let change = |new: Value| json!({"current_password": "rustmesh", "username": "boss", "new_password": new});
    for bad in [json!(null), json!("rustmesh"), json!("short")] {
        let (st, _) = s.console(Method::PUT, "/account", change(bad)).await;
        assert_eq!(st, 400);
    }
    let (st, _) = s.console(Method::PUT, "/account", change(json!(PASS))).await;
    assert_eq!(st, 200);
    let (st, _) = s.console(Method::GET, "/projects", Value::Null).await;
    assert_eq!(st, 200);

    // Anyone else who had signed in with the default password is out.
    s.cookie = intruder;
    let (st, _) = s.console(Method::GET, "/me", Value::Null).await;
    assert_eq!(st, 401);
    s.sign_in("BOSS", PASS).await;
}

#[tokio::test]
async fn console_refuses_forged_and_repeated_requests() {
    let s = Server::ready().await;
    let r = s
        .http
        .post(format!("{}/api/projects", s.console))
        .header("cookie", &s.cookie)
        .json(&json!({"name": "forged"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);

    let body = json!({"username": "boss", "password": "nope-nope"});
    for _ in 0..10 {
        assert_eq!(s.console(Method::POST, "/login", body.clone()).await.0, 401);
    }
    assert_eq!(s.console(Method::POST, "/login", body).await.0, 429);
}

#[tokio::test]
async fn player_account_lifecycle() {
    let s = Server::ready().await;
    let (p, _) = s.project("Game").await;
    let first = s.register(&p, "Ana@Example.com", Some("Ana")).await;
    assert_eq!(first["player"]["email"], "ana@example.com");
    assert!(!first.to_string().contains("argon2"));
    assert_eq!(s.me(&p, &first).await, 200);

    // Both identifiers work, in any case.
    for login in ["ana@example.com", "ANA@example.com", "ana", "ANA"] {
        assert_eq!(s.login(&p, login, PASS).await.0, 200, "{login}");
    }
    // A wrong password and an unknown account look the same.
    let wrong = s.login(&p, "ana", "wrong-password").await;
    let unknown = s.login(&p, "nobody", "wrong-password").await;
    assert_eq!(wrong, unknown);
    assert_eq!(wrong.0, 401);

    let dup = |email: &str, user: &str| json!({"email": email, "password": PASS, "username": user});
    let path = format!("{p}/auth/register");
    let (st, v) = s.api(Method::POST, &path, None, dup("ANA@example.com", "other")).await;
    assert_eq!((st.as_u16(), code(&v)), (409, "email_taken"));
    let (st, v) = s.api(Method::POST, &path, None, dup("b@example.com", "aNa")).await;
    assert_eq!((st.as_u16(), code(&v)), (409, "username_taken"));

    // Changing the password closes the other devices and keeps this one.
    let second = s.login(&p, "ana", PASS).await.1;
    let token = text(&second["access_token"]);
    let body = json!({"current_password": PASS, "new_password": "another-password"});
    let (st, _) = s.api(Method::POST, &format!("{p}/auth/password"), Some(&token), body).await;
    assert_eq!(st, 204);
    assert_eq!(s.me(&p, &first).await, 401);
    assert_eq!(s.me(&p, &second).await, 200);
    assert_eq!(s.login(&p, "ana", PASS).await.0, 401);

    // Signing out here, then everywhere.
    let third = s.login(&p, "ana", "another-password").await.1;
    let fourth = s.login(&p, "ana", "another-password").await.1;
    let path = format!("{p}/auth/logout");
    s.api(Method::POST, &path, Some(&text(&third["access_token"])), json!({})).await;
    assert_eq!(s.me(&p, &third).await, 401);
    assert_eq!(s.me(&p, &fourth).await, 200);
    let all = json!({"everywhere": true});
    s.api(Method::POST, &path, Some(&text(&fourth["access_token"])), all).await;
    assert_eq!(s.me(&p, &second).await, 401);
}

#[tokio::test]
async fn refresh_tokens_work_once_and_replay_closes_the_session() {
    let s = Server::ready().await;
    let (p, _) = s.project("Game").await;
    let first = s.register(&p, "a@example.com", None).await;
    let refresh = async |session: &Value| {
        let body = json!({"refresh_token": session["refresh_token"]});
        s.api(Method::POST, &format!("{p}/auth/refresh"), None, body).await
    };
    let (st, second) = refresh(&first).await;
    assert_eq!(st, 200);
    assert_eq!(s.me(&p, &second).await, 200);

    let (st, v) = refresh(&first).await;
    assert_eq!((st.as_u16(), code(&v)), (401, "token_reused"));
    assert_eq!(s.me(&p, &second).await, 401);
    assert_eq!(refresh(&second).await.0, 401);
}

#[tokio::test]
async fn projects_are_isolated() {
    let s = Server::ready().await;
    let (a, key_a) = s.project("A").await;
    let (b, key_b) = s.project("B").await;
    let in_a = s.register(&a, "same@example.com", Some("same")).await;
    assert_eq!(s.login(&b, "same", PASS).await.0, 401);
    let in_b = s.register(&b, "same@example.com", Some("same")).await;
    assert_ne!(in_a["player"]["id"], in_b["player"]["id"]);

    // Sessions, refresh tokens and private keys of A are useless in B.
    assert_eq!(s.me(&b, &in_a).await, 401);
    let body = json!({"refresh_token": in_a["refresh_token"]});
    assert_eq!(s.api(Method::POST, &format!("{b}/auth/refresh"), None, body).await.0, 401);
    let list = format!("{b}/server/players");
    assert_eq!(s.api(Method::GET, &list, Some(&key_a), Value::Null).await.0, 401);

    // B's own key cannot reach A's player, whatever the method.
    let player = format!("{b}/server/players/{}", text(&in_a["player"]["id"]));
    for (method, path, body) in [
        (Method::GET, player.clone(), Value::Null),
        (Method::PATCH, player.clone(), json!({"disabled": true})),
        (Method::PUT, format!("{player}/password"), json!({"password": "hijacked-pass"})),
        (Method::DELETE, player.clone(), Value::Null),
    ] {
        assert_eq!(s.api(method, &path, Some(&key_b), body).await.0, 404);
    }
    assert_eq!(s.me(&a, &in_a).await, 200);
    let (_, page) = s.api(Method::GET, &list, Some(&key_b), Value::Null).await;
    assert_eq!(page["players"].as_array().unwrap().len(), 1);

    // Deleting B leaves A alone.
    let (st, _) =
        s.console(Method::DELETE, &format!("/projects/{b}"), json!({"name": "wrong"})).await;
    assert_eq!(st, 400);
    let (st, _) = s.console(Method::DELETE, &format!("/projects/{b}"), json!({"name": "B"})).await;
    assert_eq!(st, 204);
    assert_eq!(s.me(&b, &in_b).await, 404);
    assert_eq!(s.me(&a, &in_a).await, 200);
}

#[tokio::test]
async fn private_keys_rotate_with_and_without_grace() {
    let s = Server::ready().await;
    let (p, first) = s.project("Game").await;
    let path = format!("{p}/server/players");
    let works = async |key: &str| s.api(Method::GET, &path, Some(key), Value::Null).await.0 == 200;
    let rotate = async |password: &str, keep_old: bool| {
        let body = json!({"password": password, "keep_old": keep_old});
        s.console(Method::POST, &format!("/projects/{p}/key"), body).await
    };
    assert!(works(&first).await);
    assert_eq!(rotate("wrong-password", false).await.0, 403);
    assert!(works(&first).await);

    let second = text(&rotate(PASS, true).await.1["private_key"]);
    assert!(works(&first).await && works(&second).await);
    let (_, v) = s.console(Method::GET, &format!("/projects/{p}"), Value::Null).await;
    assert!(v["old_key_expires_at"].is_string());
    // Once the 24 hours pass, the old key is refused.
    sqlx::query("UPDATE project_keys SET expires_at = now() WHERE expires_at IS NOT NULL")
        .execute(&s.state.db)
        .await
        .unwrap();
    assert!(!works(&first).await && works(&second).await);

    let third = text(&rotate(PASS, false).await.1["private_key"]);
    assert!(!works(&second).await && works(&third).await);

    // The key is never stored, only its digest.
    let stored: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM project_keys k WHERE k::text LIKE '%' || $1 || '%'",
    )
    .bind(&third)
    .fetch_one(&s.state.db)
    .await
    .unwrap();
    assert_eq!(stored, 0);
}

#[tokio::test]
async fn browsers_need_an_allowed_origin_and_never_the_private_key() {
    let s = Server::ready().await;
    let (p, key) = s.project("Game").await;
    let url = format!("{}/v1/{p}/auth/login", s.api);
    let preflight = async |origin: &str| {
        s.http
            .request(Method::OPTIONS, &url)
            .header("origin", origin)
            .header("access-control-request-method", "POST")
            .send()
            .await
            .unwrap()
    };
    let r = preflight("https://any.example").await;
    assert_eq!(r.headers()["access-control-allow-origin"], "https://any.example");

    let body = json!({"allowed_origins": ["https://Game.example/"]});
    assert_eq!(s.console(Method::PATCH, &format!("/projects/{p}"), body).await.0, 200);
    assert_eq!(preflight("https://game.example").await.status(), 204);
    let r = preflight("https://any.example").await;
    assert_eq!(r.status(), 403);
    assert!(!r.headers().contains_key("access-control-allow-origin"));

    let req = s
        .http
        .get(format!("{}/v1/{p}/server/players", s.api))
        .bearer_auth(&key)
        .header("origin", "https://game.example");
    let (st, v) = s.send(req, Value::Null).await;
    assert_eq!((st.as_u16(), code(&v)), (403, "private_key_in_browser"));
}

#[tokio::test]
async fn disabling_and_resetting_players_takes_effect_at_once() {
    let s = Server::ready().await;
    let (p, _) = s.project("Game").await;
    let session = s.register(&p, "a@example.com", None).await;
    let path = format!("/projects/{p}/players/{}", text(&session["player"]["id"]));

    assert_eq!(s.console(Method::PUT, &path, json!({"disabled": true})).await.0, 200);
    assert_eq!(s.me(&p, &session).await, 401);
    let (st, v) = s.login(&p, "a@example.com", PASS).await;
    assert_eq!((st.as_u16(), code(&v)), (403, "account_disabled"));
    assert_eq!(s.login(&p, "a@example.com", "wrong-password").await.0, 401);

    s.console(Method::PUT, &path, json!({"disabled": false})).await;
    let new = json!({"password": "reset-by-admin"});
    assert_eq!(s.console(Method::PUT, &format!("{path}/password"), new).await.0, 204);
    assert_eq!(s.login(&p, "a@example.com", PASS).await.0, 401);
    assert_eq!(s.login(&p, "a@example.com", "reset-by-admin").await.0, 200);

    assert_eq!(s.console(Method::DELETE, &path, Value::Null).await.0, 204);
    assert_eq!(s.login(&p, "a@example.com", "reset-by-admin").await.0, 401);

    let (_, log) = s.console(Method::GET, &format!("/audit?project={p}"), Value::Null).await;
    let actions: Vec<_> =
        log.as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap()).collect();
    assert_eq!(
        actions,
        ["player.delete", "player.password", "player.enable", "player.disable", "project.create"]
    );
}

#[tokio::test]
async fn registration_can_be_closed_and_login_attempts_are_limited() {
    let s = Server::ready().await;
    let (p, key) = s.project("Game").await;
    let body = json!({"registration_open": false});
    s.console(Method::PATCH, &format!("/projects/{p}"), body).await;
    let new = json!({"email": "a@example.com", "password": PASS});
    let (st, v) = s.api(Method::POST, &format!("{p}/auth/register"), None, new.clone()).await;
    assert_eq!((st.as_u16(), code(&v)), (403, "registration_closed"));
    // The game's own backend still can.
    let (st, _) = s.api(Method::POST, &format!("{p}/server/players"), Some(&key), new).await;
    assert_eq!(st, 201);

    for _ in 0..10 {
        assert_eq!(s.login(&p, "a@example.com", "wrong-password").await.0, 401);
    }
    let (st, v) = s.login(&p, "A@example.com", PASS).await;
    assert_eq!((st.as_u16(), code(&v)), (429, "rate_limited"));
}

#[tokio::test]
async fn player_list_searches_and_pages() {
    let s = Server::ready().await;
    let (p, key) = s.project("Game").await;
    for i in 0..5 {
        s.register(&p, &format!("user{i}@example.com"), Some(&format!("nick_{i}"))).await;
    }
    let list = async |query: &str| {
        s.api(Method::GET, &format!("{p}/server/players?{query}"), Some(&key), Value::Null).await.1
    };
    let one = list("limit=3").await;
    assert_eq!(one["players"].as_array().unwrap().len(), 3);
    assert_eq!(one["players"][0]["username"], "nick_4");
    let two = list(&format!("limit=3&before={}", text(&one["next"]))).await;
    assert_eq!(two["players"].as_array().unwrap().len(), 2);
    assert!(two["next"].is_null());
    assert_eq!(list("search=NICK_2").await["players"].as_array().unwrap().len(), 1);
    // Wildcards are plain text.
    assert_eq!(list("search=%25").await["players"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn project_images_are_validated() {
    let s = Server::ready().await;
    let (p, _) = s.project("Game").await;
    let url = format!("{}/api/projects/{p}/image", s.console);
    let put = async |bytes: Vec<u8>| {
        s.http
            .put(&url)
            .header("x-rustmesh-console", "1")
            .header("x-forwarded-for", &s.ip)
            .header("cookie", &s.cookie)
            .body(bytes)
            .send()
            .await
            .unwrap()
            .status()
    };
    let png = b"\x89PNG\r\n\x1a\nrest".to_vec();
    assert_eq!(put(png.clone()).await, 204);
    assert_eq!(put(b"<svg/>".to_vec()).await, 400);
    let mut big = png.clone();
    big.resize(2 * 1024 * 1024 + 1, 0);
    assert_eq!(put(big).await, 400);
    let r = s.http.get(&url).header("cookie", &s.cookie).send().await.unwrap();
    assert_eq!(r.headers()["content-type"], "image/png");
    assert_eq!(r.bytes().await.unwrap(), png);
}

#[tokio::test]
async fn health_and_unknown_routes() {
    let s = Server::fresh().await;
    let r = s.http.get(format!("{}/health", s.api)).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let (st, v) = s.api(Method::GET, "prj_nope/me", None, Value::Null).await;
    assert_eq!((st.as_u16(), code(&v)), (404, "not_found"));
    let (st, _) = s.console(Method::GET, "/me", Value::Null).await;
    assert_eq!(st, 401);
}

#[tokio::test]
async fn existing_accounts_survive_the_upgrade() {
    let name = format!("t{}", Uuid::now_v7().simple());
    let mut pg = PgConnection::connect(PG).await.unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut pg)
        .await
        .unwrap();
    let mut db = PgConnection::connect(&format!("{PG}/{name}")).await.unwrap();
    sqlx::raw_sql(include_str!("../../../migrations/0001_init.sql"))
        .execute(&mut db)
        .await
        .unwrap();
    sqlx::raw_sql(
        "INSERT INTO projects (id, name) VALUES ('p', 'Old');
         INSERT INTO players (project_id, id, email, password_hash)
         VALUES ('p', '019b5f0c-7d1e-7c53-a3f5-0f2f6c1f3a11', 'a@example.com', 'hash')",
    )
    .execute(&mut db)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!("../../../migrations/0002_login_methods_and_storage.sql"))
        .execute(&mut db)
        .await
        .unwrap();
    let (method, email): (String, String) = sqlx::query_as(
        "SELECT i.method, p.email FROM players p JOIN player_identities i ON i.player_id = p.id",
    )
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!((method.as_str(), email.as_str()), ("email", "a@example.com"));
}

const DEVICE: &str = "a-random-device-id-1";

#[tokio::test]
async fn login_methods_are_switched_per_project() {
    let s = Server::ready().await;
    let (a, _) = s.project("A").await;
    let (b, key_b) = s.project("B").await;
    let guest = async |p: &str| {
        let body = json!({"device_id": DEVICE});
        s.api(Method::POST, &format!("{p}/auth/guest"), None, body).await
    };
    let (st, v) = guest(&a).await;
    assert_eq!((st.as_u16(), code(&v)), (403, "method_disabled"));
    assert_eq!(s.method(&a, "guest", json!({"enabled": true})).await.0, 200);
    let (st, first) = guest(&a).await;
    assert_eq!((st.as_u16(), &first["created"]), (201, &json!(true)));
    let (st, again) = guest(&a).await;
    assert_eq!((st.as_u16(), &again["created"]), (200, &json!(false)));
    assert_eq!(first["player"]["id"], again["player"]["id"]);
    // Only where it was switched on, and the device means nothing to another project.
    assert_eq!(guest(&b).await.0, 403);
    s.method(&b, "guest", json!({"enabled": true})).await;
    assert_ne!(guest(&b).await.1["player"]["id"], first["player"]["id"]);

    // Turning email off stops both registering and signing in.
    s.register(&b, "a@example.com", None).await;
    s.method(&b, "email", json!({"enabled": false})).await;
    let (st, v) = s.login(&b, "a@example.com", PASS).await;
    assert_eq!((st.as_u16(), code(&v)), (403, "method_disabled"));
    let body = json!({"email": "b@example.com", "password": PASS});
    let (st, _) = s.api(Method::POST, &format!("{b}/auth/register"), None, body).await;
    assert_eq!(st, 403);
    let (_, v) = s.api(Method::GET, &format!("{b}/auth/methods"), None, Value::Null).await;
    assert_eq!(v["methods"], json!([{"method": "guest", "client_ids": []}]));

    // The list tells accounts apart and filters by method.
    let path = format!("{b}/server/players?method=guest");
    let (_, v) = s.api(Method::GET, &path, Some(&key_b), Value::Null).await;
    assert_eq!(v["players"].as_array().unwrap().len(), 1);
    assert_eq!(v["players"][0]["methods"][0]["method"], "guest");
    assert!(!v.to_string().contains(DEVICE));

    // Closed registration lets known guests in, but no new ones.
    let closed = json!({"registration_open": false});
    s.console(Method::PATCH, &format!("/projects/{a}"), closed).await;
    assert_eq!(guest(&a).await.0, 200);
    let body = json!({"device_id": "another-random-device"});
    let (st, v) = s.api(Method::POST, &format!("{a}/auth/guest"), None, body).await;
    assert_eq!((st.as_u16(), code(&v)), (403, "registration_closed"));

    for (method, body) in [
        ("google", json!({"enabled": true})),
        ("google", json!({"enabled": true, "client_ids": ["GOCSPX-a-secret"]})),
        ("guest", json!({"enabled": true, "client_ids": ["x"]})),
    ] {
        assert_eq!(s.method(&a, method, body).await.0, 400);
    }
    assert_eq!(s.method(&a, "myspace", json!({"enabled": true})).await.0, 404);
}

/// Plays Google's part: publishes a key and signs tokens with it.
struct FakeGoogle {
    url: String,
    key: jsonwebtoken::EncodingKey,
}

impl FakeGoogle {
    async fn start() -> Self {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
        use rsa::{pkcs1::EncodeRsaPrivateKey, traits::PublicKeyParts};
        let key = rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048).unwrap();
        let jwks = json!({"keys": [{"kty": "RSA", "alg": "RS256", "use": "sig", "kid": "k1",
            "n": B64.encode(key.n().to_bytes_be()), "e": B64.encode(key.e().to_bytes_be())}]});
        let app = axum::Router::new()
            .route("/certs", axum::routing::get(async move || axum::Json(jwks.clone())));
        let der = key.to_pkcs1_der().unwrap();
        let key = jsonwebtoken::EncodingKey::from_rsa_der(der.as_bytes());
        Self { url: format!("{}/certs", listen(app).await), key }
    }

    fn token(&self, change: impl FnOnce(&mut Value)) -> String {
        let mut claims = json!({"iss": "https://accounts.google.com", "aud": CLIENT, "sub": "g-1",
            "email": "ana@gmail.example", "exp": chrono::Utc::now().timestamp() + 600});
        change(&mut claims);
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        header.kid = Some("k1".into());
        jsonwebtoken::encode(&header, &claims, &self.key).unwrap()
    }
}

const CLIENT: &str = "123-abc.apps.googleusercontent.com";

#[tokio::test]
async fn google_tokens_must_be_genuine_and_for_this_game() {
    let google = FakeGoogle::start().await;
    let s = Server::with_google(google.url.clone()).await.past_first_login().await;
    let (p, key) = s.project("Game").await;
    s.method(&p, "google", json!({"enabled": true, "client_ids": [CLIENT]})).await;
    let enter = async |token: String| {
        let body = json!({"id_token": token});
        s.api(Method::POST, &format!("{p}/auth/google"), None, body).await
    };

    // An email account with the same address is a different player.
    let by_email = s.register(&p, "ana@gmail.example", None).await;
    let (st, v) = enter(google.token(|_| ())).await;
    assert_eq!(st, 201, "{v}");
    assert_ne!(v["player"]["id"], by_email["player"]["id"]);
    assert_eq!(v["player"]["methods"][0]["label"], "ana@gmail.example");
    assert!(v["player"]["email"].is_null());
    let (st, again) = enter(google.token(|_| ())).await;
    assert_eq!((st.as_u16(), &again["player"]["id"]), (200, &v["player"]["id"]));

    let other = FakeGoogle::start().await;
    let mut forged_header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256);
    forged_header.kid = Some("k1".into());
    let hs = jsonwebtoken::encode(
        &forged_header,
        &json!({"iss": "https://accounts.google.com", "aud": CLIENT, "sub": "g-1", "exp": 9999999999u64}),
        &jsonwebtoken::EncodingKey::from_secret(&[7; 64]).unwrap(),
    )
    .unwrap();
    for bad in [
        google.token(|c| c["aud"] = json!("another-game.apps.googleusercontent.com")),
        google.token(|c| c["iss"] = json!("https://evil.example")),
        google.token(|c| c["exp"] = json!(1_000_000_000)),
        google.token(|c| drop(c.as_object_mut().unwrap().remove("aud"))),
        other.token(|_| ()),
        hs,
        "garbage".into(),
    ] {
        let (st, v) = enter(bad).await;
        assert_eq!((st.as_u16(), code(&v)), (401, "invalid_google_token"));
    }

    // Blocking works for accounts without a password, which cannot be given one here.
    let path = format!("{p}/server/players/{}", text(&v["player"]["id"]));
    let (st, e) = s
        .api(Method::PUT, &format!("{path}/password"), Some(&key), json!({"password": PASS}))
        .await;
    assert_eq!((st.as_u16(), code(&e)), (409, "no_password"));
    s.api(Method::PATCH, &path, Some(&key), json!({"disabled": true})).await;
    let (st, e) = enter(google.token(|_| ())).await;
    assert_eq!((st.as_u16(), code(&e)), (403, "account_disabled"));
}

#[tokio::test]
async fn a_guest_can_add_an_email_and_drop_the_device() {
    let s = Server::ready().await;
    let (p, _) = s.project("Game").await;
    s.method(&p, "guest", json!({"enabled": true})).await;
    let enter = async |device: &str| {
        s.api(Method::POST, &format!("{p}/auth/guest"), None, json!({"device_id": device})).await.1
    };
    let me = enter(DEVICE).await;
    let id = &me["player"]["id"];
    let other = enter("the-device-of-another").await;
    s.register(&p, "taken@example.com", None).await;

    let (st, v) = s.play(Method::DELETE, &p, "/auth/methods/guest", &me, Value::Null).await;
    assert_eq!((st, code(&v)), (409, "last_method"));
    let link = async |who: &Value, email: &str| {
        let body = json!({"email": email, "password": PASS});
        s.play(Method::POST, &p, "/auth/link/email", who, body).await
    };
    let (st, v) = link(&me, "taken@example.com").await;
    assert_eq!((st, code(&v)), (409, "email_taken"));
    let (st, v) = link(&me, "ana@example.com").await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["methods"].as_array().unwrap().len(), 2);
    let (st, v) = link(&me, "second@example.com").await;
    assert_eq!((st, code(&v)), (409, "method_linked"));
    assert_eq!(&s.login(&p, "ana@example.com", PASS).await.1["player"]["id"], id);

    // Nobody can take over a device that is already someone's.
    let body = json!({"device_id": DEVICE});
    s.play(
        Method::POST,
        &p,
        "/auth/link/email",
        &other,
        json!({"email": "o@example.com", "password": PASS}),
    )
    .await;
    let third = s.register(&p, "third@example.com", None).await;
    let (st, v) = s.play(Method::POST, &p, "/auth/link/guest", &third, body).await;
    assert_eq!((st, code(&v)), (409, "identity_taken"));

    assert_eq!(s.play(Method::DELETE, &p, "/auth/methods/guest", &me, Value::Null).await.0, 200);
    assert_ne!(&enter(DEVICE).await["player"]["id"], id);
}

#[tokio::test]
async fn profiles_are_validated_and_show_little_to_others() {
    let s = Server::ready().await;
    let (p, _) = s.project("Game").await;
    let ana = s.register(&p, "ana@example.com", Some("ana")).await;
    let leo = s.register(&p, "leo@example.com", None).await;
    let patch = async |who: &Value, body: Value| s.play(Method::PATCH, &p, "/me", who, body).await;
    let body = json!({"display_name": " Ana ✨ ", "language": "es", "avatar_url": "https://a.example/x.png"});
    let (st, v) = patch(&ana, body).await;
    assert_eq!((st, &v["display_name"], &v["username"]), (200, &json!("Ana ✨"), &json!("ana")));
    let (_, v) = patch(&ana, json!({"avatar_url": ""})).await;
    assert_eq!((&v["avatar_url"], &v["language"]), (&Value::Null, &json!("es")));
    assert_eq!(patch(&leo, json!({"username": "ANA"})).await.0, 409);
    for bad in [
        json!({"avatar_url": "javascript:alert(1)"}),
        json!({"language": "<b>"}),
        json!({"display_name": "x".repeat(51)}),
        json!({"username": "a@b.com"}),
    ] {
        assert_eq!(patch(&leo, bad).await.0, 400);
    }
    let path = format!("/players/{}", text(&ana["player"]["id"]));
    let (_, v) = s.play(Method::GET, &p, &path, &leo, Value::Null).await;
    let mut fields: Vec<_> = v.as_object().unwrap().keys().map(String::as_str).collect();
    fields.sort();
    assert_eq!(fields, ["avatar_url", "display_name", "id", "username"]);
}

#[tokio::test]
async fn stored_objects_respect_owners_and_permissions() {
    let s = Server::ready().await;
    let (p, key) = s.project("Game").await;
    let (q, key_q) = s.project("Other").await;
    let ana = s.register(&p, "ana@example.com", None).await;
    let leo = s.register(&p, "leo@example.com", None).await;
    let ana_id = text(&ana["player"]["id"]);
    let slot = "/storage/progress/slot1";
    let from_ana = format!("{slot}?owner={ana_id}");
    let put =
        async |who: &Value, path: &str, body: Value| s.play(Method::PUT, &p, path, who, body).await;
    let get = async |who: &Value, path: &str| s.play(Method::GET, &p, path, who, Value::Null).await;
    let server = async |project: &str, key: &str, ops: Value| {
        let path = format!("{project}/server/storage/batch");
        let (st, v) = s.api(Method::POST, &path, Some(key), json!({"operations": ops})).await;
        (st.as_u16(), v)
    };

    assert_eq!(put(&ana, slot, json!({"value": {"level": 7}})).await.0, 200);
    assert_eq!(get(&ana, slot).await.1["value"]["level"], 7);
    // Private by default, readable once public, never writable by others.
    assert_eq!(get(&leo, &from_ana).await.0, 404);
    let list = format!("/storage?owner={ana_id}");
    assert_eq!(get(&leo, &list).await.1["objects"], json!([]));
    put(&ana, slot, json!({"value": {"level": 8}, "read": "public"})).await;
    assert_eq!(get(&leo, &from_ana).await.1["value"]["level"], 8);
    // The permission stays when it is not mentioned.
    put(&ana, slot, json!({"value": {"level": 9}})).await;
    assert_eq!(get(&leo, "/storage?owner=*").await.1["objects"][0]["value"]["level"], 9);
    let steal = json!({"operations": [{"op": "set", "collection": "progress", "key": "slot1",
        "value": 0, "owner": ana_id}]});
    let (st, v) = s.play(Method::POST, &p, "/storage/batch", &leo, steal).await;
    assert_eq!((st, code(&v)), (403, "not_owner"));

    // Coins: created by the player first, then taken over by the server.
    put(&ana, "/storage/wallet/coins", json!({"value": 999_999})).await;
    let coins =
        json!({"op": "set", "collection": "wallet", "key": "coins", "value": 50, "owner": ana_id});
    assert_eq!(server(&p, &key, json!([coins])).await.0, 200);
    for body in [json!({"value": 1000}), json!({"value": 1000, "if_version": 0})] {
        let (st, v) = put(&ana, "/storage/wallet/coins", body).await;
        assert_eq!((st, code(&v)), (403, "read_only"));
    }
    let version = get(&ana, "/storage/wallet/coins").await.1["version"].clone();
    let (st, _) =
        put(&ana, "/storage/wallet/coins", json!({"value": 1, "if_version": version})).await;
    assert_eq!(st, 403);
    let (st, _) = s.play(Method::DELETE, &p, "/storage/wallet/coins", &ana, Value::Null).await;
    assert_eq!(st, 403);
    assert_eq!(get(&ana, "/storage/wallet/coins").await.1["value"], 50);
    let (st, v) = put(&ana, "/storage/server_bans/me", json!({"value": 1})).await;
    assert_eq!((st, code(&v)), (403, "read_only"));

    // Hidden from the player altogether.
    let secret = json!({"op": "set", "collection": "notes", "key": "k", "value": "cheater?",
        "owner": ana_id, "read": "server"});
    server(&p, &key, json!([secret])).await;
    assert_eq!(get(&ana, "/storage/notes/k").await.0, 404);
    assert!(!get(&ana, "/storage").await.1.to_string().contains("cheater"));
    assert_eq!(get(&ana, "/storage?where=%22cheater?%22").await.1["objects"], json!([]));

    // Project data: hidden until made public, and never writable from the game.
    let shop = |read: Option<&str>| {
        json!([{"op": "set", "collection": "shop", "key": "sword",
        "value": {"price": 10}, "read": read}])
    };
    server(&p, &key, shop(None)).await;
    assert_eq!(get(&leo, "/data/shop/sword").await.0, 404);
    server(&p, &key, shop(Some("public"))).await;
    assert_eq!(get(&leo, "/data/shop/sword").await.1["value"]["price"], 10);
    assert_eq!(get(&leo, "/data?collection=shop").await.1["objects"].as_array().unwrap().len(), 1);
    assert_eq!(put(&leo, "/data/shop/sword", json!({"value": 0})).await.0, 405);
    assert_eq!(get(&leo, "/storage/shop/sword").await.0, 404);

    // Another project's key cannot reach any of it.
    let (st, v) = server(&q, &key_q, json!([coins])).await;
    assert_eq!((st, code(&v)), (404, "not_found"));
    for owner in ["", "?owner=*", &format!("?owner={ana_id}")] {
        let path = format!("{q}/server/storage{owner}");
        let (_, v) = s.api(Method::GET, &path, Some(&key_q), Value::Null).await;
        assert_eq!(v["objects"], json!([]));
    }
    let path = format!("{q}/storage/progress/slot1?owner={ana_id}");
    let token = text(&ana["access_token"]);
    assert_eq!(s.api(Method::GET, &path, Some(&token), Value::Null).await.0, 401);

    // Deleting the player deletes the data.
    s.api(Method::DELETE, &format!("{p}/server/players/{ana_id}"), Some(&key), Value::Null).await;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM objects WHERE owner_id IS NOT NULL")
        .fetch_one(&s.state.db)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn versions_and_batches_prevent_lost_updates() {
    let s = Server::ready().await;
    let (p, _) = s.project("Game").await;
    let ana = s.register(&p, "ana@example.com", None).await;
    let put = async |body: Value| s.play(Method::PUT, &p, "/storage/save/a", &ana, body).await;
    let (st, v) = put(json!({"value": 1, "if_version": 0})).await;
    assert_eq!(st, 200);
    let first = v["version"].clone();
    assert_eq!(code(&put(json!({"value": 2, "if_version": 0})).await.1), "version_conflict");
    assert_eq!(put(json!({"value": 2, "if_version": first})).await.0, 200);
    assert_eq!(put(json!({"value": 3, "if_version": first})).await.0, 409);
    // Deleted and created again: the old version still does not match.
    s.play(Method::DELETE, &p, "/storage/save/a", &ana, Value::Null).await;
    put(json!({"value": 1})).await;
    assert_eq!(put(json!({"value": 9, "if_version": first})).await.0, 409);

    let batch = async |ops: Value| {
        s.play(Method::POST, &p, "/storage/batch", &ana, json!({"operations": ops})).await
    };
    let set = |key: &str, value: Value| json!({"op": "set", "collection": "save", "key": key, "value": value});
    // One bad operation undoes all of them.
    let mut stale = set("a", json!(5));
    stale["if_version"] = first;
    assert_eq!(batch(json!([set("b", json!(1)), stale])).await.0, 409);
    assert_eq!(s.play(Method::GET, &p, "/storage/save/b", &ana, Value::Null).await.0, 404);
    let (st, v) =
        batch(json!([set("z", json!(1)), {"op": "delete", "collection": "save", "key": "a"}]))
            .await;
    assert_eq!(
        (st, &v["results"][0]["key"], &v["results"][1]["version"]),
        (200, &json!("z"), &Value::Null)
    );
    assert_eq!(batch(json!([set("b", json!(1)), set("b", json!(2))])).await.0, 400);
    for bad in [json!("x".repeat(256 * 1024)), json!("nul\u{0}")] {
        assert_eq!(batch(json!([set("b", bad)])).await.0, 400);
    }
    for name in ["no/slash", "..", "", "ñ"] {
        assert_eq!(batch(json!([set(name, json!(1))])).await.0, 400);
    }

    // Two batches over the same keys in opposite order never deadlock.
    let (fwd, back) = (
        json!([set("b", json!(1)), set("c", json!(1))]),
        json!([set("c", json!(2)), set("b", json!(2))]),
    );
    for _ in 0..15 {
        let (x, y) = tokio::join!(batch(fwd.clone()), batch(back.clone()));
        assert_eq!((x.0, y.0), (200, 200));
    }

    // Search by content, and pages.
    for i in 0..5 {
        batch(json!([set(&format!("s{i}"), json!({"level": i % 2, "tags": ["x"]}))])).await;
    }
    let list = async |q: &str| {
        s.play(Method::GET, &p, &format!("/storage?{q}"), &ana, Value::Null).await.1
    };
    let found = list("where=%7B%22level%22:1%7D").await;
    assert_eq!(found["objects"].as_array().unwrap().len(), 2);
    let one = list("collection=save&limit=6").await;
    let two = list(&format!("collection=save&limit=6&before={}", one["next"])).await;
    assert_eq!(
        (one["objects"].as_array().unwrap().len(), two["objects"].as_array().unwrap().len()),
        (6, 2)
    );
    assert!(two["next"].is_null());
}

#[tokio::test]
async fn a_player_cannot_fill_the_disk() {
    let s = Server::ready().await;
    let (p, _) = s.project("Game").await;
    let ana = s.register(&p, "ana@example.com", None).await;
    for i in 0..11 {
        let ops: Vec<_> = (0..100)
            .map(|n| json!({"op": "set", "collection": "c", "key": format!("{i}-{n}"), "value": 1}))
            .collect();
        let (st, v) =
            s.play(Method::POST, &p, "/storage/batch", &ana, json!({"operations": ops})).await;
        assert_eq!(st, if i < 10 { 200 } else { 403 }, "{v}");
    }
}

/// The document is written by hand, so this keeps it equal to the routes in the code.
#[test]
fn openapi_describes_every_route() {
    let mut documented = Vec::new();
    let mut path = "";
    for line in include_str!("../openapi.yaml").lines() {
        if line.starts_with("components:") {
            break;
        } else if let Some(p) = line.strip_prefix("  /") {
            path = p.trim_end_matches(':');
        } else if let Some(m) = line.strip_prefix("    ").and_then(|l| l.strip_suffix(':'))
            && !m.starts_with(' ')
        {
            documented.push(format!("{m} /{path}"));
        }
    }
    let code: String = include_str!("../src/api.rs").split_whitespace().collect();
    let router = &code[code.find("pubfnrouter").unwrap()..code.find("asyncfnhealth").unwrap()];
    let (server, rest) = router.split_once("letproject=").unwrap();
    let (project, root) = rest.split_once("Router::new().route(\"/health\"").unwrap();
    let root = format!(".route(\"/health\"{root}");
    let mut routes = Vec::new();
    for (prefix, part) in
        [("/v1/{project}/server", server), ("/v1/{project}", project), ("", root.as_str())]
    {
        for r in part.split(".route(\"").skip(1) {
            let (path, handlers) = r.split_once("\",").unwrap();
            for m in ["get", "post", "put", "patch", "delete"] {
                if handlers.starts_with(&format!("{m}(")) || handlers.contains(&format!(").{m}(")) {
                    routes.push(format!("{m} {prefix}{path}"));
                }
            }
        }
    }
    documented.sort();
    routes.sort();
    assert!(routes.len() > 30);
    assert_eq!(documented, routes);
}

use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message as Ws;

struct Socket(
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
);

impl Socket {
    async fn open(s: &Server, project: &str, hello: Value) -> Self {
        let url = format!("{}/v1/{project}/rooms/socket", s.api.replace("http", "ws"));
        let mut ws = tokio_tungstenite::connect_async(url).await.unwrap().0;
        ws.send(Ws::text(hello.to_string())).await.unwrap();
        Self(ws)
    }
    async fn send(&mut self, v: Value) {
        self.0.send(Ws::text(v.to_string())).await.unwrap();
    }
    async fn data(&mut self, bytes: &[u8]) {
        self.0.send(Ws::binary(bytes.to_vec())).await.unwrap();
    }
    async fn next(&mut self) -> Ws {
        loop {
            let next = tokio::time::timeout(std::time::Duration::from_secs(5), self.0.next());
            match next.await.expect("a message within 5 s").expect("open").expect("valid") {
                Ws::Ping(_) => {}
                m => return m,
            }
        }
    }
    /// Skips ahead to the control message of this type.
    async fn until(&mut self, kind: &str) -> Value {
        loop {
            match self.next().await {
                Ws::Text(t) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    if v["type"] == kind {
                        return v;
                    }
                }
                Ws::Close(c) => panic!("closed while waiting for {kind}: {c:?}"),
                _ => {}
            }
        }
    }
    async fn closed(&mut self) -> (u16, String) {
        loop {
            if let Ws::Close(Some(c)) = self.next().await {
                return (c.code.into(), c.reason.to_string());
            }
        }
    }
}

impl Server {
    async fn enter(&self, p: &str, who: &Value, body: Value) -> (Value, Socket, Value) {
        let path =
            if body.get("room").or(body.get("code")).is_some() { "/rooms/join" } else { "/rooms" };
        let (st, v) = self.play(Method::POST, p, path, who, body).await;
        assert!(st < 300, "{v}");
        let mut ws = Socket::open(self, p, json!({"type": "join", "ticket": v["ticket"]})).await;
        let hello = ws.until("joined").await;
        (v["room"].clone(), ws, hello)
    }
}

#[tokio::test]
async fn players_meet_talk_and_come_back() {
    let s = Server::ready().await;
    let (p, key) = s.project("Game").await;
    let ana = s.register(&p, "ana@example.com", Some("ana")).await;
    let leo = s.register(&p, "leo@example.com", Some("leo")).await;
    let new = json!({"name": "Duel", "max_players": 2, "metadata": {"map": "ice"}});
    let (room, mut a, hello) = s.enter(&p, &ana, new).await;
    assert_eq!(
        (&hello["players"][0]["name"], &hello["players"][0]["host"]),
        (&json!("ana"), &json!(true))
    );
    let (_, list) =
        s.play(Method::GET, &p, "/rooms?where=%7B%22map%22:%22ice%22%7D", &leo, Value::Null).await;
    assert_eq!(
        (&list["rooms"][0]["players"], &list["rooms"][0]["max_players"]),
        (&json!(1), &json!(2))
    );
    let (_, mut l, hello) = s.enter(&p, &leo, json!({"code": room["code"]})).await;
    let slot = hello["you"].as_u64().unwrap() as u8;
    assert_eq!(a.until("player").await["player"]["name"], "leo");

    l.data(&[5, 0, 0, 0, b'h', b'i']).await;
    assert_eq!(a.next().await, Ws::binary(vec![5, 0, slot, 0, b'h', b'i']));
    l.send(json!({"type": "ping", "t": 17})).await;
    assert_eq!(l.until("pong").await["t"], 17);
    l.send(json!({"type": "update", "open": false})).await;
    assert_eq!(l.until("error").await["code"], "not_host");
    l.send(json!({"type": "nonsense"})).await;
    assert_eq!(l.until("error").await["code"], "invalid_message");
    a.send(json!({"type": "update", "state": {"round": 1}})).await;
    assert_eq!(l.until("state").await["changes"]["round"], 1);

    // The line drops without a goodbye, and Leo comes back to his seat.
    drop(l);
    assert_eq!(a.until("player").await["player"]["connected"], false);
    let resume = json!({"type": "resume", "room": room["id"], "token": hello["resume_token"]});
    let mut l = Socket::open(&s, &p, resume.clone()).await;
    let back = l.until("resumed").await;
    assert_eq!((&back["you"], &back["state"]["round"]), (&json!(slot), &json!(1)));
    let mut again = Socket::open(&s, &p, resume.clone()).await;
    again.until("resumed").await;
    assert_eq!(l.closed().await, (4000, "replaced".into()));
    let mut l = again;
    let mut forged = resume;
    forged["token"] = json!("rs_made-up");
    assert_eq!(Socket::open(&s, &p, forged).await.closed().await, (4000, "not_found".into()));

    // The console and the backend see it live.
    let (_, v) = s.console(Method::GET, &format!("/projects/{p}/rooms"), Value::Null).await;
    assert_eq!((&v["online"], v["rooms"][0]["members"].as_array().unwrap().len()), (&json!(2), 2));
    assert_eq!(
        s.console(Method::GET, "/online", Value::Null).await.1[&p],
        json!({"players": 2, "rooms": 1})
    );

    // Leaving frees the seat; blocking takes the player out at once.
    l.send(json!({"type": "leave"})).await;
    assert_eq!(l.closed().await, (4000, "left".into()));
    assert_eq!(a.until("player_left").await["reason"], "left");
    let path = format!("{p}/server/players/{}", text(&ana["player"]["id"]));
    s.api(Method::PATCH, &path, Some(&key), json!({"disabled": true})).await;
    assert_eq!(a.closed().await, (4000, "signed_out".into()));
    let (_, v) = s.api(Method::GET, &format!("{p}/server/rooms"), Some(&key), Value::Null).await;
    assert_eq!(v["rooms"], json!([]));
}

#[tokio::test]
async fn room_tickets_cannot_be_reused_or_moved() {
    let s = Server::ready().await;
    let (a, _) = s.project("A").await;
    let (b, key_b) = s.project("B").await;
    let ana = s.register(&a, "ana@example.com", None).await;
    let leo = s.register(&b, "leo@example.com", None).await;
    let (st, v) = s.play(Method::POST, &a, "/rooms", &ana, json!({})).await;
    assert_eq!(st, 201);
    let (room, hello) = (&v["room"], json!({"type": "join", "ticket": v["ticket"]}));
    let refused =
        async |project: &str, hello: Value| Socket::open(&s, project, hello).await.closed().await.1;
    assert_eq!(refused(&b, hello.clone()).await, "invalid_ticket");
    assert_eq!(
        refused(&a, json!({"type": "join", "ticket": ana["access_token"]})).await,
        "invalid_ticket"
    );
    assert_eq!(refused(&a, json!({"hello": 1})).await, "invalid_ticket");
    let mut first = Socket::open(&s, &a, hello.clone()).await;
    first.until("joined").await;
    assert_eq!(refused(&a, hello).await, "invalid_ticket");

    // From project B the room does not exist.
    for body in [json!({"room": room["id"]}), json!({"code": room["code"]})] {
        assert_eq!(s.play(Method::POST, &b, "/rooms/join", &leo, body).await.0, 404);
    }
    let path = format!("{b}/server/rooms/{}", text(&room["id"]));
    assert_eq!(s.api(Method::DELETE, &path, Some(&key_b), Value::Null).await.0, 404);
    let (_, v) = s.console(Method::GET, &format!("/projects/{b}/rooms"), Value::Null).await;
    assert_eq!(v, json!({"online": 0, "rooms": []}));

    // Coming in from another tab moves the player there.
    let (_, mut second, _) = s.enter(&a, &ana, json!({"room": room["id"]})).await;
    assert_eq!(first.closed().await, (4000, "replaced".into()));
    // Signing out leaves the room; so does deleting the project.
    s.play(Method::POST, &a, "/auth/logout", &ana, json!({})).await;
    assert_eq!(second.closed().await.1, "signed_out");
    let (_, mut l, _) = s.enter(&b, &leo, json!({})).await;
    s.console(Method::DELETE, &format!("/projects/{b}"), json!({"name": "B"})).await;
    assert_eq!(l.closed().await.1, "room_closed");
}

#[tokio::test]
async fn rooms_resist_abuse() {
    let s = Server::ready().await;
    let (p, _) = s.project("Game").await;
    let ana = s.register(&p, "ana@example.com", None).await;
    let leo = s.register(&p, "leo@example.com", None).await;
    for bad in [
        json!({"max_players": 0}),
        json!({"max_players": 101}),
        json!({"metadata": {"x": "y".repeat(5000)}}),
        json!({"reconnect_seconds": 301}),
        json!({"name": "n".repeat(61)}),
    ] {
        assert_eq!(s.play(Method::POST, &p, "/rooms", &ana, bad).await.0, 400);
    }
    let (room, mut a, _) = s.enter(&p, &ana, json!({"private": true, "password": "x1"})).await;
    let (_, v) = s.play(Method::GET, &p, "/rooms?all=true", &leo, Value::Null).await;
    assert_eq!(v["rooms"], json!([]));
    let mut last = 0;
    for _ in 0..31 {
        let guess = json!({"code": room["code"], "password": "no"});
        last = s.play(Method::POST, &p, "/rooms/join", &leo, guess).await.0;
    }
    assert_eq!(last, 429);
    // A flood ends the connection and frees the seat.
    for _ in 0..600 {
        if a.0.send(Ws::binary(vec![1, 0, 0, 0])).await.is_err() {
            break;
        }
    }
    assert_eq!(a.closed().await, (4000, "rate_limited".into()));
    let (_, mut a, _) = s.enter(&p, &ana, json!({})).await;
    let _ = a.0.send(Ws::binary(vec![0; 70 * 1024])).await;
    let gone = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while let Some(Ok(m)) = a.0.next().await {
            assert!(!matches!(m, Ws::Binary(_)));
        }
    });
    gone.await.expect("oversized messages end the connection");
    // Without a session there is nothing to see.
    assert_eq!(s.api(Method::GET, &format!("{p}/rooms"), None, Value::Null).await.0, 401);
}

#[tokio::test]
async fn the_dashboard_has_live_figures() {
    let mut s = Server::ready().await;
    s.project("Game").await;
    tokio::time::sleep(std::time::Duration::from_millis(4300)).await;
    let (st, v) = s.console(Method::GET, "/dashboard", Value::Null).await;
    assert_eq!(st, 200);
    let sample = &v["samples"][0];
    let number = |v: &Value| v.as_f64().unwrap();
    assert!((0.0..=100.0).contains(&number(&sample["cpu"])));
    assert!(number(&sample["memory"]) > number(&sample["memory_self"]));
    assert!(number(&sample["memory_self"]) > 1e6 && number(&v["machine"]["disk_total"]) > 1e9);
    assert_eq!((&v["database"]["ok"], &v["cache"]["ok"]), (&json!(true), &json!(true)));
    assert!(!text(&v["machine"]["congestion_control"]).is_empty());
    let (_, v) = s.console(Method::GET, "/totals", Value::Null).await;
    assert_eq!((&v["projects"], &v["players"]), (&json!(1), &json!(0)));
    s.cookie.clear();
    for path in ["/dashboard", "/totals", "/online"] {
        assert_eq!(s.console(Method::GET, path, Value::Null).await.0, 401);
    }
}

/// Built by scripts/test.sh, or with
/// `cargo build --release --target wasm32-wasip2 --manifest-path tests/script/Cargo.toml`.
fn test_script() -> Vec<u8> {
    let path = "../../tests/script/target/wasm32-wasip2/release/test_script.wasm";
    std::fs::read(path).expect("build tests/script first")
}

impl Server {
    async fn deploy(&self, project: &str, key: &str, wasm: Vec<u8>) -> (StatusCode, Value) {
        let req = self
            .http
            .post(format!("{}/v1/{project}/server/scripts?note=test", self.api))
            .bearer_auth(key)
            .body(wasm);
        self.send(req, Value::Null).await
    }

    async fn rpc(&self, project: &str, name: &str, who: &Value, body: Value) -> (u16, Value) {
        self.play(Method::POST, project, &format!("/rpc/{name}"), who, body).await
    }

    async fn logs(&self, project: &str) -> String {
        let path = format!("/projects/{project}/scripts/logs");
        self.console(Method::GET, &path, Value::Null).await.1.to_string()
    }
}

#[tokio::test]
async fn scripts_answer_calls_and_run_hooks() {
    let s = Server::ready().await;
    let (p, key) = s.project("Game").await;
    let early = s.register(&p, "early@example.com", None).await;
    assert_eq!(s.rpc(&p, "echo", &early, json!(1)).await.0, 404);
    let (st, v) = s.deploy(&p, &key, test_script()).await;
    assert_eq!((st.as_u16(), &v["version"], &v["active"]), (201, &json!(1), &json!(true)), "{v}");
    assert_eq!(v["manifest"]["rooms"], json!([{"kind": "arena", "tick_rate": 20}]));

    let body = json!({"a": [1, "ñ", null]});
    assert_eq!(s.rpc(&p, "echo", &early, body.clone()).await, (200, body));
    assert_eq!(s.rpc(&p, "missing", &early, json!(1)).await.0, 404);
    // Registering goes through both hooks: a changed name and a present.
    let ana = s.register(&p, "ana@example.com", Some("ana")).await;
    assert_eq!(ana["player"]["username"], "ANA");
    assert_eq!(s.rpc(&p, "who", &ana, json!(null)).await.1["email"], "ana@example.com");
    let banned = json!({"email": "x@banned.example", "password": PASS});
    let (st, v) = s.api(Method::POST, &format!("{p}/auth/register"), None, banned).await;
    assert_eq!((st.as_u16(), code(&v)), (400, "domain_banned"));

    // Coins can be spent through the script and in no other way, even all at once.
    let (st, v) = s.play(Method::PUT, &p, "/storage/wallet/coins", &ana, json!({"value": 9})).await;
    assert_eq!((st, code(&v)), (403, "read_only"));
    let buys: Vec<_> = (0..6).map(|_| s.rpc(&p, "buy", &ana, json!({"price": 30}))).collect();
    let mut paid = 0;
    for r in futures_util::future::join_all(buys).await {
        match r {
            (200, _) => paid += 1,
            (400, v) => assert_eq!(code(&v), "not_enough_coins"),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(paid, 3);
    let id = ana["player"]["id"].clone();
    let (_, v) = s.rpc(&p, "find", &early, id).await;
    assert_eq!((&v["coins"], &v["player"]["username"]), (&json!(10), &json!("ANA")));
    let (st, v) = s.rpc(&p, "buy", &ana, json!({"cost": 1})).await;
    assert_eq!((st, code(&v)), (400, "invalid_request"));

    let save = async |path: &str, value: Value| {
        s.play(Method::PUT, &p, path, &ana, json!({"value": value})).await
    };
    save("/storage/scores/best", json!(999_999)).await;
    let (_, v) = s.play(Method::GET, &p, "/storage/scores/best", &ana, Value::Null).await;
    assert_eq!(v["value"], 1000);
    assert_eq!(code(&save("/storage/forbidden/x", json!(1)).await.1), "not_here");

    // The backend is told apart from players.
    assert_eq!(code(&s.rpc(&p, "backend_only", &ana, json!(null)).await.1), "backend_only");
    let path = format!("{p}/server/rpc/backend_only");
    assert_eq!(s.api(Method::POST, &path, Some(&key), json!(null)).await.1, "yes");
    let path = format!("{p}/server/rpc/who");
    let (_, v) = s.api(Method::POST, &path, Some(&key), json!(null)).await;
    assert_eq!(code(&v), "player_required");
}

#[tokio::test]
async fn scripts_cannot_escape_or_hurt_others() {
    let s = Server::ready().await;
    let (a, key_a) = s.project("A").await;
    let (b, key_b) = s.project("B").await;
    let in_b = s.register(&b, "bob@example.com", None).await;
    s.play(Method::PUT, &b, "/storage/wallet/coins", &in_b, json!({"value": 5})).await;
    assert_eq!(s.deploy(&a, &key_a, test_script()).await.0, 201);
    let ana = s.register(&a, "ana@example.com", None).await;

    assert_eq!(
        s.rpc(&a, "escape", &ana, json!(null)).await.1,
        json!({"files": [], "net": false, "write": false, "env": 0, "args": 0})
    );
    // Nothing of project B can be seen, even knowing the ids.
    let (_, v) = s.rpc(&a, "find", &ana, in_b["player"]["id"].clone()).await;
    assert_eq!(v, json!({"player": null, "coins": null, "objects": 1}));
    assert_eq!(s.rpc(&b, "echo", &in_b, json!(1)).await.0, 404);
    let path = format!("{b}/server/scripts");
    assert_eq!(s.api(Method::GET, &path, Some(&key_a), Value::Null).await.0, 401);
    // Memory does not pass from one call to the next.
    for _ in 0..3 {
        assert_eq!(s.rpc(&a, "remember", &ana, json!(null)).await.1, 0);
    }

    // While one script spins for ever, everything else goes on.
    let spin = s.rpc(&a, "spin", &ana, json!(null));
    let others = async {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let start = std::time::Instant::now();
        for i in 0..20 {
            assert_eq!(s.rpc(&a, "echo", &ana, json!(i)).await.1, i);
            assert_eq!(s.me(&b, &in_b).await, 200);
        }
        start.elapsed()
    };
    let ((st, v), took) = tokio::join!(spin, others);
    assert_eq!((st, code(&v)), (500, "script_error"));
    assert!(took.as_secs_f32() < 3.0, "{took:?}");

    for (name, body) in [
        ("hog", json!(null)),
        ("dig", json!(100_000_000)),
        ("crash", json!(null)),
        ("shout", json!(2_000_000)),
    ] {
        let (st, v) = s.rpc(&a, name, &ana, body).await;
        assert_eq!((st, code(&v)), (500, "script_error"), "{name}");
        assert!(!v.to_string().contains("secret"));
    }
    assert_eq!(code(&s.rpc(&a, "odd_code", &ana, json!(null)).await.1), "refused");
    assert_eq!(s.rpc(&a, "echo", &ana, json!("alive")).await.1, "alive");
    // The details are for the project's log only.
    let logs = s.logs(&a).await;
    for expected in ["secret detail", "took too long", "not JSON of up to 1 MB"] {
        assert!(logs.contains(expected), "{expected}: {logs}");
    }
    assert!(!s.logs(&b).await.contains("secret"));
    let (st, v) = s.deploy(&b, &key_b, b"\0asm\x01\0\0\0".to_vec()).await;
    assert_eq!((st.as_u16(), code(&v)), (400, "invalid_script"));
    let mut broken = test_script();
    broken.truncate(5000);
    assert_eq!(code(&s.deploy(&b, &key_b, broken).await.1), "invalid_script");
}

#[tokio::test]
async fn scripts_run_rooms_with_their_own_rules() {
    let s = Server::ready().await;
    let (p, key) = s.project("Game").await;
    let early = s.register(&p, "early@example.com", None).await;
    let new = |level: u32| json!({"kind": "arena", "params": {"level": level}});
    assert_eq!(s.play(Method::POST, &p, "/rooms", &early, new(1)).await.0, 404);
    s.deploy(&p, &key, test_script()).await;
    let ana = s.register(&p, "ana@example.com", Some("ana")).await;
    let leo = s.register(&p, "leo@example.com", Some("leo")).await;
    let grumpy = s.register(&p, "g@example.com", Some("grumpy")).await;
    let (st, v) = s.play(Method::POST, &p, "/rooms", &ana, new(99)).await;
    assert_eq!((st, code(&v)), (400, "no_such_level"));

    let (room, mut a, hello) = s.enter(&p, &ana, new(3)).await;
    assert_eq!(
        (&room["kind"], &hello["state"]),
        (&json!("arena"), &json!({"level": 3, "by": "ANA"}))
    );
    assert_eq!(hello["players"][0]["host"], false);
    let from_script = |m: Ws| match m {
        Ws::Binary(b) => {
            assert_eq!(&b[2..4], [0, 0], "the script is slot 0");
            (b[0], serde_json::from_slice::<Value>(&b[4..]).unwrap())
        }
        other => panic!("{other:?}"),
    };
    assert_eq!(from_script(a.next().await), (1, json!({"welcome": "ANA", "number": 1})));
    let (st, v) =
        s.play(Method::POST, &p, "/rooms/join", &grumpy, json!({"room": room["id"]})).await;
    assert_eq!((st, code(&v)), (400, "too_grumpy"));
    let (_, mut l, _) = s.enter(&p, &leo, json!({"room": room["id"]})).await;
    a.until("player").await;
    assert_eq!(from_script(l.next().await).1["number"], 2);

    // What a player sends reaches the script, which decides what others see.
    a.data(&[99, 0, 0, 0, 1]).await;
    a.data(&[10, 0, 255, 255, 1, 2, 3]).await;
    for ws in [&mut a, &mut l] {
        assert_eq!(from_script(ws.next().await), (10, json!({"from": 1, "bytes": 3})));
    }
    a.send(json!({"type": "update", "state": {"level": 9}})).await;
    assert_eq!(a.until("error").await["code"], "not_host");
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    a.data(&[11, 0, 0, 0]).await;
    let ticks = from_script(a.next().await).1.as_u64().unwrap();
    assert!((8..=40).contains(&ticks), "{ticks} ticks");

    drop(l);
    a.until("player").await;
    assert_eq!(from_script(a.next().await), (3, json!(false)));

    // A new version leaves this room with its own, and it still ends properly.
    let (_, v) = s.deploy(&p, &key, test_script()).await;
    assert_eq!(v["version"], 2);
    a.data(&[15, 0, 0, 0]).await;
    assert_eq!(a.closed().await.1, "room_closed");
    let path = format!("/projects/{p}/storage?collection=results");
    let mut joined = Value::Null;
    for _ in 0..50 {
        joined = s.console(Method::GET, &path, Value::Null).await.1["objects"][0]["value"].clone();
        if !joined.is_null() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(joined, json!({"joined": 2}));

    // Broken rooms close by themselves, and only them.
    let (_, mut good, _) = s.enter(&p, &leo, new(1)).await;
    from_script(good.next().await);
    for op in [12u8, 13] {
        let (_, mut bad, _) = s.enter(&p, &ana, new(1)).await;
        bad.data(&[op, 0, 0, 0]).await;
        assert_eq!(bad.closed().await, (4000, "script_error".into()));
    }
    good.data(&[14, 0, 0, 0]).await;
    assert_eq!(good.closed().await.1, "kicked");
    assert!(s.logs(&p).await.contains("room crash"));
}

#[tokio::test]
async fn script_versions_can_go_back_and_off() {
    let s = Server::ready().await;
    let (p, key) = s.project("Game").await;
    let ana = s.register(&p, "ana@example.com", None).await;
    for v in 1..=3 {
        assert_eq!(s.deploy(&p, &key, test_script()).await.1["version"], v);
    }
    let path = format!("/projects/{p}/scripts");
    let active = async || {
        let v = s.console(Method::GET, &path, Value::Null).await.1;
        let list = v["versions"].as_array().unwrap().clone();
        list.iter().find(|v| v["active"] == true).map(|v| v["version"].clone())
    };
    assert_eq!(active().await, Some(json!(3)));
    let put = async |v: Value| s.console(Method::PUT, &path, json!({"version": v})).await.0;
    assert_eq!(put(json!(1)).await, 204);
    assert_eq!(active().await, Some(json!(1)));
    assert_eq!(put(json!(9)).await, 404);
    assert_eq!(put(json!(null)).await, 204);
    assert_eq!((active().await, s.rpc(&p, "echo", &ana, json!(1)).await.0), (None, 404));
    let on = format!("{p}/server/scripts/active");
    assert_eq!(s.api(Method::PUT, &on, Some(&key), json!({"version": 2})).await.0, 204);
    assert_eq!(s.rpc(&p, "echo", &ana, json!(1)).await.0, 200);
    // Logs are read from where one left off.
    let logs = format!("{p}/server/scripts/logs");
    let (_, v) = s.api(Method::GET, &logs, Some(&key), Value::Null).await;
    let last = v["entries"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["message"], "echo 1");
    let (_, v) =
        s.api(Method::GET, &format!("{logs}?after={}", last["seq"]), Some(&key), Value::Null).await;
    assert_eq!(v["entries"], json!([]));
    assert_eq!(
        s.console(Method::DELETE, &format!("/projects/{p}"), json!({"name": "Game"})).await.0,
        204
    );
}
