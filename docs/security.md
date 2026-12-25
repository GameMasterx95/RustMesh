# Security model

## Project ID and private key

| | Project ID (`prj_…`) | Private key (`sk_…`) |
|---|---|---|
| Where it goes | Inside the game | Your own backend or the command line |
| What it allows | Nothing, it only names the project | Full control of the project |
| If it leaks | Nothing happens | Regenerate it in Settings and stop the old one at once |

Anything shipped inside a game can be extracted by its players, so the private key must
never be there. RustMesh stores only a hash of it and cannot show it again.

## Players

- Every request carries the player's session, which is valid in one project only.
- Passwords are stored with Argon2id. Of a guest's device secret, only a hash is stored.
- Google sign-ins must carry Google's signature and one of the project's own client IDs.
- Accounts are never joined because their email matches.
- Access tokens last 15 minutes and are signed with Ed25519. Signing out, blocking a player
  or changing a password takes effect at once.
- Refresh tokens work once. Reusing one closes the session.
- Failed sign-ins are limited by address, by account and by both together. If Valkey is
  down, sign-ins stop instead of running without limits.
- Signing in never reveals whether an account exists. Registering does, because an email
  that is taken has to be refused.
- **Allowed websites** stops other sites from using your project in a browser. It is not a
  defence against programs that are not browsers.

## Saved data

- A game runs on the player's machine, so the player can change what it sends. Anything worth
  cheating for must be written by your backend; see
  [what players may change](storage.md#who-can-read-and-change-it).
- Private objects, and those hidden from players, look the same as missing ones.
- A player can keep up to 1000 objects of 256 KB each.

## Rooms

- Entering needs a signed ticket, for one player and one room, that works once in 30 seconds.
- The server writes who sent each message, and limits how much each player can send. A slow
  connection is cut before it delays the others.
- Joins are limited per player, which stops the guessing of codes and passwords.
- The host is a player's device. Do not trust it with [anything of value](rooms.md#the-host).

## Scripts

- They run in a WebAssembly sandbox with no files, network or environment, and reach the data
  of their own project only.
- Memory and time are limited, and they use threads of their own: one that hangs or crashes
  does not stop other scripts, projects or the server.
- What goes wrong is written in the project's log. Players only see `script_error`.
- Whoever has the private key can deploy code that runs on your server, inside those limits.

## Clusters

- Servers know each other by their certificates, exchanged when linking with a key that works
  once. The link is encrypted (QUIC with TLS 1.3), and the database is never open to the
  network: the standby's copy travels inside the link.
- A node can read and change the data of your projects, because its scripts need to. Link only
  machines that you control.
- The standby has all your data and the key that signs sessions. Protect it like the main one.

## Server

- The console has its own port, so you can keep it off the internet.
- PostgreSQL and Valkey publish no ports.
- The container runs without root, without capabilities and on a read-only filesystem.
- The initial password is public, so it only opens the page that replaces it, and the
  console accepts local connections only until you decide otherwise.
