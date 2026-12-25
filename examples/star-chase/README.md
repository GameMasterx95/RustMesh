# Star chase

A real-time game in one page: rooms, a shared code, up to eight players, scores and
reconnection. The host decides who reached the star first, and the next player takes over if
the host leaves.

1. Start RustMesh, create a project and turn on **Guest** in its Login tab.
2. From the root of this repository, build the client and serve the page to your own machine:

```bash
(cd clients/js && pnpm install)
python3 -m http.server 8000 --bind 127.0.0.1
```

3. Open <http://localhost:8000/examples/star-chase/?project=YOUR_PROJECT_ID>. For a second
   player, open the same page with `127.0.0.1` instead of `localhost`, or in a private window.

If the server is on another machine, add `&url=http://SERVER:7400`.
