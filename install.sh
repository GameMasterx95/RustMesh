#!/usr/bin/env bash
# Installs RustMesh with random secrets. Safe to run again: it then updates and restarts.
set -euo pipefail
cd "$(dirname "$0")"

fail() { echo "error: $*" >&2; exit 1; }
[ "$(uname -s)" = Linux ] || fail "RustMesh servers run on Linux only"
command -v docker >/dev/null || fail "Docker is required: https://docs.docker.com/engine/install/"
docker compose version >/dev/null 2>&1 || fail "the Docker Compose plugin is required"
docker info >/dev/null 2>&1 || fail "cannot talk to Docker; is it running, and may $USER use it?"

secret() { head -c 256 /dev/urandom | LC_ALL=C tr -dc 'A-Za-z0-9' | head -c "$1"; }

new=0
if [ ! -f .env ]; then
  # New secrets would not open a database created with others.
  if docker volume inspect rustmesh_postgres >/dev/null 2>&1; then
    fail "there is data from an earlier install but no .env file; restore the .env first"
  fi
  new=1
  password=$(secret 20)
  (
    umask 077
    cat >.env <<EOF
RUSTMESH_ADMIN_USER=admin
RUSTMESH_ADMIN_PASSWORD=$password
POSTGRES_PASSWORD=$(secret 32)
RUSTMESH_CONSOLE_BIND=0.0.0.0
EOF
  )
fi

echo "Building and starting RustMesh. The first time takes a few minutes."
docker compose build

# BBR copes better than the default with distant players and lossy connections. The kernel
# is the host's, so a throwaway container finds out whether it has it.
if ! grep -q '^RUSTMESH_TCP_CONGESTION=' .env; then
  congestion=cubic
  if docker run --rm --sysctl net.ipv4.tcp_congestion_control=bbr --entrypoint true \
    rustmesh:local >/dev/null 2>&1; then
    congestion=bbr
  fi
  # The file may have been edited without a final line break.
  printf '\nRUSTMESH_TCP_CONGESTION=%s\n' "$congestion" >>.env
fi

docker compose up -d --wait

echo
echo "RustMesh is running."
echo "  Console   $(docker compose port rustmesh 7401 | sed 's|^0.0.0.0|http://localhost|')"
echo "  Game API  $(docker compose port rustmesh 7400 | sed 's|^0.0.0.0|http://localhost|')"
if [ "$new" = 1 ]; then
  echo "  Username  admin"
  echo "  Password  $password"
  echo
  echo "The secrets are in .env. Keep a copy: without it the database cannot be opened."
fi
