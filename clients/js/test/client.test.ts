// Runs the client against a real server. Needs compose.test.yml up and a built server:
// scripts/test.sh takes care of both.
import { type ChildProcess, execFileSync, spawn } from "node:child_process";
import { mkdtempSync, readFileSync } from "node:fs";
import { createServer as createHttpServer } from "node:http";
import { type Socket, connect, createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, expect, test } from "vitest";
import { type KeyValueStore, type Room, type RoomEvents, RustMesh, RustMeshError } from "../src/index";

const root = join(import.meta.dirname, "../../..");
const PASSWORD = "a-good-password";
let server: ChildProcess;
let url: string;
let consoleUrl: string;
let cookie = "";
let project: string;
let secret: string;

const freePort = () =>
  new Promise<number>((done) => {
    const s = createServer().listen(0, "127.0.0.1", () => {
      const { port } = s.address() as { port: number };
      s.close(() => done(port));
    });
  });

async function admin(method: string, path: string, body: unknown) {
  const res = await fetch(`${consoleUrl}/api${path}`, {
    method,
    headers: { "x-rustmesh-console": "1", "content-type": "application/json", cookie },
    body: JSON.stringify(body),
  });
  if (!res.ok) throw new Error(`${path}: ${res.status} ${await res.text()}`);
  cookie = res.headers.get("set-cookie")?.split(";")[0] ?? cookie;
  return res.json();
}

beforeAll(async () => {
  const db = `js${Date.now()}`;
  const compose = ["compose", "-f", join(root, "compose.test.yml"), "exec", "-T", "postgres"];
  execFileSync("docker", [...compose, "createdb", "-U", "postgres", db]);
  const [api, web] = [await freePort(), await freePort()];
  url = `http://127.0.0.1:${api}`;
  consoleUrl = `http://127.0.0.1:${web}`;
  server = spawn(join(root, "target/debug/rustmesh"), ["serve"], {
    env: {
      DATABASE_URL: `postgres://postgres:test@127.0.0.1:55432/${db}`,
      VALKEY_URL: "redis://127.0.0.1:56379/1",
      RUSTMESH_API_ADDR: `127.0.0.1:${api}`,
      RUSTMESH_CONSOLE_ADDR: `127.0.0.1:${web}`,
      RUSTMESH_DATA_DIR: mkdtempSync(join(tmpdir(), "rustmesh-js-")),
      RUSTMESH_CLUSTER_ADDR: `127.0.0.1:${await freePort()}`,
      RUSTMESH_REPLICA_ADDR: `127.0.0.1:${await freePort()}`,
      RUSTMESH_ADMIN_PASSWORD: PASSWORD,
    },
    stdio: "inherit",
  });
  for (let i = 0; ; i++) {
    if (await fetch(`${url}/health`).then((r) => r.ok, () => false)) break;
    if (i > 100) throw new Error("the server did not start");
    await new Promise((r) => setTimeout(r, 100));
  }
  await admin("POST", "/login", { username: "admin", password: PASSWORD });
  const made = await admin("POST", "/projects", { name: "SDK" });
  project = made.project.id;
  secret = made.private_key;
  await admin("PUT", `/projects/${project}/login/guest`, { enabled: true });
}, 30_000);
afterAll(() => void server?.kill());

class Store implements KeyValueStore {
  map = new Map<string, string>();
  getItem = (k: string) => this.map.get(k) ?? null;
  setItem = (k: string, v: string) => void this.map.set(k, v);
  removeItem = (k: string) => void this.map.delete(k);
  /** Edits the saved session, to simulate time passing or a bad clock. */
  session(change: (s: { access: string; refresh: string; expires: number }) => void) {
    const key = [...this.map.keys()].find((k) => k.endsWith(".session"))!;
    const s = JSON.parse(this.map.get(key)!);
    change(s);
    this.map.set(key, JSON.stringify(s));
  }
}
const client = (store: KeyValueStore = new Store()) => new RustMesh({ url: `${url}/`, project, store });
const fails = (code: string) => expect.objectContaining({ name: "RustMeshError", code });

test("registers, saves progress and finds it from another device", async () => {
  const phone = client();
  const { player, created } = await phone.auth.register({ email: "ana@example.com", username: "ana", password: PASSWORD });
  expect([player.username, created]).toEqual(["ana", true]);
  await phone.storage.set("progress", "slot1", { level: 7, hp: 80 });

  const laptop = client();
  await laptop.auth.login({ login: "ANA", password: PASSWORD });
  const slot = await laptop.storage.get<{ level: number }>("progress", "slot1");
  expect(slot?.value.level).toBe(7);

  // Both devices save: the second one learns that it would overwrite.
  await phone.storage.set("progress", "slot1", { level: 8 }, { ifVersion: slot!.version });
  await expect(
    laptop.storage.set("progress", "slot1", { level: 1 }, { ifVersion: slot!.version }),
  ).rejects.toEqual(fails("version_conflict"));
});

test("a saved session survives a restart and renews itself once", async () => {
  const store = new Store();
  await client(store).auth.guest();
  const game = client(store);
  expect(await game.auth.isSignedIn()).toBe(true);
  store.session((s) => (s.expires = 0));
  const before = store.map.get(`rustmesh.${project}.session`);
  // Many requests at once with an expired token must cause a single renewal.
  const all = await Promise.all(Array.from({ length: 10 }, () => game.players.me()));
  expect(new Set(all.map((p) => p.id)).size).toBe(1);
  expect(store.map.get(`rustmesh.${project}.session`)).not.toBe(before);
  // The clock says it is valid, the server says it is not.
  store.session((s) => (s.access = `${s.access}x`));
  await game.players.me();
});

test("tells the game when the session is gone", async () => {
  const store = new Store();
  const game = client(store);
  await game.auth.guest();
  const other = client(store);
  await other.auth.logout({ everywhere: true });
  await expect(game.players.me()).rejects.toEqual(fails("not_signed_in"));

  await game.auth.guest();
  let told = 0;
  game.onSignedOut = () => told++;
  const copy = new Store();
  copy.map = new Map(store.map);
  await client(copy).auth.logout({ everywhere: true });
  await expect(game.players.me()).rejects.toEqual(fails("invalid_token"));
  expect([told, await game.auth.isSignedIn()]).toEqual([1, false]);
  await game.auth.logout();
});

test("the same device is the same guest, who can become a full account", async () => {
  const store = new Store();
  const game = client(store);
  const first = await game.auth.guest();
  await game.auth.logout();
  const second = await game.auth.guest();
  expect([second.player.id, second.created]).toEqual([first.player.id, false]);
  await expect(game.auth.unlink("guest")).rejects.toEqual(fails("last_method"));
  const player = await game.auth.linkEmail({ email: "guest@example.com", password: PASSWORD });
  expect(player.methods.map((m) => m.method)).toEqual(["guest", "email"]);
  const laptop = client();
  expect((await laptop.auth.login({ login: "guest@example.com", password: PASSWORD })).player.id).toBe(first.player.id);
  await laptop.players.update({ display_name: "Ana" });
  expect((await game.players.get(first.player.id)).display_name).toBe("Ana");
});

test("lists, searches, batches and reads project data", async () => {
  const game = client();
  const { player } = await game.auth.guest();
  await game.storage.batch([
    { op: "set", collection: "maps", key: "a", value: { stars: 3 }, read: "public" },
    { op: "set", collection: "maps", key: "b", value: { stars: 1 } },
  ]);
  const three = await game.storage.list<{ stars: number }>({ collection: "maps", where: { stars: 3 } });
  expect(three.objects.map((o) => o.key)).toEqual(["a"]);
  const friend = client();
  await friend.auth.guest();
  expect((await friend.storage.list({ owner: player.id })).objects).toHaveLength(1);
  expect(await friend.storage.get("maps", "b", player.id)).toBeNull();
  await game.storage.delete("maps", "a");
  expect(await game.storage.get("maps", "a")).toBeNull();

  const shop = { op: "set", collection: "shop", key: "sword", value: { price: 10 }, read: "public" };
  const res = await fetch(`${url}/v1/${project}/server/storage/batch`, {
    method: "POST",
    headers: { authorization: `Bearer ${secret}`, "content-type": "application/json" },
    body: JSON.stringify({ operations: [shop] }),
  });
  // A backend written in Node must not be mistaken for a browser.
  expect(res.status).toBe(200);
  expect((await game.data.get<{ price: number }>("shop", "sword"))?.value.price).toBe(10);
  expect((await game.data.list({ collection: "shop" })).objects).toHaveLength(1);
});

test("explains mistakes", async () => {
  await expect(client().storage.get("..", "me")).rejects.toEqual(fails("invalid_name"));
  expect(() => new RustMesh({ url, project: "sk_secret" })).toThrow(TypeError);
  await expect(client().players.me()).rejects.toEqual(fails("not_signed_in"));
  const nowhere = new RustMesh({ url: "http://127.0.0.1:9", project, store: new Store() });
  await expect(nowhere.auth.guest()).rejects.toBeInstanceOf(RustMeshError);
  expect((await client().auth.methods()).methods.map((m) => m.method)).toEqual(["email", "guest"]);
});

/** A line to the server that can be cut, like a phone going through a tunnel. */
async function tunnel() {
  const sockets = new Set<Socket>();
  let blocked = false;
  const port = Number(new URL(url).port);
  const relay = createServer((from) => {
    if (blocked) return void from.destroy();
    const to = connect(port, "127.0.0.1");
    for (const [a, b] of [[from, to], [to, from]] as const) {
      sockets.add(a);
      a.on("error", () => {}).on("close", () => b.destroy()).pipe(b);
    }
  });
  await new Promise<void>((r) => relay.listen(0, "127.0.0.1", r));
  return {
    url: `http://127.0.0.1:${(relay.address() as { port: number }).port}`,
    cut(block = false) {
      blocked = block;
      for (const s of sockets) s.destroy();
      sockets.clear();
    },
    stop: () => relay.close(),
  };
}

const once = <E extends keyof RoomEvents>(room: Room, event: E) =>
  new Promise<RoomEvents[E]>((done) => {
    const off = room.on(event, (v) => (off(), done(v)));
  });
async function guest(at = url) {
  const mesh = new RustMesh({ url: at, project, store: new Store() });
  await mesh.auth.guest();
  return mesh;
}

test("two players meet in a room and talk", async () => {
  const [ana, leo] = [await guest(), await guest()];
  await ana.players.update({ display_name: "Ana" });
  const a = await ana.rooms.create({ name: "Duel", max_players: 2, metadata: { map: "ice" } });
  expect([a.isHost, a.me.name]).toEqual([true, "Ana"]);
  expect((await leo.rooms.list({ where: { map: "ice" } })).map((r) => r.id)).toEqual([a.info.id]);
  const joined = once(a, "join");
  const l = await leo.rooms.join({ code: a.info.code.toLowerCase() });
  expect((await joined).slot).toBe(l.slot);
  expect([l.players.size, l.isHost, a.info.players]).toEqual([2, false, 2]);
  await expect((await guest()).rooms.join(a.info.id)).rejects.toEqual(fails("room_full"));

  let got = once(a, "message");
  l.send(7, { x: 1.5 });
  const m = await got;
  expect([m.op, m.from, m.json()]).toEqual([7, l.slot, { x: 1.5 }]);
  got = once(l, "message");
  a.send(8, new Float32Array([1, 2]), l.slot);
  const raw = (await got).data;
  expect([...new Float32Array(raw.slice().buffer)]).toEqual([1, 2]);

  const refused = once(l, "error");
  l.setState({ score: 1 });
  expect((await refused).code).toBe("not_host");
  const changed = once(l, "state");
  a.setState({ score: 3 });
  await changed;
  expect(l.state).toEqual({ score: 3 });

  const host = once(l, "host");
  a.leave();
  expect((await host).slot).toBe(l.slot);
  expect([l.isHost, l.players.size, a.status, a.send(1)]).toEqual([true, 1, "closed", false]);
  l.leave();
});

test("a player who loses the connection returns to the same place", async () => {
  const line = await tunnel();
  const [ana, leo] = [await guest(), await guest(line.url)];
  const a = await ana.rooms.create();
  const l = await leo.rooms.join(a.info.id);
  const slot = l.slot;
  const [away, reconnecting] = [once(a, "player"), once(l, "reconnecting")];
  line.cut(true);
  await reconnecting;
  expect((await away).connected).toBe(false);
  expect(l.send(1)).toBe(false);
  a.setState({ round: 2 });
  const [back, reconnected] = [once(a, "player"), once(l, "reconnected")];
  line.cut(false);
  await reconnected;
  expect((await back).connected).toBe(true);
  expect([l.slot, l.state.round, l.status]).toEqual([slot, 2, "connected"]);
  const got = once(a, "message");
  l.send(5, "hello");
  expect((await got).json()).toBe("hello");
  // Twice, to be sure that the way back can be used again.
  const again = once(l, "reconnected");
  line.cut(false);
  await again;
  a.leave();
  l.leave();
  line.stop();
});

test("says why a room ended", async () => {
  const [ana, leo] = [await guest(), await guest()];
  const a = await ana.rooms.create({ reconnect_seconds: 1, password: "x" });
  await expect(leo.rooms.join(a.info.id)).rejects.toEqual(fails("wrong_room_password"));
  const l = await leo.rooms.join({ room: a.info.id, password: "x" });
  let ended = once(l, "close");
  a.kick(l.slot);
  expect(await ended).toBe("kicked");
  await expect(leo.rooms.join({ room: a.info.id, password: "x" })).rejects.toEqual(fails("kicked"));
  ended = once(a, "close");
  await ana.auth.logout();
  expect(await ended).toBe("signed_out");

  const line = await tunnel();
  const alone = await (await guest(line.url)).rooms.create({ reconnect_seconds: 1 });
  ended = once(alone, "close");
  line.cut(true);
  expect(await ended).toBe("lost");
  line.stop();
});

test("calls the project's script and plays by its rules", async () => {
  const wasm = readFileSync(join(root, "tests/script/target/wasm32-wasip2/release/test_script.wasm"));
  const made = await admin("POST", "/projects", { name: "Scripted" });
  const base = `${url}/v1/${made.project.id}`;
  const headers = { authorization: `Bearer ${made.private_key}` };
  const deployed = await fetch(`${base}/server/scripts`, { method: "POST", headers, body: wasm });
  expect(deployed.status).toBe(201);
  const mesh = new RustMesh({ url, project: made.project.id, store: new Store() });
  await mesh.auth.register({ email: "ana@example.com", password: PASSWORD, username: "ana" });
  expect(await mesh.rpc<number>("buy", { price: 30 })).toBe(70);
  await expect(mesh.rpc("buy", { price: 500 })).rejects.toEqual(fails("not_enough_coins"));
  await expect(mesh.rpc("crash")).rejects.toEqual(fails("script_error"));

  const room = await mesh.rooms.create({ kind: "arena", params: { level: 2 } });
  expect([room.info.kind, room.isHost, room.state.level]).toEqual(["arena", false, 2]);
  const welcome = await once(room, "message");
  expect([welcome.from, welcome.json().welcome]).toEqual([0, "ANA"]);
  const ended = once(room, "close");
  room.send(13);
  expect(await ended).toBe("script_error");
});

test("finds an opponent, or stops looking", async () => {
  const [ana, leo, noor] = [await guest(), await guest(), await guest()];
  const wanted = (mode: string) => ({ min_players: 2, max_players: 2, same: { mode } });
  const giveUp = new AbortController();
  const alone = noor.rooms.match(wanted("race"), { signal: giveUp.signal });
  const [a, l] = await Promise.all([ana.rooms.match(wanted("duel")), leo.rooms.match(wanted("duel"))]);
  expect([a.info.id, a.info.private]).toEqual([l.info.id, true]);
  giveUp.abort();
  await expect(alone).rejects.toThrow();
  a.leave();
  l.leave();
});

test("moves to the server in charge", async () => {
  // First one that is off, then one that is not the main, then the good one.
  const notMain = createHttpServer((_, res) => {
    res.writeHead(503, { "content-type": "application/json" });
    res.end(JSON.stringify({ error: { code: "not_main", message: "ask another" } }));
  });
  await new Promise<void>((r) => notMain.listen(0, "127.0.0.1", r));
  const other = `http://127.0.0.1:${(notMain.address() as { port: number }).port}`;
  const mesh = new RustMesh({ url: ["http://127.0.0.1:9", other, url], project, store: new Store() });
  // A write is not repeated when nobody answered, because it might have arrived.
  await expect(mesh.auth.guest()).rejects.toEqual(fails("offline"));
  expect((await mesh.auth.guest()).created).toBe(true);
  expect((await mesh.players.me()).methods).toHaveLength(1);
  const reader = new RustMesh({ url: ["http://127.0.0.1:9", other, url], project, store: new Store() });
  expect((await reader.auth.methods()).registration_open).toBe(true);
  notMain.close();
});
