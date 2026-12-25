# Changelog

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
