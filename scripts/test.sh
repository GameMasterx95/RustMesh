#!/usr/bin/env bash
# Runs every check locally: formatting, lints, Rust tests, the console and the JS client.
set -euo pipefail
cd "$(dirname "$0")/.."

compose() { docker compose -f compose.test.yml "$@"; }
trap 'compose down -v >/dev/null 2>&1' EXIT
logs=$(mktemp -d)

rust() {
  cargo fmt --check
  cargo clippy --workspace --all-targets -- -D warnings
  compose up -d --wait
  cargo build --release --target wasm32-wasip2 --manifest-path tests/script/Cargo.toml
  cargo build --release --target wasm32-wasip2 --manifest-path examples/coin-arena/Cargo.toml
  cargo build --bin rustmesh
  cargo test --workspace --no-fail-fast &
  tests=$!
  # Uses the databases and the server built above.
  (cd clients/js && pnpm install --frozen-lockfile && pnpm test)
  wait $tests
}
console() {
  cd console
  pnpm install --frozen-lockfile
  pnpm check
  pnpm test
  pnpm build
}

(set -e; rust) >"$logs/rust" 2>&1 & rust_pid=$!
(set -e; console) >"$logs/console" 2>&1 & console_pid=$!

failed=0
for part in rust console; do
  pid="${part}_pid"
  if wait "${!pid}"; then
    echo "ok      $part"
    grep -E "^test result|Tests " "$logs/$part" || true
  else
    failed=1
    echo "FAILED  $part"
    cat "$logs/$part"
  fi
done
rm -r "$logs"
exit $failed
