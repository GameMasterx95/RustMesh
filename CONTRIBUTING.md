# Contributing

You need Linux, Docker, stable Rust with `rustup target add wasm32-wasip2`, Node 24 and pnpm. Everything is built and tested on
your machine; there is no hosted CI.

```bash
./scripts/test.sh
```

It checks formatting and lints, runs the Rust tests against real PostgreSQL and Valkey in
temporary containers, tests the JavaScript client against a real server, and tests and
builds the console. Run it before a pull request.

## Working on it

```bash
docker compose -f compose.test.yml up -d --wait
DATABASE_URL=postgres://postgres:test@127.0.0.1:55432/postgres \
VALKEY_URL=redis://127.0.0.1:56379 cargo run -- serve
```

In another terminal, `cd console && pnpm install && pnpm dev` serves the console with live
reload.

## Layout

| Path | Contents |
|---|---|
| `crates/rustmesh-core` | Projects, players, sessions and limits. No HTTP |
| `crates/rustmesh-realtime` | Rooms, in memory and without sockets |
| `crates/rustmesh-cluster` | Links between servers, balancing and matchmaking |
| `crates/rustmesh-runtime` | The sandbox that runs scripts |
| `crates/rustmesh-sdk`, `-sdk-macros` | What scripts are written with. `wit/script.wit` is the border between both |
| `crates/rustmesh-cli` | `rmesh` |
| `tests/script` | A script that tries everything, also what it must not be able to do |
| `crates/rustmesh-server` | The `rustmesh` program: game API, console API, startup |
| `clients/js`, `clients/rust` | Clients that games use |
| `examples` | Small programs that show how to use them |
| `console` | Web console |
| `migrations` | Database schema. Never edit one that was released; add another |

## Rules

- Code, comments, commits and docs are in English. Console texts need English and Spanish.
- Every query on project data takes a `ProjectId`, and new data needs a test showing that
  one project cannot reach another's.
- A new route also goes in `crates/rustmesh-server/openapi.yaml`; a test compares them.
- Say what you tested in the pull request.
