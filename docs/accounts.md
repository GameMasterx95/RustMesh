# Player accounts API

Base address: `http://YOUR_SERVER:7400/v1/PROJECT_ID`. Bodies and replies are JSON.

## From the game

| Method and path | Body | Reply |
|---|---|---|
| `POST /auth/register` | `email`, `password`, `username` (optional) | `201`, session |
| `POST /auth/login` | `login` (email or username), `password` | session |
| `POST /auth/refresh` | `refresh_token` | new session |
| `POST /auth/logout` | `everywhere` (optional, default `false`) | `204` |
| `POST /auth/password` | `current_password`, `new_password` | `204` |
| `GET /me` | | player |

The last three need the header `Authorization: Bearer ACCESS_TOKEN`. `logout` needs a body
even when it is empty: `{}`.

A session looks like this:

```json
{
  "player": {
    "id": "019b5f0c-7d1e-7c53-a3f5-0f2f6c1f3a11",
    "email": "ana@example.com",
    "username": "ana",
    "disabled": false,
    "created_at": "2026-12-24T21:00:00Z",
    "last_login_at": "2026-12-24T21:00:00Z"
  },
  "access_token": "eyJ…",
  "refresh_token": "rt_…",
  "expires_in": 900
}
```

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
| `GET /server/players?search=&limit=&before=` | | `players`, `next` |
| `POST /server/players` | `email`, `password`, `username` (optional) | `201`, player |
| `GET /server/players/ID` | | player |
| `PATCH /server/players/ID` | `disabled` | player |
| `PUT /server/players/ID/password` | `password` | `204` |
| `DELETE /server/players/ID` | | `deleted` |

Lists are newest first, up to 100 at a time. To get the next page, pass `next` as `before`.
Blocking a player or setting a password signs them out at once.

## Errors

```json
{ "error": { "code": "email_taken", "message": "that email already has an account" } }
```

Match on `code`; the message may change.

| Status | Codes |
|---|---|
| 400 | `invalid_request`, `invalid_email`, `invalid_username`, `invalid_password` |
| 401 | `invalid_credentials`, `invalid_token`, `token_reused`, `not_signed_in`, `invalid_key` |
| 403 | `account_disabled`, `registration_closed`, `wrong_password`, `origin_not_allowed`, `private_key_in_browser` |
| 404 | `not_found` |
| 409 | `email_taken`, `username_taken` |
| 429 | `rate_limited`; the `Retry-After` header says how many seconds to wait |
