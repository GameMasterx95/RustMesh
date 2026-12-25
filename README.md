# RustMesh

An open source game backend you host yourself, written in Rust. One server handles
player accounts for all your games, each in its own isolated project.

![The console listing three game projects](docs/images/projects.jpg)

> **Status: early development.** Accounts and projects work today. Player data, rooms,
> server scripts and clustering are next; see the [roadmap](#roadmap).

## What works now

- **Projects.** One per game, with its own players, public ID and private key.
- **Player accounts.** Register and sign in with email or username. Sessions renew
  themselves and can be closed on one device or all of them.
- **Web console** in English and Spanish: manage projects, search and block players,
  regenerate keys, and see who did what.
- **Safe defaults.** Argon2id passwords, single-use refresh tokens, limits on password
  guessing, and databases that are never exposed.

| Players of a project | What a game needs to connect |
|---|---|
| ![Player list with search and status](docs/images/players.jpg) | ![Project ID, server address and test commands](docs/images/overview.jpg) |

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

- [Player accounts API](docs/accounts.md)
- [Configuration, HTTPS and backups](docs/operations.md)
- [Security model](docs/security.md)
- [Contributing](CONTRIBUTING.md)

## Roadmap

1. **Projects and player accounts** (done)
2. Player and project data; JavaScript/TypeScript and Rust SDKs
3. Real-time rooms, with a live view in the console
4. Server scripts in Rust, sandboxed with WebAssembly
5. Clusters: many servers, matchmaking and balancing by ping and load
6. Friends, chat, groups and leaderboards
7. Script editor in the console
8. Bevy plugin, metrics, load tests and 1.0

## License

[Apache 2.0](LICENSE). You can use it in commercial games.
