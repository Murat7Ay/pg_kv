#!/usr/bin/env bash
# Upgrade test: pg_kv 0.1.0 -> 1.0.0 on one data directory, as an operator
# would do it (docs/MIGRATION.md):
#   1. the 0.1.0 image initializes a cluster: the extension in three
#      databases, a role with USAGE on schema kv, a wrapper function, a view
#      over kv.stats() (test/upgrade_before.sql);
#   2. the 1.0.0 image restarts on the same data directory, and
#      test/upgrade_after.sql checks the state before the update, runs
#      ALTER EXTENSION ... UPDATE (refused while the view exists, then done),
#      privileges, the missing downgrade path and a fresh install;
#   3. every updated database's catalog (functions, definitions, privileges,
#      comments, extension members) must equal the fresh install's;
#   4. the functional SQL suites and kv.verify() run on the updated database.
#
#   docker compose build pg && ./test/upgrade.sh
# The 0.1.0 image is pg_kv-baseline:$PG_MAJOR, built from the v0.1.0 tag if missing.
set -euo pipefail
export MSYS_NO_PATHCONV=1
cd "$(dirname "$0")/.."
PG_MAJOR=${PG_MAJOR:-18}
NEW=${PG_KV_IMAGE:-pg_kv:$PG_MAJOR}
FROM_REF=${UPGRADE_FROM:-v0.1.0}
OLD=${PG_KV_BASELINE_IMAGE:-pg_kv-baseline:$PG_MAJOR}
C=pgkv-upgrade
VOL=pgkv-upgrade-data
OUT=$(mktemp -d)
# Majors the previous release was built for (its Cargo.toml features).
FROM_MAJORS=${UPGRADE_FROM_MAJORS:-15 16 17 18}

step() { printf '\n== %s\n' "$*"; }
psql_in() { docker exec -i "$C" psql -U postgres -X -v ON_ERROR_STOP=1 "$@"; }
cleanup() { docker rm -f "$C" >/dev/null 2>&1 || true; docker volume rm -f "$VOL" >/dev/null 2>&1 || true; rm -rf "$OUT"; }
case " $FROM_MAJORS " in
  *" $PG_MAJOR "*) ;;
  *) step "not applicable: $FROM_REF does not support PostgreSQL $PG_MAJOR (only $FROM_MAJORS), so there is nothing to upgrade from"
     rm -rf "$OUT"; echo "upgrade test: SKIPPED"; exit 0 ;;
esac
cleanup; trap cleanup EXIT
OUT=$(mktemp -d)

if ! docker image inspect "$OLD" >/dev/null 2>&1; then
  step "building $FROM_REF as $OLD"
  git archive --format=tar "$FROM_REF" | docker build -q -t "$OLD" --build-arg "PG_MAJOR=$PG_MAJOR" - >/dev/null
fi

start() { # $1 = image, then server settings
  local image=$1; shift
  docker run -d --name "$C" -e POSTGRES_PASSWORD=postgres -e PGDATA=/var/lib/postgresql/data/pgdata \
    -v "$VOL:/var/lib/postgresql/data" -v "$PWD/test:/test:ro" "$image" postgres "$@" >/dev/null
  for _ in $(seq 1 120); do
    docker exec "$C" pg_isready -U postgres -h 127.0.0.1 >/dev/null 2>&1 && return 0
    sleep 1
  done
  echo "server did not start:"; docker logs --tail 50 "$C"; return 1
}

step "0.1.0: $OLD"
start "$OLD" -c shared_preload_libraries=pg_kv
psql_in -At -c "SELECT 'server: ' || version()"
psql_in -q -f /test/upgrade_before.sql | grep 'upgrade_before OK'
docker stop -t 30 "$C" >/dev/null && docker rm "$C" >/dev/null

step "1.0.0: $NEW on the same data directory"
# The settings of the test server (docker-compose.yml), regions included.
start "$NEW" -c shared_preload_libraries=pg_kv -c pg_kv.max_entries=200000 -c pg_kv.max_value_bytes=256 \
  -c pg_kv.max_hyperloglogs=256 -c pg_kv.max_bloom_filters=64 -c pg_kv.max_cuckoo_filters=64 \
  -c pg_kv.max_count_min_sketches=64 -c pg_kv.max_topk=64 -c pg_kv.max_bitmaps=64
psql_in -q -f /test/upgrade_after.sql | grep 'upgrade_after OK'

step "updated catalogs equal a fresh 1.0.0 install"
for db in kv_plain kv_withview kv_fresh; do
  psql_in -q -d "$db" -f /test/upgrade_catalog.sql >"$OUT/$db.txt"
done
# postgres holds the GRANT to kv_app: compare it with the fresh install given the same grant.
psql_in -q -d kv_fresh -c "GRANT USAGE ON SCHEMA kv TO kv_app"
psql_in -q -d kv_fresh -f /test/upgrade_catalog.sql >"$OUT/kv_fresh_granted.txt"
psql_in -q -d postgres -f /test/upgrade_catalog.sql >"$OUT/postgres.txt"
head -1 "$OUT/kv_fresh.txt"
echo "$(grep -c '^kv\.' "$OUT/kv_fresh.txt") functions compared"
for pair in "kv_plain kv_fresh" "kv_withview kv_fresh" "postgres kv_fresh_granted"; do
  set -- $pair
  if diff -u "$OUT/$2.txt" "$OUT/$1.txt" >"$OUT/diff"; then
    echo "$1 = fresh install"
  else
    echo "FAIL: $1 differs from a fresh install:"; cat "$OUT/diff"; exit 1
  fi
done

step "functional suites on the updated database"
for f in rate_limit zset hash set typed hll bloom cuckoo cms topk bitmap stats locks; do
  psql_in -q -f "/test/$f.sql" 2>&1 | grep -E "^ *$f OK" || { echo "FAIL: $f.sql on the updated database"; exit 1; }
done
psql_in -At -c "SELECT 'verify: ' || kv.verify() || ' live entries, invariants OK'"

step "upgrade test passed"
