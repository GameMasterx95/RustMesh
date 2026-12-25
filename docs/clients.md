# Clients

Both clients keep the session, renew it when needed, and return errors with a stable `code`.
They are not on npm or crates.io yet, so install them from this repository.

## JavaScript and TypeScript

For browsers and Node 20 or later (22 for rooms). You need [pnpm](https://pnpm.io/installation) to build it.

```bash
git clone https://github.com/GameMasterx95/RustMesh.git
cd RustMesh/clients/js && pnpm install && pnpm pack
```

That creates `rustmesh-client-0.5.0.tgz`. In your game's folder:

```bash
npm install /path/to/rustmesh-client-0.5.0.tgz
```

```ts
import { RustMesh, RustMeshError } from "@rustmesh/client";

const mesh = new RustMesh({ url: "https://api.example.com", project: "prj_…" });
mesh.onSignedOut = () => showSignInScreen();

if (!(await mesh.auth.isSignedIn())) await mesh.auth.guest();

try {
  await mesh.auth.linkEmail({ email, password });
} catch (e) {
  if (e instanceof RustMeshError && e.code === "email_taken") askForAnotherEmail();
  else throw e;
}
```

| | |
|---|---|
| `mesh.auth` | `methods`, `register`, `login`, `guest`, `google`, `linkEmail`, `linkGoogle`, `linkGuest`, `unlink`, `changePassword`, `isSignedIn`, `logout` |
| `mesh.players` | `me`, `update`, `get` |
| `mesh.storage` | `get`, `set`, `delete`, `list`, `batch` |
| `mesh.data` | `get`, `list` |
| `mesh.rooms` | `create`, `join`, `list`, `match`; see [Rooms](rooms.md) and [matchmaking](cluster.md#matchmaking) |
| `mesh.rpc` | Calls a function of your [server script](scripts.md) |

The session is kept in `localStorage`. Elsewhere it lives in memory, unless you pass a
`store` with `getItem`, `setItem` and `removeItem`.

If your project limits **Allowed websites**, add the address of your game in Settings.

## Rust

```toml
[dependencies]
rustmesh-client = { git = "https://github.com/GameMasterx95/RustMesh" }
serde_json = "1"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

```rust
use rustmesh_client::RustMesh;
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), rustmesh_client::Error> {
    let mesh = RustMesh::new("https://api.example.com", "prj_…")?;
    mesh.login("ana", "her password").await?;
    mesh.set("progress", "slot1", &json!({ "level": 7 })).await?;
    Ok(())
}
```

`mesh.session()` returns the session so that you can save it, and `mesh.restore(session)`
brings it back at the next start. Save it again when the game closes, because it changes each
time it is renewed.

For real-time play, see [Rooms](rooms.md#in-rust).

`mesh.rpc::<Reply>("name", &request)` calls a function of your [server script](scripts.md).

For guests, create an id once with `new_device_id()`, keep it, and pass it to `login_guest`.

`cargo doc --open -p rustmesh-client` shows everything else. A plugin for Bevy comes later;
until then, run these calls in a Tokio runtime beside your app.

## Other languages

Generate a client from the [OpenAPI document](../crates/rustmesh-server/openapi.yaml), or call
the [accounts](accounts.md) and [saved data](storage.md) APIs directly. Rooms also need the
[WebSocket protocol](rooms.md#protocol).
