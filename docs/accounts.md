# Player accounts

The [clients](clients.md) do all of this for you. This page is for calling the API directly.

Base address: `http://YOUR_SERVER:7400/v1/PROJECT_ID`. Bodies and replies are JSON.

## From the game

| Method and path | Body | Reply |
|---|---|---|
| `GET /auth/methods` | | ways to sign in that are on |
| `POST /auth/register` | `email`, `password`, `username` (optional) | `201`, session |
| `POST /auth/login` | `login` (email or username), `password` | session |
| `POST /auth/guest` | `device_id` | session |
| `POST /auth/google` | `id_token` | session |
| `POST /auth/refresh` | `refresh_token` | new session |

These need the header `Authorization: Bearer ACCESS_TOKEN`:

| Method and path | Body | Reply |
|---|---|---|
| `POST /auth/logout` | `everywhere` (optional); send `{}` if empty | `204` |
| `POST /auth/password` | `current_password`, `new_password` | `204` |
| `POST /auth/link/email` | `email`, `password` | player |
| `POST /auth/link/google` | `id_token` | player |
| `POST /auth/link/guest` | `device_id` | player |
| `DELETE /auth/methods/METHOD` | | player |
| `GET /me` | | player |
| `PATCH /me` | `username`, `display_name`, `avatar_url`, `language`, all optional | player |
| `GET /players/ID` | | public profile |

A session looks like this:

```json
{
  "player": {
    "id": "019b5f0c-7d1e-7c53-a3f5-0f2f6c1f3a11",
    "email": "ana@example.com",
    "username": "ana",
    "display_name": null,
    "avatar_url": null,
    "language": null,
    "disabled": false,
    "created_at": "2026-12-24T21:00:00Z",
    "last_login_at": "2026-12-24T21:00:00Z",
    "methods": [{ "method": "email", "label": null, "linked_at": "2026-12-24T21:00:00Z" }]
  },
  "access_token": "eyJ…",
  "refresh_token": "rt_…",
  "expires_in": 900,
  "created": true
}
```

`created` tells whether this call made the account. `email` is `null` for players who never
added one.

## Ways to sign in

Switch them on and off in the project's **Login** tab. Turning one off refuses new sign-ins
with it. Players already inside stay signed in.

### Email and password

On by default.

### Guest

The game makes a random secret of 16 to 128 characters once, keeps it on the device, and
sends it as `device_id`. Whoever has it can enter as that player, so treat it as a password:
do not use a serial number or anything others can learn.

A player who loses the device loses the account. Offer to add an email or Google account
once they have something worth keeping.

### Google

1. In [Google Cloud](https://console.cloud.google.com/apis/credentials), create an **OAuth
   client ID** for each platform of your game.
2. Paste the client IDs, one per line, in the **Login** tab and turn Google on. The client
   secret is not needed; do not paste it.
3. In the game, use Google's own sign-in for that platform to get an **ID token**, and send it
   to `/auth/google`.

The server checks Google's signature and that the token was made for one of your client IDs.
It needs to reach `www.googleapis.com`.

### Several ways for one player

`/auth/link/…` adds a way to sign in to the player who is signed in, and
`DELETE /auth/methods/…` removes one. The last one cannot be removed.

RustMesh never joins two accounts because their email is the same. Otherwise someone could
register with your address first and end up inside your account.

### Keeping the player signed in

The access token lasts 15 minutes. Before it expires, call `/auth/refresh` and replace
**both** tokens with the new ones. A session unused for 30 days ends.

Each refresh token works once. If one is used a second time, RustMesh assumes it was stolen
and closes the session, so never send two refreshes at the same time.

### Rules

- Emails and usernames are unique within a project and ignore upper and lower case.
- Usernames have 3 to 32 letters, digits, dots, dashes or underscores.
- Passwords have 8 to 256 characters. Changing one closes the player's other sessions.

## From your own backend

Send the private key: `Authorization: Bearer sk_…`. Never put it in a game. Requests that
come from a browser are refused.

| Method and path | Body | Reply |
|---|---|---|
| `GET /server/players?search=&method=&limit=&before=` | | `players`, `next` |
| `POST /server/players` | `email`, `password`, `username` (optional) | `201`, player |
| `GET /server/players/ID` | | player |
| `PATCH /server/players/ID` | `disabled` | player |
| `PUT /server/players/ID/password` | `password` | `204` |
| `DELETE /server/players/ID` | | `deleted` |

Lists are newest first, up to 100 at a time. To get the next page, pass `next` as `before`.
Blocking a player or setting a password signs them out at once. A backend can also read and
write all [saved data](storage.md#from-your-own-backend).

## Errors

The [saved data](storage.md#errors) calls add a few more.

```json
{ "error": { "code": "email_taken", "message": "that email already has an account" } }
```

Match on `code`; the message may change.

| Status | Codes |
|---|---|
| 400 | `invalid_request`, `invalid_email`, `invalid_username`, `invalid_password`, `invalid_profile`, `invalid_device_id` |
| 401 | `invalid_credentials`, `invalid_token`, `token_reused`, `not_signed_in`, `invalid_key`, `invalid_google_token` |
| 403 | `account_disabled`, `method_disabled`, `registration_closed`, `wrong_password`, `origin_not_allowed`, `private_key_in_browser` |
| 404 | `not_found` |
| 409 | `email_taken`, `username_taken`, `identity_taken`, `method_linked`, `last_method`, `no_password` |
| 429 | `rate_limited`; the `Retry-After` header says how many seconds to wait |
