# Server scripts

A script is your own Rust code running inside RustMesh. Players cannot see it or change it, so
it is the place for prizes, purchases, and the rules of a match. Each project has its own, and
deploying a new version does not restart anything.

```rust
use rustmesh_sdk::prelude::*;

rustmesh_sdk::script!();

#[rpc]
fn open_chest(ctx: &Ctx, chest: String) -> Result<u32> {
    let me = Owner::Player(&ctx.player()?.id);
    // Version 0 means "only if it does not exist", so each chest opens once.
    let open = storage::Op::set(me, "server_chests", &chest, &true)?.if_version(0);
    match storage::batch([open]) {
        Err(e) if e.code == "version_conflict" => bail!("already_open", "you opened it before"),
        other => other?,
    }
    storage::update(me, "server_wallet", "coins", |coins: &mut u32| {
        *coins += 50;
        Ok(())
    })
}
```

```ts
const coins = await mesh.rpc<number>("open_chest", "cellar");
```

## Install the tool

You need [Rust](https://rustup.rs) on your own computer, not on the server.

```bash
cargo install --git https://github.com/GameMasterx95/RustMesh rustmesh-cli
rustup target add wasm32-wasip2
```

## First script

```bash
rmesh new my-script
cd my-script
```

1. Put the project ID and the address of your server in `rustmesh.toml`.
2. Save the project's private key in a file called `.rustmesh-key`. Git ignores it. In
   automated deploys, use the `RUSTMESH_KEY` variable instead.
3. Send it:

```bash
rmesh deploy --note "First version"
```

| Command | |
|---|---|
| `rmesh build` | Compiles without sending |
| `rmesh deploy --logs` | Sends, and then shows the log live |
| `rmesh logs -f` | The log, live |
| `rmesh versions` | The last 20 versions |
| `rmesh rollback` | Back to the previous one, or `rmesh rollback 7` |
| `rmesh off` | Stops running the script |

The project's **Scripts** tab in the console shows the same, and accepts a compiled `.wasm`.

## Functions

`#[rpc]` lets games call a function. It takes the caller and any type that `serde` can read,
and returns any it can write.

- `ctx.player()?` is who is calling, already verified. Never take a player's id from the
  request to decide who they are.
- `ctx.require_backend()?` refuses games. Your own backend calls functions at
  `POST /v1/PROJECT_ID/server/rpc/NAME` with the private key.
- `bail!("code", "message")` refuses, and the game gets both in the error. Codes use lowercase
  letters, digits and underscores.

## Hooks

`#[hook]` runs a function at a moment of the server's work. Its name says which:

| Name | Runs | Can |
|---|---|---|
| `before_register(ctx, event: &mut BeforeRegister)` | Before creating an account | Refuse it. Change the username of an email account |
| `after_login(ctx, event: &mut AfterLogin)` | After signing in or registering | Prepare a new player's data |
| `before_save(ctx, event: &mut BeforeSave)` | Before a player saves data | Change values or refuse |

If a `before_` hook fails, the action is refused. If `after_login` fails, the player enters
anyway and the failure goes to the log. In `before_register` there is no player yet. Hooks do
not run for what your backend or the console does.

## Saved data

`storage` reads and writes [saved data](storage.md) with the server's permissions.

- What a script writes, players cannot change, unless you ask for `Write::Owner`.
- Use collections that start with `server_` for anything of value: players can never write
  there, not even before your script does.
- To add or subtract, use `storage::update`. It tries again if two calls meet, so nobody
  spends the same coin twice. Do not `get` and then `set`.

## Rooms with rules

In a normal [room](rooms.md) one of the players is the host, and could cheat. A room run by a
script has no host. Players' messages go to the script and nowhere else, and the script tells
everyone what happened.

```rust
struct Duel { score: BTreeMap<u16, u32> }

#[room("duel", tick_rate = 20)]
impl Room for Duel {
    fn create(_ctx: &RoomCtx, _options: &RoomOptions) -> Result<Self> {
        Ok(Self { score: BTreeMap::new() })
    }
    fn on_message(&mut self, ctx: &RoomCtx, from: &RoomPlayer, op: u16, _data: &[u8]) {
        if op == 1 {
            *self.score.entry(from.slot).or_default() += 1;
            ctx.broadcast(2, &self.score);
        }
    }
    fn on_tick(&mut self, _ctx: &RoomCtx, _seconds: f32) {}
}
```

```ts
const room = await mesh.rooms.create({ kind: "duel", params: { level: 3 } });
room.on("message", (m) => {
  if (m.from === 0) show(m.json()); // 0 is the script
});
room.send(1);
```

| Method | When |
|---|---|
| `create` | A player asks for the room. `options.params` comes from their game: check it |
| `on_admit` | Someone wants in. An error refuses them |
| `on_join`, `on_leave` | |
| `on_connection` | A player lost the connection or came back |
| `on_message` | A player sent something. Check it: a modified game can send anything |
| `on_tick` | `tick_rate` times per second, 0 to 60. Multiply speeds by `seconds` |
| `on_end` | The room is over |

The room remembers everything in its fields while it lasts. Saving or reading data pauses it
for a moment, so do it when players come and go, not on every tick.

A room keeps the version it started with. New rooms use the new one.

[examples/coin-arena](../examples/coin-arena) is a complete game with a race, a wallet and a shop.

## Limits

| | |
|---|---|
| Compiled script | 16 MB |
| Memory | 64 MB for each call and each room |
| Time | 5 seconds for each function or hook, 2 for each thing that happens in a room |
| Calls | 600 per minute and player, 64 at once per project |
| Reply | 1 MB |
| Rooms run by scripts | 1000 at once per server |

A function that goes over, or panics, ends with `script_error`, and the reason goes to the log
and not to the player. A room that does closes with `script_error`. Nothing else is affected.

Scripts have no files, network or environment variables. Every call starts with fresh memory:
`static` variables do not last, so keep things in `storage`.

The log keeps the last 1000 lines in memory. Do not write passwords or personal data in it.
