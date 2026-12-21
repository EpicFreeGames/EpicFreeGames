#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
target_dir="${CARGO_TARGET_DIR:-$root/target}"
tmp="$(mktemp -d)"
database_url="postgres://postgres@localhost/postgres?host=$tmp"
app_pid=""
idp_pid=""
port="${E2E_PORT:-8300}"
internal_port="${E2E_INTERNAL_PORT:-$((port + 1))}"
idp_port="${E2E_IDP_PORT:-$((port + 2))}"

cleanup() {
  local status=$?
  trap - EXIT INT TERM
  if [[ "$status" -ne 0 ]]; then
    for log in "$tmp/idp.log" "$tmp/app.log" "$tmp/postgres.log"; do
      if [[ -s "$log" ]]; then
        echo "=== $(basename "$log") ===" >&2
        cat "$log" >&2
      fi
    done
  fi
  for pid in "$app_pid" "$idp_pid"; do
    if [[ -n "$pid" ]]; then
      kill "$pid" 2>/dev/null || true
      wait "$pid" 2>/dev/null || true
    fi
  done
  pg_ctl -D "$tmp/postgres" -m fast -w stop >/dev/null 2>&1 || true
  rm -rf "$tmp"
}

trap cleanup EXIT
trap 'exit 0' INT TERM

initdb -D "$tmp/postgres" -U postgres --auth=trust --no-locale --encoding=UTF8 >/dev/null
pg_ctl -D "$tmp/postgres" -l "$tmp/postgres.log" -o "-h '' -k '$tmp'" -w start >/dev/null

cd "$root"
cargo build --features dev-tools --bin dev_idp >"$tmp/build.log" 2>&1 || {
  cat "$tmp/build.log" >&2
  exit 1
}
topcoat asset bundle --bin epicfreegames >>"$tmp/build.log" 2>&1 || {
  cat "$tmp/build.log" >&2
  exit 1
}
nix build "$root#site" --out-link "$tmp/site" >>"$tmp/build.log" 2>&1 || {
  cat "$tmp/build.log" >&2
  exit 1
}

export DATABASE_URL="$database_url"
export PUBLIC_BIND="127.0.0.1:$port"
export INTERNAL_BIND="127.0.0.1:$internal_port"
export SCRAPER_INGEST_TOKEN=epicfreegames-e2e-development-ingest-token
export DASH_URL="http://127.0.0.1:$port"
export SITE_URL="http://localhost:$port"
export SITE_DIR="$tmp/site"
export DEV_IDP_URL="http://127.0.0.1:$idp_port"
export OAUTH_AUTHORIZE_URL="$DEV_IDP_URL/oauth2/authorize"
export OAUTH_TOKEN_URL="$DEV_IDP_URL/api/oauth2/token"
export OAUTH_USER_URL="$DEV_IDP_URL/api/users/@me"
export OAUTH_CLIENT_ID=epicfreegames-e2e
export OAUTH_CLIENT_SECRET=epicfreegames-e2e-secret
export DEV_ADMIN_DISCORD_USER_ID=100000000000000001
export ADMIN_DISCORD_USER_IDS="$DEV_ADMIN_DISCORD_USER_ID"
export SESSION_ENCRYPTION_KEY=f/HGP+VLA41YaUwW1ufnIjL2dUkt8gcgmUJLuVyY7Zg=
export VAPID_SUBJECT=mailto:admin@example.com
export VAPID_PUBLIC_KEY=BFjYQ69CfMNltBhWI-LmvSz46Fh2PRUNnQYb7AJu1Qr8CZX-wTtj2LZnz3oz40Gb7F4XCS49rIKj_Ug7WO_w_qg
export VAPID_PRIVATE_KEY=bCRQ19YZLcoCzm3R2VSeoI1od03XLVnSELYIEKpl7W0
export ALLOW_INSECURE_OAUTH=1
export ENV=notprod

"$target_dir/debug/epicfreegames" migrate >"$tmp/migrate.log" 2>&1 || {
  cat "$tmp/migrate.log" >&2
  exit 1
}
psql "$database_url" -v ON_ERROR_STOP=1 -f tests/fixtures/e2e_guilds.sql >>"$tmp/migrate.log" 2>&1

wait_http() {
  local url="$1"
  deno eval "
    const deadline = Date.now() + 20_000;
    while (Date.now() < deadline) {
      try {
        const res = await fetch(${url@Q});
        if (res.status < 500) Deno.exit(0);
      } catch {}
      await new Promise((r) => setTimeout(r, 100));
    }
    Deno.exit(1);
  "
}

HOST=127.0.0.1 PORT="$idp_port" "$target_dir/debug/dev_idp" >"$tmp/idp.log" 2>&1 &
idp_pid=$!
wait_http "http://127.0.0.1:$idp_port/oauth2/authorize"

EPICFREEGAMES_ROLES=web "$target_dir/debug/epicfreegames" >"$tmp/app.log" 2>&1 &
app_pid=$!
wait_http "http://127.0.0.1:$port/health"

wait "$app_pid"
