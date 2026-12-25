# Running RustMesh

## Configuration

Settings go in `.env`, next to `compose.yml`. After a change, run `docker compose up -d`.

| Variable | Default | Meaning |
|---|---|---|
| `RUSTMESH_ADMIN_USER`, `RUSTMESH_ADMIN_PASSWORD` | `admin`, `rustmesh` | First administrator. Ignored once it exists |
| `POSTGRES_PASSWORD` | `rustmesh` | Set it before the first start |
| `RUSTMESH_PUBLIC_URL` | | Address shown to you in the console for your games |
| `RUSTMESH_API_BIND`, `RUSTMESH_API_PORT` | `0.0.0.0`, `7400` | Where games connect |
| `RUSTMESH_CLUSTER_BIND`, `RUSTMESH_CLUSTER_PORT` | `0.0.0.0`, `7402` | Where other servers of a [cluster](cluster.md) connect, over UDP |
| `RUSTMESH_CONSOLE_BIND`, `RUSTMESH_CONSOLE_PORT` | `127.0.0.1`, `7401` | Where you connect |
| `RUSTMESH_TCP_CONGESTION` | `cubic` | `bbr` where the kernel has it; see [BBR](#bbr) |
| `RUSTMESH_TRUST_PROXY` | `false` | Read client addresses from `X-Forwarded-For` |

## HTTPS

Do not send passwords over the internet without HTTPS. Put a reverse proxy in front. With
[Caddy](https://caddyserver.com) on the same machine, this is the whole configuration, and
certificates are automatic:

```
api.example.com {
    reverse_proxy 127.0.0.1:7400
}
console.example.com {
    reverse_proxy 127.0.0.1:7401
}
```

Caddy passes WebSockets, which rooms use, without further settings. In nginx, add the
`Upgrade` and `Connection` headers for `/v1/`.

Then set these, so that nobody can go around the proxy:

```
RUSTMESH_API_BIND=127.0.0.1
RUSTMESH_CONSOLE_BIND=127.0.0.1
RUSTMESH_TRUST_PROXY=true
RUSTMESH_PUBLIC_URL=https://api.example.com
```

`RUSTMESH_TRUST_PROXY=true` without a proxy lets anyone fake their address and avoid the
limits on password guessing.

## BBR

BBR is Google's way of pacing what a server sends. It can help players who are far away or on
connections that lose packets, and mostly with larger transfers; it does not lower the ping
itself. `./install.sh` turns it on when your kernel has it, for RustMesh only, without touching
the rest of the machine. The dashboard shows which one is in use.

If you installed without the script, add `RUSTMESH_TCP_CONGESTION=bbr` to `.env` and run
`docker compose up -d`. If the container then refuses to start, your kernel lacks BBR: go back
to `cubic`.

Behind a reverse proxy, the proxy is what talks to players, so BBR has to be on there. For a
proxy installed on the machine itself, turn it on for the whole system:

```bash
echo tcp_bbr | sudo tee /etc/modules-load.d/bbr.conf
echo net.ipv4.tcp_congestion_control=bbr | sudo tee /etc/sysctl.d/99-bbr.conf
sudo modprobe tcp_bbr && sudo sysctl --system
```

## Reaching the console privately

If you leave the console on `127.0.0.1`, open it from your computer through SSH and visit
<http://localhost:7401>:

```bash
ssh -L 7401:localhost:7401 you@your-server
```

## Forgotten console password

```bash
docker compose exec rustmesh rustmesh reset-admin
```

It prints a new password and closes every console session.

## Backups

Projects, players and saved data live in PostgreSQL:

```bash
docker compose exec -T postgres pg_dump -U rustmesh -Fc rustmesh > rustmesh.dump
```

To restore into a new install:

```bash
docker compose stop rustmesh
docker compose exec -T postgres pg_restore -U rustmesh -d rustmesh --clean --if-exists < rustmesh.dump
docker compose start rustmesh
```

After a standby server has taken over, its data is in a database called `rustmesh_copy_…`
instead of `rustmesh`; `docker compose exec postgres psql -U rustmesh -l` shows its name.

Keep a copy of `.env` too. The `data` volume holds the key that signs sessions and the server's
identity in a cluster. If it is lost, access tokens stop working and games get new ones with
their refresh token, and other servers have to be linked again.

## Updating

Updating ends the matches in progress, because rooms live in memory. Make a backup, then:

```bash
git pull
./install.sh
```

## Dashboard

The console opens on it. Figures refresh every two seconds and cover the last five minutes.
They are kept in memory, so they start again with the server.

- **Processor** and **Memory** are those of the whole machine, with RustMesh's part beside them.
- **Network** is RustMesh's own traffic with the outside, without the private network to its
  databases. If you run RustMesh without Docker, it is the traffic of the whole machine.
- **Disk** is the one that holds RustMesh's data volume.

## Health

`GET http://localhost:7400/health` returns `200` when the server and both databases work,
and `503` otherwise. In a cluster, `serving` is true on the server in charge.
