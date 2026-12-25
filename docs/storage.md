# Saved data

Data is JSON, filed by **collection** and **key**, with no tables to define. An object belongs
to a player (progress, settings, inventory) or to the project (shop, levels, events).

```ts
await mesh.storage.set("progress", "slot1", { level: 7 });
await mesh.storage.get("progress", "slot1"); // the player's own
await mesh.data.get("shop", "sword");        // the project's
```

## Who can read and change it

| Permission | Player's data | Project's data |
|---|---|---|
| `read: "owner"` | Only the player. The default | |
| `read: "public"` | Every player of the project | Every player |
| `read: "server"` | Hidden from players, even the owner | Hidden. The default |
| `write: "owner"` | The player | |
| `write: "server"` | Only your backend and the console | Always |

Your **backend** means anything using the private key, and your [server script](scripts.md),
which is the easiest way.

A game runs on the player's machine, so the player can send whatever they like. Let your
backend write coins, purchases and prizes:

- What your backend writes becomes `write: "server"` unless you say otherwise, even if the
  player had created the object.
- Players can never write in collections that start with `server_`. Use one for data your
  backend must trust. In any other, check that `write` is `"server"` before trusting it.

## Two devices at once

Every change gives the object a new `version`. Send the one you read, and the write is refused
with `version_conflict` if someone changed the object meanwhile:

```ts
const slot = await mesh.storage.get("progress", "slot1");
await mesh.storage.set("progress", "slot1", newValue, { ifVersion: slot.version });
```

`ifVersion: 0` means "only if it does not exist". Without it, the last write wins.

## Several changes together

A batch of up to 100 operations is applied completely or not at all:

```ts
await mesh.storage.batch([
  { op: "set", collection: "bag", key: "sword", value: { damage: 5 } },
  { op: "delete", collection: "chest", key: "sword" },
]);
```

## Search

`where` keeps the objects whose value contains all of the JSON you give. It matches equal
values; it cannot compare with "greater than".

```ts
await mesh.storage.list({ collection: "maps", where: { stars: 3, tags: ["snow"] } });
await mesh.storage.list({ owner: "*", collection: "maps" }); // public ones of all players
```

Lists start with the most recently changed. To get the next page, pass `next` as `before`.

## HTTP API

Under `/v1/PROJECT_ID`, with `Authorization: Bearer ACCESS_TOKEN`:

| Method and path | Body or query |
|---|---|
| `GET /storage` | `owner`, `collection`, `key`, `where`, `before`, `limit` |
| `GET /storage/COLLECTION/KEY` | `owner` |
| `PUT /storage/COLLECTION/KEY` | `value`, `read`, `if_version` |
| `DELETE /storage/COLLECTION/KEY` | `if_version` |
| `POST /storage/batch` | `operations` |
| `GET /data`, `GET /data/COLLECTION/KEY` | Like `/storage`, without `owner` |

### From your own backend

With `Authorization: Bearer sk_…`:

```bash
curl http://localhost:7400/v1/PROJECT_ID/server/storage/batch \
  -H 'authorization: Bearer sk_…' -H 'content-type: application/json' \
  -d '{"operations": [
        {"op": "set", "collection": "shop", "key": "sword",
         "value": {"price": 120}, "read": "public"},
        {"op": "set", "collection": "server_wallet", "key": "coins",
         "value": 50, "owner": "PLAYER_ID"}
      ]}'
```

Without `owner`, the operation is about the project's data. `GET /server/storage` lists it, or
a player's with `?owner=PLAYER_ID`, or everyone's with `?owner=*`.

### Errors

| Status | Codes |
|---|---|
| 400 | `invalid_name`, `invalid_value`, `value_too_large`, `invalid_batch`, `invalid_permission` |
| 403 | `read_only`, `not_owner`, `not_allowed`, `storage_full` |
| 404 | `not_found`, also when the player may not see the object |
| 409 | `version_conflict` |

## Limits

- 256 KB per value and 2 MB per request.
- 1000 objects per player. What your backend writes is not limited, but it counts.
- Collections and keys have 1 to 128 letters, digits or `_ - . :`.

## In the console

The **Data** tab shows the project's data. To see a player's, choose **View data** in the
player's menu. **Export** saves what the filters show as JSON, and **Import** brings such a file
into any project or player. An import is sent in parts, so if one fails, the parts before it stay.
