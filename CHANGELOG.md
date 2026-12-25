# Changelog

## 0.5.0

- Clusters: link servers with a key, and rooms go to the nearest that is not busy. Maintenance
  mode, live figures of every server, and scripts that run on any of them.
- Matchmaking, with rooms on the best server for everyone in the match.
- Standby server with a live copy of all the data. It takes over when you say so, or by itself
  with three servers.
- Clients measure the distance to servers, find matches, and move to the server in charge.
- Port 7402/udp is now open, for links between servers.
- Fixed: the log no longer repeats an error line for each refused request.

## 0.4.0

- Server scripts in Rust: functions for games to call, hooks, and rooms run by the server.
  Sandboxed, with limits on memory and time.
- `rmesh`, a tool to create, deploy and roll back scripts and to follow their log.
- Console: a Scripts tab with versions and a live log.
- Both clients can call functions and open rooms run by a script.
- Example: coin-arena, a race with its rules on the server.

## 0.3.1

- The installer turns on BBR for RustMesh when the kernel has it, and the dashboard shows it.

## 0.3.0

- Real-time rooms: public or private, with code, password, host, shared state, messages in
  JSON or bytes, and automatic reconnection. In both clients.
- The console opens on a dashboard with processor, memory, network, players online and rooms
  in real time.
- Console: live rooms in each project, where you can remove players and close rooms.
- Example: star-chase, a game for up to eight players.

## 0.2.0

- Sign in as a guest or with Google, switched on and off per project. Players can link
  several ways to one account, and the console shows which ones each player uses.
- Player profile: display name, avatar and language.
- Saved data for players and projects, with permissions, versions, search and batches.
- Console: data explorer with JSON import and export.
- Clients for JavaScript/TypeScript and Rust, an example page and an OpenAPI document.
- Fixed: the private key was refused when the backend ran on Node.

Players may now have no `email`, so check for `null` if your backend lists them.

## 0.1.0

- Projects with a public ID, optional image and a private key that can be regenerated.
- Player accounts: register, sign in with email or username, renewal, sign-out and password
  change.
- Web console in English and Spanish, with an activity log.
- Docker Compose setup and installer for Linux.
