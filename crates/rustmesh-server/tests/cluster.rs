//! Several real servers linked together, each with its own database and ports.
//! Start `compose.test.yml` first; scripts/test.sh does.
use futures_util::{SinkExt, StreamExt};
use reqwest::{Client, Method};
use rustmesh_server::{Exit, config::Config, google::CERTS_URL, run};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use std::{
    net::{TcpListener, UdpSocket},
    path::Path,
    sync::atomic::{AtomicU16, Ordering},
    time::{Duration, Instant},
};
use tokio::{sync::oneshot, time::sleep};
use tokio_tungstenite::tungstenite::Message as Ws;
use uuid::Uuid;

const PG: &str = "postgres://postgres:test@127.0.0.1:55432";
const PASS: &str = "a-good-password";

struct Machine {
    config: Config,
    http: Client,
    running: Option<(oneshot::Sender<()>, std::thread::JoinHandle<()>)>,
    cookie: String,
}

/// A free port below those that outgoing connections use, which could take it while a server
/// changes its role.
fn port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let start = (std::process::id() % 100) as u16 * 100;
    loop {
        let p = 20_000 + (start + NEXT.fetch_add(1, Ordering::Relaxed)) % 10_000;
        if TcpListener::bind(("127.0.0.1", p)).is_ok() && UdpSocket::bind(("127.0.0.1", p)).is_ok()
        {
            return p;
        }
    }
}

impl Machine {
    async fn on() -> Self {
        let name = format!("k{}", Uuid::now_v7().simple());
        let mut pg = PgConnection::connect(PG).await.expect("start compose.test.yml first");
        sqlx::raw_sql(AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&mut pg)
            .await
            .unwrap();
        let at = || format!("127.0.0.1:{}", port()).parse().unwrap();
        let config = Config {
            database_url: format!("{PG}/{name}"),
            valkey_url: "redis://127.0.0.1:56379/9".into(),
            api_addr: at(),
            console_addr: at(),
            cluster_addr: at(),
            replica_addr: at(),
            // PostgreSQL runs in a container and calls back to this machine.
            replica_host: "host.docker.internal".into(),
            data_dir: Path::new(env!("CARGO_TARGET_TMPDIR")).join(&name),
            public_url: None,
            admin_user: None,
            admin_password: Some(PASS.into()),
            google_certs_url: CERTS_URL.into(),
            trust_proxy: true,
        };
        let mut m = Self { config, http: Client::new(), running: None, cookie: String::new() };
        // The container reaches this machine through Docker's bridge, not the loopback.
        m.config.replica_addr.set_ip("0.0.0.0".parse().unwrap());
        m.start().await;
        m.sign_in().await;
        m
    }

    async fn start(&mut self) {
        let config = self.config.clone();
        let (stop, stopped) = oneshot::channel::<()>();
        // A thread and a runtime of its own, like a separate machine.
        let task = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let mut stopped = Box::pin(async { drop(stopped.await) });
                while let Exit::Restart = run(&config, &mut stopped).await.unwrap() {}
            });
        });
        self.running = Some((stop, task));
        self.up().await;
    }

    async fn up(&self) {
        within(20, async || self.http.get(self.api("/ping")).send().await.is_ok()).await;
    }

    /// Like pulling the plug: nothing is said to anyone.
    async fn off(&mut self) {
        let (stop, task) = self.running.take().unwrap();
        let _ = stop.send(());
        tokio::task::spawn_blocking(|| task.join().unwrap()).await.unwrap();
    }

    fn api(&self, path: &str) -> String {
        format!("http://{}{path}", self.config.api_addr)
    }

    async fn sign_in(&mut self) {
        let r = self
            .http
            .post(format!("http://{}/api/login", self.config.console_addr))
            .header("x-rustmesh-console", "1")
            // Rate limits go by address, and every test runs on this one.
            .header("x-forwarded-for", format!("10.9.{}.{}", port() >> 8, port() & 255))
            .json(&json!({"username": "admin", "password": PASS}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let set = r.headers()["set-cookie"].to_str().unwrap();
        self.cookie = set.split(';').next().unwrap().to_owned();
    }

    async fn console(&self, method: Method, path: &str, body: Value) -> (u16, Value) {
        let url = format!("http://{}/api{path}", self.config.console_addr);
        let req = self.http.request(method, url).header("x-rustmesh-console", "1");
        send(req.header("cookie", &self.cookie), body).await
    }

    async fn play(&self, method: Method, path: &str, token: &str, body: Value) -> (u16, Value) {
        let mut req = self.http.request(method, self.api(&format!("/v1/{path}")));
        if !token.is_empty() {
            req = req.bearer_auth(token);
        }
        send(req, body).await
    }

    async fn cluster(&self) -> Value {
        self.console(Method::GET, "/cluster", Value::Null).await.1
    }

    async fn server(&self, name: &str) -> Value {
        let list = self.cluster().await["servers"].as_array().unwrap().clone();
        list.into_iter().find(|s| s["name"] == name).unwrap_or_default()
    }

    /// Links `other` and waits until it can hold rooms.
    async fn add(&self, name: &str, other: &Machine, capacity: u32) -> Uuid {
        let key = other.cluster().await["key"].as_str().unwrap().to_owned();
        let (st, v) =
            self.console(Method::POST, "/cluster/servers", other.form(name, capacity, &key)).await;
        assert_eq!(st, 201, "{v}");
        within(20, async || self.server(name).await["up"] == true).await;
        v["id"].as_str().unwrap().parse().unwrap()
    }

    fn form(&self, name: &str, capacity: u32, key: &str) -> Value {
        json!({ "name": name, "region": name, "address": self.config.cluster_addr.to_string(),
                "public_url": self.api(""), "capacity": capacity, "key": key, "draining": false })
    }

    /// Only the nodes hold rooms.
    async fn stop_hosting(&self) {
        let body = json!({"name": "Main", "region": "", "hosts": false, "capacity": 10, "ping_weight": 0.6});
        assert_eq!(self.console(Method::PUT, "/cluster/settings", body).await.0, 204);
    }

    async fn project(&self) -> (String, String) {
        let (st, v) = self.console(Method::POST, "/projects", json!({"name": "Game"})).await;
        assert_eq!(st, 201, "{v}");
        (text(&v["project"]["id"]), text(&v["private_key"]))
    }

    async fn player(&self, p: &str, name: &str) -> String {
        let body =
            json!({"email": format!("{name}@example.com"), "password": PASS, "username": name});
        let (st, v) = self.play(Method::POST, &format!("{p}/auth/register"), "", body).await;
        assert_eq!(st, 201, "{v}");
        text(&v["access_token"])
    }

    async fn enter(&self, p: &str, token: &str, path: &str, body: Value) -> (Value, Socket) {
        let (st, v) = self.play(Method::POST, &format!("{p}{path}"), token, body).await;
        assert!(st < 300, "{st} {v}");
        let socket = self.open(p, &v).await;
        (v, socket)
    }

    async fn open(&self, p: &str, entry: &Value) -> Socket {
        let base = entry["server"].as_str().map_or(self.api(""), str::to_owned);
        Socket::open(&base, p, json!({"type": "join", "ticket": entry["ticket"]})).await
    }
}

async fn send(req: reqwest::RequestBuilder, body: Value) -> (u16, Value) {
    let req = if body.is_null() { req } else { req.json(&body) };
    let r = req.send().await.unwrap();
    let status = r.status().as_u16();
    (status, serde_json::from_str(&r.text().await.unwrap()).unwrap_or(Value::Null))
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_else(|| panic!("expected a string, got {v}")).to_owned()
}

fn code(v: &Value) -> &str {
    v["error"]["code"].as_str().unwrap_or("")
}

async fn within(seconds: u64, check: impl AsyncFn() -> bool) {
    let start = Instant::now();
    while !check().await {
        assert!(start.elapsed() < Duration::from_secs(seconds), "not within {seconds} s");
        sleep(Duration::from_millis(100)).await;
    }
}

struct Socket(
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
);

impl Socket {
    async fn open(base: &str, p: &str, hello: Value) -> Self {
        let url = format!("{}/v1/{p}/rooms/socket", base.replace("http", "ws"));
        let mut ws = tokio_tungstenite::connect_async(url).await.unwrap().0;
        ws.send(Ws::text(hello.to_string())).await.unwrap();
        Self(ws)
    }
    async fn next(&mut self) -> Ws {
        loop {
            let next = tokio::time::timeout(Duration::from_secs(8), self.0.next()).await;
            match next.expect("a message in time").expect("open").expect("valid") {
                Ws::Ping(_) => {}
                m => return m,
            }
        }
    }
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
    async fn binary(&mut self) -> Vec<u8> {
        loop {
            if let Ws::Binary(b) = self.next().await {
                return b.to_vec();
            }
        }
    }
    async fn data(&mut self, bytes: &[u8]) {
        self.0.send(Ws::binary(bytes.to_vec())).await.unwrap();
    }
    async fn closed(&mut self) -> String {
        loop {
            if let Ws::Close(Some(c)) = self.next().await {
                return c.reason.to_string();
            }
        }
    }
}

#[tokio::test]
async fn rooms_go_to_the_best_server_and_work_there() {
    let (main, eu, us) = tokio::join!(Machine::on(), Machine::on(), Machine::on());
    let (local, _) = eu.project().await;
    let (eu_id, us_id) = (main.add("eu", &eu, 100).await, main.add("us", &us, 3).await);
    main.stop_hosting().await;
    let (p, key) = main.project().await;
    let (ana, leo) = (main.player(&p, "ana").await, main.player(&p, "leo").await);

    // A node keeps its own projects, but sends games to the main.
    let (st, v) = eu.play(Method::GET, &format!("{local}/auth/methods"), "", Value::Null).await;
    assert_eq!((st, code(&v)), (503, "not_main"));
    assert_eq!(eu.console(Method::GET, "/projects", Value::Null).await.0, 503);
    assert_eq!(eu.cluster().await["role"], "node");
    let (_, v) = main.play(Method::GET, &format!("{p}/servers"), "", Value::Null).await;
    assert_eq!(v["servers"].as_array().unwrap().len(), 2);

    // The nearest one wins, and players talk through it.
    let pings = |eu: u32, us: u32| json!({eu_id.to_string(): eu, us_id.to_string(): us});
    let near_us = json!({"name": "Duel", "metadata": {"map": "ice"}, "pings": pings(180, 20)});
    let (room, mut a) = main.enter(&p, &ana, "/rooms", near_us.clone()).await;
    assert_eq!(room["server"], us.api(""));
    a.until("joined").await;
    let found = async || {
        let path = format!("{p}/rooms?where=%7B%22map%22:%22ice%22%7D");
        main.play(Method::GET, &path, &leo, Value::Null).await.1["rooms"][0]["players"] == 1
    };
    within(5, found).await;
    let (_, mut l) =
        main.enter(&p, &leo, "/rooms/join", json!({"code": room["room"]["code"]})).await;
    let slot = l.until("joined").await["you"].as_u64().unwrap() as u8;
    l.data(&[9, 0, 0, 0, 1, 2]).await;
    assert_eq!(a.binary().await, [9, 0, slot, 0, 1, 2]);
    within(5, async || {
        let (_, v) = main.console(Method::GET, &format!("/projects/{p}/rooms"), Value::Null).await;
        v["online"] == 2
            && v["rooms"][0]["server"] == "us"
            && v["rooms"][0]["members"][1]["name"] == "leo"
    })
    .await;

    // It has room for three players: a match for two more goes elsewhere.
    let (room, mut b) = main.enter(&p, &ana, "/rooms", near_us.clone()).await;
    assert_eq!(room["server"], us.api(""));
    let (room, _c) = main.enter(&p, &ana, "/rooms", near_us.clone()).await;
    assert_eq!(room["server"], eu.api(""));
    b.0.close(None).await.unwrap();

    // What the main decides reaches the node at once.
    let (_, v) = main.play(Method::GET, &format!("{p}/me"), &leo, Value::Null).await;
    let path = format!("{p}/server/players/{}", text(&v["id"]));
    main.play(Method::PATCH, &path, &key, json!({"disabled": true})).await;
    assert_eq!(l.closed().await, "signed_out");
    let (_, v) = main.console(Method::GET, &format!("/projects/{p}/rooms"), Value::Null).await;
    let id = text(
        &v["rooms"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| {
                r["name"] == "Duel"
                    && r["server"] == "us"
                    && r["members"][0]["name"] == "ana"
                    && r["players"].as_u64() >= Some(1)
            })
            .unwrap()["id"],
    );
    assert_eq!(
        main.console(Method::DELETE, &format!("/projects/{p}/rooms/{id}"), Value::Null).await.0,
        204
    );

    // Maintenance: no new rooms there.
    let mut form = us.form("us", 100, "");
    form["draining"] = json!(true);
    let path = format!("/cluster/servers/{us_id}");
    assert_eq!(main.console(Method::PATCH, &path, form).await.0, 204);
    let (room, _d) = main.enter(&p, &ana, "/rooms", near_us).await;
    assert_eq!(room["server"], eu.api(""));

    // Unlinked, a server goes back to its own life.
    assert_eq!(
        main.console(Method::DELETE, &format!("/cluster/servers/{eu_id}"), Value::Null).await.0,
        204
    );
    within(20, async || {
        eu.play(Method::GET, &format!("{local}/auth/methods"), "", Value::Null).await.0 == 200
    })
    .await;
}

#[tokio::test]
async fn a_dead_node_leaves_the_game_and_the_main_can_restart() {
    let (mut main, mut node) = tokio::join!(Machine::on(), Machine::on());
    main.add("node", &node, 100).await;
    main.stop_hosting().await;
    let (p, _) = main.project().await;
    let ana = main.player(&p, "ana").await;
    let (_, mut a) = main.enter(&p, &ana, "/rooms", json!({"reconnect_seconds": 60})).await;
    a.until("joined").await;

    // The main goes away for a moment. The match does not notice.
    main.off().await;
    a.data(&[1, 0, 255, 255, 7]).await;
    assert_eq!(a.binary().await[4], 7);
    main.start().await;
    within(15, async || main.server("node").await["rooms"] == 1).await;
    let (_, v) = main.console(Method::GET, &format!("/projects/{p}/rooms"), Value::Null).await;
    assert_eq!(v["online"], 1);

    node.off().await;
    within(12, async || main.server("node").await["up"] == false).await;
    let (st, v) = main.play(Method::POST, &format!("{p}/rooms"), &ana, json!({})).await;
    assert_eq!((st, code(&v)), (409, "servers_full"));
    let (_, v) = main.console(Method::GET, &format!("/projects/{p}/rooms"), Value::Null).await;
    assert_eq!(v["rooms"], json!([]));
    node.start().await;
    within(15, async || main.server("node").await["up"] == true).await;
    let (st, _) = main.play(Method::POST, &format!("{p}/rooms"), &ana, json!({})).await;
    assert_eq!(st, 201);
}

#[tokio::test]
async fn scripts_run_on_nodes_with_the_data_of_the_main() {
    let (main, node) = tokio::join!(Machine::on(), Machine::on());
    main.add("node", &node, 100).await;
    main.stop_hosting().await;
    let (p, key) = main.project().await;
    let wasm = std::fs::read("../../tests/script/target/wasm32-wasip2/release/test_script.wasm")
        .expect("build tests/script first");
    let url = main.api(&format!("/v1/{p}/server/scripts"));
    let r = main.http.post(url).bearer_auth(&key).body(wasm).send().await.unwrap();
    assert_eq!(r.status(), 201);
    let (ana, grumpy) = (main.player(&p, "ana").await, main.player(&p, "grumpy").await);
    let new = json!({"kind": "arena", "params": {"level": 99}});
    let (st, v) = main.play(Method::POST, &format!("{p}/rooms"), &ana, new).await;
    assert_eq!((st, code(&v)), (400, "no_such_level"), "{v}");
    let new = json!({"kind": "arena", "params": {"level": 3}});
    let (entry, mut a) = main.enter(&p, &ana, "/rooms", new).await;
    assert_eq!(entry["server"], node.api(""));
    assert_eq!(a.until("joined").await["state"], json!({"level": 3, "by": "ANA"}));
    let body = json!({"room": entry["room"]["id"]});
    let (st, v) = main.play(Method::POST, &format!("{p}/rooms/join"), &grumpy, body).await;
    assert_eq!((st, code(&v)), (400, "too_grumpy"));
    // When it ends, it saves in the main's database, and its log arrives too.
    a.data(&[15, 0, 0, 0]).await;
    assert_eq!(a.closed().await, "room_closed");
    within(8, async || {
        let path = format!("/projects/{p}/storage?collection=results");
        let (_, v) = main.console(Method::GET, &path, Value::Null).await;
        v["objects"][0]["value"] == json!({"joined": 1})
    })
    .await;
    within(8, async || {
        let path = format!("/projects/{p}/scripts/logs");
        main.console(Method::GET, &path, Value::Null).await.1.to_string().contains("the end")
    })
    .await;
}

#[tokio::test]
async fn matchmaking_joins_players_on_a_good_server() {
    let (main, node) = tokio::join!(Machine::on(), Machine::on());
    let id = main.add("node", &node, 100).await;
    let (p, _) = main.project().await;
    let mut tokens = Vec::new();
    for name in ["ana", "leo", "noor"] {
        tokens.push(main.player(&p, name).await);
    }
    let wanted = |mode: &str| {
        json!({"min_players": 2, "max_players": 2, "same": {"mode": mode},
               "pings": {id.to_string(): 10, Uuid::nil().to_string(): 200}})
    };
    let find = async |token: &str, wanted: Value| {
        let (st, v) = main.play(Method::POST, &format!("{p}/matchmaking"), token, wanted).await;
        assert_eq!(st, 201, "{v}");
        let path = format!("{p}/matchmaking/{}", text(&v["id"]));
        main.play(Method::GET, &path, token, Value::Null).await
    };
    let alone = tokio::time::timeout(Duration::from_secs(3), find(&tokens[2], wanted("race")));
    let (a, b, c) =
        tokio::join!(find(&tokens[0], wanted("duel")), find(&tokens[1], wanted("duel")), alone);
    assert!(c.is_err(), "nobody else wants a race");
    let (a, b) = (&a.1["matched"], &b.1["matched"]);
    assert_eq!((&a["room"]["id"], &a["server"]), (&b["room"]["id"], &json!(node.api(""))));
    let (mut one, mut two) = (main.open(&p, a).await, main.open(&p, b).await);
    one.until("joined").await;
    two.until("joined").await;
    let (st, _) = main
        .play(
            Method::POST,
            &format!("{p}/matchmaking"),
            &tokens[0],
            json!({"min_players": 1, "max_players": 2}),
        )
        .await;
    assert_eq!(st, 400);
    let (st, _) =
        main.play(Method::DELETE, &format!("{p}/matchmaking"), &tokens[2], Value::Null).await;
    assert_eq!(st, 204);
}

#[tokio::test]
async fn linking_needs_the_right_key_once() {
    let (main, node, other) = tokio::join!(Machine::on(), Machine::on(), Machine::on());
    let key = text(&node.cluster().await["key"]);
    let add = async |m: &Machine, key: &str| {
        m.console(Method::POST, "/cluster/servers", node.form("node", 10, key)).await
    };
    let wrong = text(&other.cluster().await["key"]);
    assert_eq!(add(&main, &wrong).await.0, 503, "the address belongs to another server");
    let mut forged = key.clone();
    forged.replace_range(key.len() - 6..key.len() - 1, "AAAAA");
    assert_eq!(code(&add(&main, &forged).await.1), "invalid_node_key");
    assert_eq!(code(&add(&node, &key).await.1), "invalid_node_key");
    assert_eq!(add(&main, &key).await.0, 201);
    within(20, async || main.server("node").await["up"] == true).await;
    // Someone who saw the old key cannot steal the server.
    assert!(add(&other, &key).await.0 >= 400);
    // Projects, keys and players of the main are not on the node, and tickets are not forged.
    let (p, _) = main.project().await;
    let mut s = Socket::open(&node.api(""), &p, json!({"type": "join", "ticket": "x"})).await;
    assert_eq!(s.closed().await, "invalid_ticket");
    // A main with servers of its own cannot become a node.
    let key = text(&main.cluster().await["key"]);
    let form = main.form("main", 10, &key);
    let (st, v) = other.console(Method::POST, "/cluster/servers", form).await;
    assert_eq!((st, code(&v)), (409, "has_servers"));
    let leave = json!({"password": "wrong-password"});
    assert_eq!(node.console(Method::POST, "/cluster/leave", leave).await.0, 403);
}

/// Prepares a main with a standby that has a full copy, and optionally a third server.
async fn with_standby(others: usize) -> (Machine, Machine, Vec<Machine>, String) {
    let (main, standby) = tokio::join!(Machine::on(), Machine::on());
    let id = main.add("standby", &standby, 100).await;
    let mut nodes = Vec::new();
    for i in 0..others {
        let node = Machine::on().await;
        main.add(&format!("node{i}"), &node, 100).await;
        nodes.push(node);
    }
    let (p, _) = main.project().await;
    main.player(&p, "before").await;
    let (st, v) = main.console(Method::PUT, "/cluster/standby", json!({"server": id})).await;
    assert_eq!(st, 204, "{v}");
    within(30, async || main.server("standby").await["copy"]["ready"] == true).await;
    (main, standby, nodes, p)
}

async fn can_enter(m: &Machine, p: &str, name: &str) -> bool {
    let body = json!({"login": name, "password": PASS});
    // Nothing listens for a moment while a server changes its role.
    let r = m.http.post(m.api(&format!("/v1/{p}/auth/login"))).json(&body).send().await;
    r.is_ok_and(|r| r.status() == 200)
}

#[tokio::test]
async fn a_person_can_put_the_standby_in_charge() {
    let (mut main, mut standby, _, p) = with_standby(0).await;
    // Accounts made after the copy started arrive too, with their data.
    let token = main.player(&p, "after").await;
    let path = format!("{p}/storage/save/a");
    main.play(Method::PUT, &path, &token, json!({"value": {"level": 7}})).await;
    let promote = async |m: &Machine| {
        m.console(Method::POST, "/cluster/promote", json!({"password": PASS})).await
    };
    let (st, v) = promote(&standby).await;
    assert_eq!((st, code(&v)), (409, "main_is_alive"));
    within(10, async || main.cluster().await["behind_bytes"].as_i64().is_some_and(|b| b < 1000))
        .await;
    main.off().await;
    within(30, async || promote(&standby).await.0 == 204).await;
    within(30, async || can_enter(&standby, &p, "after").await).await;
    assert!(can_enter(&standby, &p, "before").await);
    // The session given by the old main is still good, and data can be written.
    let (_, v) = standby.play(Method::GET, &path, &token, Value::Null).await;
    assert_eq!(v["value"]["level"], 7);
    for i in 0..3 {
        let put = standby.play(Method::PUT, &path, &token, json!({"value": i})).await;
        assert_eq!(put.0, 200, "{}", put.1);
    }
    // The console opens with the main's administrator, and there is no trace of the old role.
    standby.sign_in().await;
    let c = standby.cluster().await;
    assert_eq!((&c["role"], &c["servers"]), (&json!("main"), &json!([])));

    // The old one comes back, learns that it was replaced, and stops serving for good.
    main.start().await;
    within(20, async || main.cluster().await["replaced"] == true).await;
    let (st, v) = main.play(Method::GET, &format!("{p}/auth/methods"), "", Value::Null).await;
    assert_eq!((st, code(&v)), (503, "not_main"));
    // Then it can join as a server of the new main.
    standby.add("old", &main, 100).await;
    assert_eq!(main.cluster().await["role"], "node");
}

#[tokio::test]
async fn with_three_servers_the_change_is_automatic_and_never_double() {
    let (mut main, standby, nodes, p) = with_standby(1).await;
    main.stop_hosting().await;
    let token = main.player(&p, "ana").await;
    assert_eq!(main.console(Method::PUT, "/cluster/automatic", json!({"on": true})).await.0, 204);
    within(15, async || main.cluster().await["serving"] == true).await;
    let (room, mut a) = main.enter(&p, &token, "/rooms", json!({})).await;
    assert_eq!(room["server"], nodes[0].api(""), "the standby stays free");
    a.until("joined").await;
    within(10, async || main.cluster().await["behind_bytes"].as_i64().is_some_and(|b| b < 1000))
        .await;
    sleep(Duration::from_secs(2)).await;

    main.off().await;
    let gone = Instant::now();
    within(50, async || can_enter(&standby, &p, "ana").await).await;
    println!("the standby was serving after {:.1} s", gone.elapsed().as_secs_f32());
    assert!(gone.elapsed() > Duration::from_secs(12), "too soon to be safe");
    // The match never stopped, and the new main knows about it.
    a.data(&[1, 0, 255, 255, 7]).await;
    assert_eq!(a.binary().await[4], 7);
    let mut standby = standby;
    standby.sign_in().await;
    within(15, async || {
        let (_, v) =
            standby.console(Method::GET, &format!("/projects/{p}/rooms"), Value::Null).await;
        v["online"] == 1
    })
    .await;

    // The old main never answers players again, not even at the start.
    main.start().await;
    for _ in 0..80 {
        assert!(!can_enter(&main, &p, "ana").await, "two mains at once");
        sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(main.cluster().await["replaced"], true);
}

#[tokio::test]
async fn an_automatic_main_without_the_majority_stops() {
    let (main, mut standby, mut nodes, p) = with_standby(1).await;
    main.console(Method::PUT, "/cluster/automatic", json!({"on": true})).await;
    within(15, async || can_enter(&main, &p, "before").await).await;
    // One of three missing is fine.
    nodes[0].off().await;
    sleep(Duration::from_secs(9)).await;
    assert!(can_enter(&main, &p, "before").await);
    standby.off().await;
    within(12, async || !can_enter(&main, &p, "before").await).await;
    nodes[0].start().await;
    within(15, async || can_enter(&main, &p, "before").await).await;
}
