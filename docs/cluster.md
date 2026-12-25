# Clusters

Several servers can work as one. The **main** server has the accounts, data and console, and
decides where each room goes. The others, the **nodes**, run rooms. Games sign in on the main
one and connect straight to the server that has their room.

```
 Game ──accounts, data, matchmaking──> Main server
   │                                      │ encrypted link, 7402/udp
   └──────────the match────────> Node in Europe, node in America…
```

## Add a server

1. Install RustMesh on the other machine, as usual, with the same version.
2. Open these ports on it:

   | Port | For whom |
   |---|---|
   | 7402/udp | The main server, and the standby if you have one |
   | 7400/tcp | Players, or the port of your HTTPS proxy |

3. Copy its link key from **Cluster** in its console, or with:

```bash
docker compose exec rustmesh rustmesh node-key
```

4. In the main server's console, open **Cluster → Add server** and fill in the address, the
   address for games and the key.

The new server starts again as a node and gets rooms from then on. Projects of its own stop
answering while it is in the cluster, and come back if you remove it.

The key works once. It includes the fingerprint of the server's certificate, so nobody can pose
as it, and there is no need for a domain or certificates for the link. If your games are web
pages with HTTPS, the address for games does need HTTPS; see [HTTPS](operations.md#https).

## How a server is chosen

When a room is created, the client measures the distance to every server and sends it along.
Servers that are off, full, in maintenance, or the standby are left out. Among the rest, the
main weighs two things:

- **Near** (60%): the ping of the player who is worst off, because everyone waits for them.
- **Free** (40%): the busiest of processor, memory, and players over capacity.

You can move that balance, and stop the main from running rooms, in **Cluster → Main → Edit**.

**Maintenance** stops new rooms on a server and lets the open ones finish. Use it before
updating or turning one off.

## Matchmaking

Players who want the same game are put together in a private room on the best server for all of
them:

```ts
const room = await mesh.rooms.match({
  min_players: 2,
  max_players: 4,
  patience_seconds: 10, // with 2 or 3, how long to hope for a fourth
  same: { mode: "race", version: 3 },
  near: { rating: { value: 1240, within: 50, widen_per_second: 5 } },
});
```

- `same`: only players with exactly the same meet.
- `near`: numbers that must be close. The range can grow with the wait, and both players have
  to accept the difference.
- `kind` and `params`: a [room run by your script](scripts.md#rooms-with-rules).

To stop looking, pass `{ signal }` from an `AbortController`. In Rust, use `find_match`, and
drop the future to stop. It works with a single server too.

What a player sends in `near` comes from their game and can be a lie. If that matters, let your
script check it when the player enters the room.

## Standby server

Accounts and data live on the main server. If it fails, matches on the nodes go on, but nobody
can sign in or start new ones. A standby solves that: it keeps a copy of everything, always
up to date, and can take its place.

Choose one in **Cluster → Standby server**. It stays free of rooms, because it starts again when
it takes over. Give the clients both addresses, the main one first:

```ts
const mesh = new RustMesh({
  url: ["https://a.example.com", "https://b.example.com"],
  project: "prj_…",
});
```

In Rust, use `RustMesh::with_standby(&["https://a…", "https://b…"], "prj_…")`.

### If the main server fails

**By hand.** Make sure that the main server is off, open the standby's console, and press
**Put this server in charge**. It refuses if anyone still hears the main. Sign in with the
user of the standby: once in charge, it has the users of the old main.

**By itself.** With three servers or more, turn on **Take over by itself**. When the main has
been silent for 15 seconds and most of the servers agree, the standby takes over. In our tests,
accounts and data were back about 15 seconds after killing the main, and matches in progress
did not notice.

Two servers cannot do this safely. If they lose sight of each other, neither knows whether the
other is off or the network is cut, and both could end up in charge. For the same reason, with
this option on, a main that loses contact with most of the servers stops answering players
until it recovers it.

### When the old one comes back

It learns that it was replaced and does not answer players. Its console shows a new link key:
add it to the new main like any other server, and make it the standby if you want.

### What can be lost

The copy runs a moment behind, normally less than a second. What the main accepted in that
moment and had not sent is lost if it fails. The console shows how far behind the copy is.

If the standby is off for so long that the main has more than 4 GB of changes waiting, the copy
has to start again: press **Copy again**. That limit keeps the main's disk from filling up.

A standby does not replace [backups](operations.md#backups): deleting something by mistake
deletes it in the copy too.

## Updating a cluster

Update the standby first, then the nodes, and the main last. Turn off **Take over by itself**
meanwhile, and put each node in maintenance first if you do not want to cut matches.

## Try it on one machine

[compose.cluster.yml](../compose.cluster.yml) starts three servers on your computer:

```bash
docker compose -f compose.cluster.yml up -d --build --wait
```

Delete them, with everything in them:

```bash
docker compose -f compose.cluster.yml down -v
```

## Limits

- Rooms do not move. If a node fails, its rooms end, and players can start others.
- Scripts on a node read and save data on the main server, so far from it they take longer.
- Matches in progress go on without the main, but scripts cannot save until there is one.
