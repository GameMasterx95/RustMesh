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
            data_dir: std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(&name),
            public_url: None,
            admin_user: None,
            admin_password: None,
            trust_proxy: true,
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
        let mut s = Self::fresh().await;
        s.sign_in("admin", "rustmesh").await;
        let (st, _) = s
            .console(
                Method::PUT,
                "/account",
                json!({"current_password": "rustmesh", "username": "boss", "new_password": PASS}),
            )
            .await;
        assert_eq!(st, 200);
        s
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
