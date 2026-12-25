# Rooms

A room is where players play together, in real time. The server passes messages between them,
remembers who is inside, and keeps the place of anyone who loses the connection.

```ts
const room = await mesh.rooms.create({ name: "Duel", max_players: 2, metadata: { map: "ice" } });
console.log("Tell your friend:", room.info.code);

room.on("join", (player) => console.log(`${player.name} is here`));
room.on("message", (m) => console.log(m.from, m.op, m.json()));
room.send(1, { x: 10, y: 20 });
```

```ts
const room = await mesh.rooms.join({ code: "FK2CK9" }); // or join(id)
const open = await mesh.rooms.list({ where: { map: "ice" } });
```

[examples/star-chase](../examples/star-chase) is a complete game for up to eight players.

## Options of a new room

| Option | Default | |
|---|---|---|
| `name` | | Up to 60 characters |
| `max_players` | 8 | 1 to 100 |
| `private` | `false` | Not listed: players need the code |
| `password` | | Asked for besides the code |
| `metadata` | `{}` | Up to 4 KB, shown in the list and searchable |
| `reconnect_seconds` | 30 | How long a lost player keeps their place, 0 to 300 |
| `kind`, `params` | | A [room run by your script](scripts.md#rooms-with-rules), and what to tell it |

A room disappears when the last player leaves.

## Messages

`send(op, data, to)` takes a number you choose for each kind of message, the data, and who
gets it: `"others"` (the default), `"all"`, or a player's `slot`. Bytes are sent as they are,
which suits positions; anything else goes as JSON. The server adds who sent it, so nobody can
pretend to be another player.

The connection is a WebSocket: messages arrive complete and in order. Each player may send
about 120 messages and 512 KB per second, with short bursts of twice that, and up to 64 KB per
message. Whoever goes over is taken out of the room with `rate_limited`.

## The host

The creator is the host. If the host leaves, the player who has been there longest takes over
and everyone gets a `host` event. Only the host can:

- `setState(changes)`: change the state that everyone shares, up to 64 KB. Newcomers get it on
  entering, so it is the place for scores, the round or the map.
- `update({ name, open, metadata })`: `open: false` stops new players, for example once the
  match starts.
- `kick(slot)`: take a player out, who cannot come back to that room.

**The host is a player's device, and it can cheat.** That is fine among friends. Do not hand
out prizes based on what a host says. When that matters, let
[your script run the room](scripts.md#rooms-with-rules).

## Losing the connection

The client notices, tries again on its own, and comes back to the same slot:

| Event | Meaning |
|---|---|
| `player` | For the others: `connected` became `false` or `true` |
| `reconnecting` | For the one who lost it |
| `reconnected` | Back. `players` and `state` are current |
| `close` | It is over: `lost`, `kicked`, `room_closed`, `replaced`, `signed_out`, `rate_limited`, `script_error`, `server_restart` or `left` |

Messages sent while a player was away do not reach them. Keep what matters in the state, or
send it again on `reconnected`.

A player has one place per room. Entering again from another tab moves them there, and the old
tab gets `replaced`. Reloading a web page starts over: join again, and the place is still yours.

Rooms live in memory. Restarting the server ends them.

To have players find each other, see [matchmaking](cluster.md#matchmaking).

## In Rust

```rust
let mut room = mesh.create_room(&NewRoom { max_players: 2, ..Default::default() }).await?;
room.send(1, Target::Others, b"hello");
while let Some(event) = room.next().await {
    match event {
        Event::Message { from, op, data } => println!("{from} sent {op}: {data:?}"),
        Event::Closed(why) => println!("over: {why}"),
        _ => {}
    }
}
```

In a game loop, call `room.try_next()` every frame until it returns `None`. Dropping the room
leaves it.

## In the console and from your backend

The project's **Rooms** tab shows every room live, with its players, and lets you remove a
player or close the room. With the private key, `GET /server/rooms` returns the same list and
`DELETE /server/rooms/ID` closes one.

Blocking a player, or signing them out, also takes them out of their rooms.

## Protocol

For writing a client in another language.

1. `POST /rooms` or `POST /rooms/join` returns a `ticket` that works once within 30 seconds.
2. Open a WebSocket at `/v1/PROJECT_ID/rooms/socket` and send `{"type":"join","ticket":"…"}`.
3. The first reply is `joined`, with `you` (your slot), `resume_token`, `room`, `players` and
   `state`.

**Binary frames** carry players' messages. All numbers are little-endian:

| Bytes | To the server | From the server |
|---|---|---|
| 0–1 | `op` | `op` |
| 2–3 | Target: `0` others, `65535` all, or a slot | Slot of the sender, or `0` for the script |
| 4… | Data | Data |

**Text frames** are JSON:

| To the server | |
|---|---|
| `{"type":"update","name","open","metadata","state"}` | Host only, all fields optional |
| `{"type":"kick","slot"}` | Host only |
| `{"type":"ping","t"}` | Answered with `{"type":"pong","t"}` |
| `{"type":"leave"}` | Leave for good |

| From the server | |
|---|---|
| `{"type":"player","player"}` | Someone entered, was lost or came back |
| `{"type":"player_left","slot","reason"}` | |
| `{"type":"host","slot"}` | |
| `{"type":"state","changes"}` | `null` removes a key |
| `{"type":"room","room"}` | Name, metadata or `open` changed |
| `{"type":"error","code","message"}` | Your last message was refused |

To come back after losing the connection, open a new socket and send
`{"type":"resume","room":"ROOM_ID","token":"RESUME_TOKEN"}`. The reply is `resumed`.

Close codes from 4000 up, and 1012 (restart), are final and carry the reason. After any other,
try to resume until `reconnect_seconds` have passed.

### Errors

| Status | Codes |
|---|---|
| 400 | `invalid_max_players`, `invalid_name`, `metadata_too_large`, `invalid_request` |
| 403 | `wrong_room_password`, `room_not_open`, `kicked` |
| 404 | `not_found` |
| 409 | `room_full` |
| 429 | `rate_limited`: 20 new rooms or 30 joins per minute |

On the socket: `invalid_ticket`, `not_host`, `invalid_message`, `state_too_large`.
