# Coin arena

A race for coins whose rules run on the server. The page only says where the player wants to
go and what they want to buy. The script in [src/lib.rs](src/lib.rs) moves everyone, decides
who gets each coin, pays at the end and sells colors, so a modified page gains nothing.

1. Start RustMesh, create a project and turn on **Guest** in its Login tab.
2. [Install `rmesh`](../../docs/scripts.md#install-the-tool). In this folder, put the project ID
   in `rustmesh.toml` and the private key in a file called `.rustmesh-key`, and send the script:

```bash
rmesh deploy
```

3. From the root of this repository, build the client and serve the page to your own machine:

```bash
(cd clients/js && pnpm install)
python3 -m http.server 8000 --bind 127.0.0.1
```

4. Open <http://localhost:8000/examples/coin-arena/?project=YOUR_PROJECT_ID>. For a second
   player, open the same page with `127.0.0.1` instead of `localhost`.

Do not serve this folder to others with the key inside. If the server is on another machine,
add `&url=http://SERVER:7400`.
