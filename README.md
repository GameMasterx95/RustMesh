# RustMesh

An open source game backend you host yourself, written in Rust. One server handles
player accounts, saved data, real-time rooms and your own server code for all your games,
each in its own isolated project.

![Dashboard with players online, rooms, processor, memory and network in real time](docs/images/dashboard.jpg)

> **Status: early development.** Accounts, saved data, rooms, server scripts, clusters and the
> JavaScript and Rust clients work today. Friends and chat are next; see the
> [roadmap](#roadmap).

## What works now

- **Projects.** One per game, with its own players, public ID and private key.
- **Player accounts.** Email and password, Google, or guest. Switch each one on or off per
  project, and let a guest add an email later without losing progress.
- **Saved data.** JSON objects for each player and for the game itself, with permissions,
  search, all-or-nothing batches, and versions so two devices never overwrite each other.
- **Real-time rooms** for up to 100 players: public or private, with a code to share, a
  password, a host, shared state, and a way back for those who lose the connection.
- **Server scripts in Rust**, sandboxed with WebAssembly: functions for your game to call,
  hooks, and rooms whose rules nobody can cheat. Deploy and roll back without a restart.
- **Clusters, free.** Link servers around the world with one key. Players go to the nearest
  one that is not busy, and a standby server takes over if the main one fails.
- **Matchmaking** by mode, rating or anything you like.
- **Clients** for JavaScript/TypeScript and Rust that keep the player signed in and in the room.
- **Web console** in English and Spanish: a live dashboard with processor, memory, network and
  players online; rooms as they happen; and your projects, players and data.
- **Safe defaults.** Argon2id passwords, single-use refresh tokens, limits on password
  guessing, and databases that are never exposed.

| Players and how they sign in | Data of the game |
|---|---|
| ![Player list showing email, Google and guest accounts](docs/images/players.jpg) | ![Shop, level and season objects as JSON](docs/images/data.jpg) |
| **Rooms, live** | **All your games** |
| ![Four rooms with their players and hosts](docs/images/rooms.jpg) | ![The console listing three game projects](docs/images/projects.jpg) |
| **Your code on the server** | **Many servers as one** |
| ![A script's functions, live log and versions](docs/images/scripts.jpg) | ![Three linked servers and the standby's copy](docs/images/cluster.jpg) |
| **Ways to sign in** | **What a game needs to connect** |
| ![Email on, Google off, guest on](docs/images/login.jpg) | ![Project ID, server address and test commands](docs/images/overview.jpg) |

## Install

You need Linux with [Docker](https://docs.docker.com/engine/install/).

```bash
git clone https://github.com/GameMasterx95/RustMesh.git
cd RustMesh
./install.sh
```

The script generates the secrets, builds the image on your machine, starts everything and
prints the console address and password. You do not need Rust or Node.

| Port | For | Open it to the internet? |
|---|---|---|
| 7400 | Games | Yes, behind HTTPS |
| 7402/udp | Other servers of your [cluster](docs/cluster.md) | Only if you have one |
| 7401 | Console | Better not; see [private access](docs/operations.md#reaching-the-console-privately) |

<details>
<summary>Without the script</summary>

```bash
docker compose up -d
```

The console listens on <http://localhost:7401> from the same machine only. Sign in as
`admin` with password `rustmesh`; you must replace that password before doing anything else.

</details>

## Register your first player

1. Open the console and create a project. Save the private key it shows.
2. Copy the project ID, which looks like `prj_…`.
3. Register a player:

```bash
curl http://localhost:7400/v1/YOUR_PROJECT_ID/auth/register \
  -H 'content-type: application/json' \
  -d '{"email": "ana@example.com", "username": "ana", "password": "change-me-123"}'
```

The reply contains the player and a session. The player now appears in the console.

## Use it in your game

```ts
import { RustMesh } from "@rustmesh/client";

const mesh = new RustMesh({ url: "http://localhost:7400", project: "prj_…" });

await mesh.auth.register({ email, password, username: "ana" });
await mesh.storage.set("progress", "slot1", { level: 7, hp: 80 });

const slot = await mesh.storage.get("progress", "slot1");
console.log(slot?.value);
```

Play together in real time:

```ts
const room = await mesh.rooms.create({ max_players: 4 });
console.log("Join with", room.info.code);

room.on("message", (m) => moveShip(m.from, m.json()));
room.send(1, { x: 10, y: 20 });
```

Keep what matters on the server, in Rust. The game only asks:

```rust
#[rpc]
fn buy_sword(ctx: &Ctx, _: ()) -> Result<u32> {
    storage::update(Owner::Player(&ctx.player()?.id), "server_wallet", "coins", |coins: &mut u32| {
        if *coins < 120 {
            bail!("not_enough_coins", "a sword costs 120");
        }
        *coins -= 120;
        Ok(())
    })
}
```

```ts
const coinsLeft = await mesh.rpc("buy_sword");
```

[Writing scripts](docs/scripts.md) starts with `rmesh new` and `rmesh deploy`.

Saving from a Rust game:

```rust
let mesh = RustMesh::new("http://localhost:7400", "prj_…")?;
mesh.login("ana", password).await?;
mesh.set("progress", "slot1", &Progress { level: 7, hp: 80 }).await?;
```

[Installing the clients](docs/clients.md) takes a minute. To see it working, try
[coin-arena](examples/coin-arena), a race with its rules on the server,
[star-chase](examples/star-chase), a game for up to eight players, or
[cloud-save](examples/cloud-save), a save that follows you between devices.

## Everyday commands

Run them in the `RustMesh` folder.

| Command | What it does |
|---|---|
| `docker compose ps` | Shows whether everything is healthy |
| `docker compose logs -f rustmesh` | Follows the server log |
| `docker compose restart rustmesh` | Restarts the server |
| `docker compose down` | Stops everything and keeps your data |
| `docker compose up -d` | Starts again, or applies changes in `.env` |
| `git pull && ./install.sh` | Updates to the latest version |
| `docker compose exec rustmesh rustmesh reset-admin` | Gives you a new console password |

`docker compose down -v` also **erases all your data**.

## Documentation

- [Clients for JavaScript/TypeScript and Rust](docs/clients.md)
- [Player accounts and ways to sign in](docs/accounts.md)
- [Saved data](docs/storage.md)
- [Rooms](docs/rooms.md)
- [Server scripts](docs/scripts.md)
- [Clusters, matchmaking and standby server](docs/cluster.md)
- [OpenAPI document](crates/rustmesh-server/openapi.yaml), also served at `/openapi.yaml`
- [Configuration, HTTPS and backups](docs/operations.md)
- [Security model](docs/security.md)
- [Contributing](CONTRIBUTING.md)

## Roadmap

1. **Projects and player accounts** (done)
2. **Login methods, saved data, JavaScript/TypeScript and Rust clients** (done)
3. **Real-time rooms and the live dashboard** (done)
4. **Server scripts in Rust, sandboxed with WebAssembly** (done)
5. **Clusters: many servers, matchmaking, balancing and a standby** (done)
6. Friends, chat, groups and leaderboards
7. Script editor in the console
8. Bevy plugin, metrics, load tests and 1.0

## License

[Apache 2.0](LICENSE). You can use it in commercial games.
