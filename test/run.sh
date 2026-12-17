#!/usr/bin/env bash
# Full test suite:
#   1. functional SQL tests (strings, rate limiting, sorted sets),
#   2. concurrent stress with invariant checks (kv.verify()),
#   3. exactness of the rate limiter under concurrency,
#   4. a second server with tiny limits for eviction and pool exhaustion.
#
#   docker compose build pg && ./test/run.sh
#   PG_MAJOR=16 ./test/run.sh          # another major (builds pg_kv:16 if missing)
set -euo pipefail
export MSYS_NO_PATHCONV=1   # keep /test/... paths intact under Git Bash on Windows
cd "$(dirname "$0")/.."

step() { printf '\n== %s\n' "$*"; }
psql_in() { local c=$1; shift; docker exec -i "$c" psql -U postgres -X -v ON_ERROR_STOP=1 "$@"; }
pgbench_in() { local c=$1; shift; docker exec "$c" pgbench -h 127.0.0.1 -U postgres -n -M prepared "$@" postgres; }
IMAGE=${PG_KV_IMAGE:-pg_kv:${PG_MAJOR:-18}}
wait_ready() { # $1 = container; fails with the server log if it does not come up
  for _ in $(seq 1 120); do
    docker exec "$1" pg_isready -U postgres -h 127.0.0.1 >/dev/null 2>&1 && return 0
    sleep 1
  done
  echo "server in $1 did not start:"; docker logs --tail 50 "$1"; return 1
}
bench_summary() { grep -E '^(tps|number of failed)'; }

# Fresh data directory on every run (and when switching majors).
docker compose up -d --renew-anon-volumes pg >/dev/null
PG=$(docker compose ps -q pg)
wait_ready "$PG"
step "server: PostgreSQL $(psql_in "$PG" -At -c 'SHOW server_version')"

step "functional: strings";       psql_in "$PG" -q -f /test/smoke.sql | tail -2 | head -1
step "functional: rate limiting"; psql_in "$PG" -q -f /test/rate_limit.sql | tail -2 | head -1
step "functional: sorted sets";   psql_in "$PG" -q -f /test/zset.sql 2>&1 | grep -E 'match the SQL|zset OK'
step "functional: hashes";        psql_in "$PG" -q -f /test/hash.sql 2>&1 | grep -E 'match the SQL|hash OK'
step "functional: sets";          psql_in "$PG" -q -f /test/set.sql 2>&1 | grep -E 'match the SQL|set OK'
step "functional: bytea and jsonb";  psql_in "$PG" -q -f /test/typed.sql | grep "typed OK"
step "functional: HyperLogLog";    psql_in "$PG" -q -f /test/hll.sql | grep "hll OK"
step "functional: Bloom filters";  psql_in "$PG" -q -f /test/bloom.sql | grep "bloom OK"
step "functional: Cuckoo filters"; psql_in "$PG" -q -f /test/cuckoo.sql | grep "cuckoo OK"
step "functional: Count-Min sketches"; psql_in "$PG" -q -f /test/cms.sql 2>&1 | grep -E 'match the SQL|cms OK'
step "functional: Top-K";        psql_in "$PG" -q -f /test/topk.sql 2>&1 | grep -E 'match the SQL|topk OK'
step "functional: bitmaps";      psql_in "$PG" -q -f /test/bitmap.sql 2>&1 | grep -E 'match the SQL|bitmap OK'
step "functional: statistics";     psql_in "$PG" -q -f /test/stats.sql | grep "stats OK"
step "functional: conditional set and locks"; psql_in "$PG" -q -f /test/locks.sql | tail -2 | head -1

step "stress: strings + locks + sorted sets + hashes + sets + bytea/jsonb + HyperLogLog + Bloom + Cuckoo + Count-Min + Top-K + bitmap mixed (32 clients, 20 s), kv.verify() running concurrently"
# kv.verify() runs throughout: it holds every shard lock at once and cross-checks
# the element pools against the containers while the writers wait for it.
psql_in "$PG" -q -f /test/cms_setup.sql -f /test/topk_setup.sql
( set +e; v=0; f=0; end=$((SECONDS + 18))
  while [ $SECONDS -lt $end ]; do
    if out=$(psql_in "$PG" -At -c "SELECT kv.verify()" 2>&1); then v=$((v+1)); else f=$((f+1)); echo "$out"; fi
    sleep 0.5
  done
  echo "concurrent verify runs: $v ok, $f failed"
  [ "$f" = 0 ] && [ "$v" -gt 0 ] ) &
VERIFIER=$!
pgbench_in "$PG" -c 32 -j 8 -T 20 -D members=2000 -D fields=2000 -D smembers=2000 -D hlls=8 -D blooms=4 -D cuckoos=4 -D sketches=4 -D topks=4 -D bitmaps=4 \
  -f /test/stress.sql@1 -f /test/lock_stress.sql@1 -f /test/zset_stress.sql@1 -f /test/hash_stress.sql@1 \
  -f /test/set_stress.sql@1 -f /test/typed_stress.sql@1 -f /test/hll_stress.sql@1 -f /test/bloom_stress.sql@1 -f /test/cuckoo_stress.sql@1 -f /test/cms_stress.sql@1 -f /test/topk_stress.sql@1 -f /test/bitmap_stress.sql@1 | bench_summary
wait "$VERIFIER"
psql_in "$PG" -At -c "SELECT 'verify: ' || kv.verify() || ' live entries, invariants OK'"

step "HyperLogLog loses no update under concurrency (32 clients, 10 s, one key)"
psql_in "$PG" -q -c "SELECT kv.del('hc-con'), kv.del('hc-ref')" \
  -c "SELECT kv.pfadd('hc-ref', VARIADIC array_agg('c' || i)) FROM generate_series(1, 5000) i" >/dev/null
pgbench_in "$PG" -c 32 -j 8 -T 10 -f /test/hll_concurrency.sql | bench_summary
read -r con ref union < <(psql_in "$PG" -At -F ' ' \
  -c "SELECT kv.pfcount('hc-con'), kv.pfcount('hc-ref'), kv.pfcount('hc-con', 'hc-ref')")
echo "concurrent estimate: $con, sequential estimate: $ref, union: $union"
[ "$con" = "$ref" ] && [ "$union" = "$ref" ] || { echo "FAIL: concurrent HyperLogLog differs from the sequential one"; exit 1; }
psql_in "$PG" -q -c "SELECT kv.del('hc-con'), kv.del('hc-ref')" >/dev/null

step "Bloom filter loses no update under concurrency (32 clients, 10 s, one filter)"
psql_in "$PG" -q -c "SELECT kv.del('bc-f')" -c "SELECT kv.bf_reserve('bc-f', 0.01, 6000)" >/dev/null
pgbench_in "$PG" -c 32 -j 8 -T 10 -f /test/bloom_concurrency.sql | bench_summary
read -r present card < <(psql_in "$PG" -At -F ' ' \
  -c "SELECT (SELECT count(*) FROM generate_series(1, 5000) i WHERE kv.bf_exists('bc-f', 'c' || i)), kv.bf_card('bc-f')")
echo "items present: $present of 5000, items counted: $card"
[ "$present" = 5000 ] || { echo "FAIL: a concurrently added item tests absent (false negative)"; exit 1; }
[ "$card" -le 5000 ] && [ "$card" -ge 4900 ] || { echo "FAIL: item count $card is not 4900-5000"; exit 1; }
psql_in "$PG" -q -c "SELECT kv.del('bc-f')" >/dev/null

step "Cuckoo filter loses no update under concurrency (32 clients, 10 s, one filter)"
psql_in "$PG" -q -c "SELECT kv.del('cc-f')" -c "SELECT kv.cf_reserve('cc-f', 3500)" >/dev/null
pgbench_in "$PG" -c 32 -j 8 -T 10 -f /test/cuckoo_concurrency.sql | bench_summary
read -r present items < <(psql_in "$PG" -At -F ' ' \
  -c "SELECT (SELECT count(*) FROM generate_series(1, 3000) i WHERE kv.cf_exists('cc-f', 'c' || i)), items FROM kv.cf_info('cc-f')")
echo "cuckoo concurrency: $present of 3000 present, $items items"
[ "$present" = 3000 ] || { echo "FAIL: a concurrently added item tests absent (false negative)"; exit 1; }
[ "$items" -le 3000 ] && [ "$items" -ge 2990 ] || { echo "FAIL: item count $items is not 2990-3000 (lost add or delete)"; exit 1; }
psql_in "$PG" -At -c "SELECT 'verify: ' || kv.verify() || ' live entries, invariants OK'"
psql_in "$PG" -q -c "SELECT kv.del('cc-f')" >/dev/null

step "Count-Min sketch loses no update under concurrency (32 clients, 10 s, one sketch)"
psql_in "$PG" -q -c "SELECT kv.del('mc-s'), kv.del('mc-total')" -c "SELECT kv.del('mc-t-' || i) FROM generate_series(1, 100) i" \
  -c "SELECT kv.cms_initbydim('mc-s', 2000, 5)" >/dev/null
pgbench_in "$PG" -c 32 -j 8 -T 10 -f /test/cms_concurrency.sql | bench_summary
read -r count total exact under < <(psql_in "$PG" -At -F ' ' -c "SELECT (SELECT count FROM kv.cms_info('mc-s')), kv.get('mc-total'),
  count(*) FILTER (WHERE kv.cms_query('mc-s', 'c' || i) = coalesce(kv.get('mc-t-' || i)::bigint, 0)),
  count(*) FILTER (WHERE kv.cms_query('mc-s', 'c' || i) < coalesce(kv.get('mc-t-' || i)::bigint, 0))
  FROM generate_series(1, 100) i")
echo "count-min concurrency: total $count of $total, $exact of 100 exact, $under underestimated"
[ "$count" = "$total" ] && [ "$under" = 0 ] && [ "$exact" = 100 ] || { echo "FAIL: a concurrent Count-Min update was lost"; exit 1; }
psql_in "$PG" -At -c "SELECT 'verify: ' || kv.verify() || ' live entries, invariants OK'"
psql_in "$PG" -q -c "SELECT kv.del('mc-s'), kv.del('mc-total')" -c "SELECT kv.del('mc-t-' || i) FROM generate_series(1, 100) i" >/dev/null

step "Top-K loses no update under concurrency (32 clients, 10 s, one structure)"
psql_in "$PG" -q -c "SELECT kv.del('tc-k')" -c "SELECT kv.del('tc-t-h' || i) FROM generate_series(1, 5) i" \
  -c "SELECT kv.topk_reserve('tc-k', 5, 1000, 5)" >/dev/null
pgbench_in "$PG" -c 32 -j 8 -T 10 -f /test/topk_concurrency.sql | bench_summary
read -r order within < <(psql_in "$PG" -At -F ' ' -c "SELECT string_agg(item, ',' ORDER BY count DESC),
  bool_and(count <= kv.get('tc-t-' || item)::bigint AND count >= 0.9 * kv.get('tc-t-' || item)::bigint) FROM kv.topk_list('tc-k')")
echo "top-k concurrency: top 5 $order, counts within 10 % below the truth: $within"
psql_in "$PG" -At -c "SELECT string_agg(l.item || ' ' || l.count || '/' || kv.get('tc-t-' || l.item), ', ' ORDER BY l.count DESC) FROM kv.topk_list('tc-k') l"
[ "$order" = "h1,h2,h3,h4,h5" ] && [ "$within" = t ] || { echo "FAIL: the concurrent Top-K lost updates"; exit 1; }
psql_in "$PG" -At -c "SELECT 'verify: ' || kv.verify() || ' live entries, invariants OK'"
psql_in "$PG" -q -c "SELECT kv.del('tc-k')" -c "SELECT kv.del('tc-t-h' || i) FROM generate_series(1, 5) i" >/dev/null

step "bitmap loses no update under concurrency (32 clients x 1000 bits, one bitmap)"
psql_in "$PG" -q -c "SELECT kv.del('bt-b')" -c "SELECT kv.del('bt-o-' || i) FROM generate_series(0, 79999) i" >/dev/null
pgbench_in "$PG" -c 32 -j 8 -t 1000 -f /test/bitmap_concurrency.sql | bench_summary
read -r set recorded agree < <(psql_in "$PG" -At -F ' ' -c "SELECT kv.bitcount('bt-b'),
  count(*) FILTER (WHERE kv.get('bt-o-' || i) IS NOT NULL),
  count(*) FILTER (WHERE (kv.get('bt-o-' || i) IS NOT NULL) = (kv.getbit('bt-b', i) = 1)) FROM generate_series(0, 79999) i")
echo "bitmap concurrency: $set bits set, $recorded offsets recorded, $agree of 80000 agree"
[ "$set" = "$recorded" ] && [ "$agree" = 80000 ] || { echo "FAIL: a concurrent bit update was lost"; exit 1; }
psql_in "$PG" -At -c "SELECT 'verify: ' || kv.verify() || ' live entries, invariants OK'"
psql_in "$PG" -q -c "SELECT kv.del('bt-b')" -c "SELECT kv.del('bt-o-' || i) FROM generate_series(0, 79999) i" >/dev/null

step "rate limit is exact under concurrency (16 clients, 10 s, capacity 1000 per day)"
psql_in "$PG" -q -c "SELECT kv.del('rl-conc'), kv.del('rl-conc-allowed')" >/dev/null
pgbench_in "$PG" -c 16 -j 4 -T 10 -f /test/rate_limit_concurrency.sql | bench_summary
allowed=$(psql_in "$PG" -At -c "SELECT kv.get('rl-conc-allowed')")
echo "allowed calls: $allowed"
[ "$allowed" = 1000 ] || { echo "FAIL: expected exactly 1000 allowed calls"; exit 1; }

step "locks are mutually exclusive under concurrency (32 clients, 10 s, 4 locks)"
psql_in "$PG" -q -f /test/lock_concurrency_setup.sql >/dev/null
pgbench_in "$PG" -c 32 -j 8 -T 10 -f /test/lock_concurrency.sql | bench_summary
read -r acquired violations < <(psql_in "$PG" -At -F ' ' \
  -c "SELECT coalesce(kv.get('lock-acquired'), '0'), coalesce(kv.get('lock-violations'), '0')")
echo "lock acquisitions: $acquired, violations: $violations"
[ "$violations" = 0 ] || { echo "FAIL: mutual exclusion violated $violations times"; exit 1; }
[ "$acquired" -gt 0 ] || { echo "FAIL: no lock was ever acquired"; exit 1; }
psql_in "$PG" -q -c "DROP FUNCTION public.kv_test_lock_cycle(text, text)"
psql_in "$PG" -At -c "SELECT 'verify: ' || kv.verify() || ' live entries, invariants OK'"

step "sweeper reclaims every expired entry while writers race with it (16 clients, 5 s)"
psql_in "$PG" -q -c "SELECT kv.flush()" >/dev/null
pgbench_in "$PG" -c 16 -j 4 -T 5 -f /test/sweep_stress.sql | bench_summary
sleep 3   # > 2 sweep intervals (pg_kv.sweep_interval_ms = 1000) after the last TTL
left=$(psql_in "$PG" -At -c "SELECT entries FROM kv.stats()")
echo "entries left after the sweeper: $left"
[ "$left" = 0 ] || { echo "FAIL: the sweeper left $left expired entries"; exit 1; }
psql_in "$PG" -At -c "SELECT 'verify: ' || kv.verify() || ' live entries, invariants OK'"

step "text that is not valid UTF-8 is refused on write and never stored"
psql_in "$PG" -q -c "DROP DATABASE IF EXISTS kv_ascii"   -c "CREATE DATABASE kv_ascii ENCODING 'SQL_ASCII' LC_COLLATE 'C' LC_CTYPE 'C' TEMPLATE template0"
psql_in "$PG" -q -d kv_ascii -f /test/encoding_writer.sql >/dev/null
psql_in "$PG" -q -f /test/encoding.sql | grep "encoding OK"
psql_in "$PG" -q -c "DROP DATABASE kv_ascii"

# Extra single-purpose servers, removed on exit.
EXTRA=(pgkv-test-small pgkv-test-default pgkv-test-nopreload)
docker rm -f "${EXTRA[@]}" >/dev/null 2>&1 || true
trap 'docker rm -f "${EXTRA[@]}" >/dev/null 2>&1 || true' EXIT
TESTDIR=$(pwd -W 2>/dev/null || pwd)/test
run_server() { # $1 = name, rest = optional postgres command
  local name=$1; shift
  docker run -d --name "$name" --cpus "${SERVER_CPUS:-4}" -e POSTGRES_PASSWORD=postgres \
    -v "$TESTDIR:/test:ro" "$IMAGE" "$@" >/dev/null
  wait_ready "$name"
}

step "small limits: pool exhaustion, eviction under load"
SMALL=pgkv-test-small
run_server "$SMALL" postgres -c shared_preload_libraries=pg_kv -c pg_kv.max_entries=1024 -c pg_kv.shards=4 \
  -c pg_kv.max_zset_members=200 -c pg_kv.max_member_bytes=16 -c pg_kv.max_hash_fields=100 -c pg_kv.max_set_members=100 \
  -c pg_kv.max_hyperloglogs=4 \
  -c pg_kv.max_bloom_filters=3 -c pg_kv.bloom_filter_bytes=1024 \
  -c pg_kv.max_cuckoo_filters=3 -c pg_kv.cuckoo_filter_bytes=2048 \
  -c pg_kv.max_count_min_sketches=3 -c pg_kv.count_min_sketch_bytes=1024 \
  -c pg_kv.max_topk=3 -c pg_kv.topk_bytes=2048 \
  -c pg_kv.max_bitmaps=3 -c pg_kv.bitmap_bytes=1000 -c pg_kv.sweep_interval_ms=50
psql_in "$SMALL" -q -f /test/limits.sql | tail -2 | head -1
psql_in "$SMALL" -q -f /test/cms_setup.sql -f /test/topk_setup.sql
pgbench_in "$SMALL" -c 32 -j 8 -T 15 -D members=40 -D fields=12 -D smembers=25 -D hlls=3 -D blooms=2 -D cuckoos=2 -D sketches=2 -D topks=2 -D bitmaps=2 \
  -f /test/stress.sql@1 -f /test/lock_stress.sql@1 -f /test/zset_stress.sql@1 -f /test/hash_stress.sql@1 \
  -f /test/set_stress.sql@1 -f /test/typed_stress.sql@1 -f /test/hll_stress.sql@1 -f /test/bloom_stress.sql@1 -f /test/cuckoo_stress.sql@1 -f /test/cms_stress.sql@1 -f /test/topk_stress.sql@1 -f /test/bitmap_stress.sql@1 | bench_summary
psql_in "$SMALL" -At -c "SELECT 'verify: ' || kv.verify() || ' live entries, invariants OK'" \
                     -c "SELECT 'stats: ' || row(s.*)::text FROM kv.stats() s"

step "image preloads pg_kv with its default command (as Testcontainers and Kubernetes run it)"
run_server pgkv-test-default
out=$(psql_in pgkv-test-default -At -c "CREATE EXTENSION pg_kv" \
  -c "SELECT 'shared_preload_libraries = ' || current_setting('shared_preload_libraries') || ', kv.preloaded() = ' || kv.preloaded()")
echo "$out"
grep -q 'kv.preloaded() = true' <<<"$out" || { echo "FAIL: the image does not preload pg_kv by default"; exit 1; }
psql_in pgkv-test-default -q -f /test/defaults.sql | grep "defaults OK"

step "CREATE EXTENSION is refused when pg_kv is not preloaded"
run_server pgkv-test-nopreload postgres -c shared_preload_libraries=
out=$(psql_in pgkv-test-nopreload -At 2>&1 <<'SQL'
DO $$
BEGIN
  CREATE EXTENSION pg_kv;
  RAISE EXCEPTION 'CREATE EXTENSION succeeded without shared_preload_libraries';
EXCEPTION WHEN object_not_in_prerequisite_state THEN
  RAISE NOTICE 'refused as expected: %', SQLERRM;
END $$;
SELECT 'pg_kv installed: ' || EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_kv');
SQL
)
echo "$out"
grep -q 'pg_kv installed: false' <<<"$out" || { echo "FAIL: pg_kv was installed without preloading"; exit 1; }

step "all tests passed"
