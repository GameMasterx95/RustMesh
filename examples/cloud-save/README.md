# Cloud save

A one-button game that saves in RustMesh. Sign in on another browser and your gems are there.

1. Start RustMesh, create a project, and turn on **Guest** in its Login tab if you want it.
2. From the root of this repository, build the client and serve the page to your own machine:

```bash
(cd clients/js && pnpm install)
python3 -m http.server 8000 --bind 127.0.0.1
```

3. Open <http://localhost:8000/examples/cloud-save/?project=YOUR_PROJECT_ID>. If the server is
   on another machine, add `&url=http://SERVER:7400`.

If the project limits **Allowed websites**, add `http://localhost:8000`.
