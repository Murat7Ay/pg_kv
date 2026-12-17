#!/usr/bin/env bash
# Soak test: the full mixed stress workload (every data type, 32 clients) for a
# long time, with kv.verify() running throughout. It checks that nothing
# degrades or leaks over time:
#   - every transaction succeeds and every kv.verify() passes;
#   - throughput stays steady: no one-minute interval below half the median;
#   - backend private memory (RssAnon of every postgres process) does not grow
#     after warm-up, so no per-call allocation outlives its call;
#   - afterwards kv.flush() returns every slot, pool element and region block,
#     and kv.verify() passes on the empty store.
# Latency percentiles come from a 1 % sample of every transaction.
#
#   docker compose build pg && SOAK_SECONDS=1800 ./test/soak.sh
# Writes $SOAK_OUT/report.md (default ci/results/soak-<time>-<commit>/).
set -euo pipefail
export MSYS_NO_PATHCONV=1
cd "$(dirname "$0")/.."

SOAK_SECONDS=${SOAK_SECONDS:-1800}
CLIENTS=${CLIENTS:-32}
THREADS=${THREADS:-8}
SAMPLE_EVERY=${SAMPLE_EVERY:-60}
# Backend private memory may grow by at most this much after warm-up.
RSS_GROWTH_LIMIT_KB=${RSS_GROWTH_LIMIT_KB:-65536}
STAMP=$(date +%Y%m%d-%H%M%S)
SHA=$(git rev-parse --short HEAD 2>/dev/null || echo unknown)
OUT=${SOAK_OUT:-ci/results/soak-$STAMP-$SHA}
mkdir -p "$OUT"

psql_in() { local c=$1; shift; docker exec -i "$c" psql -U postgres -X -v ON_ERROR_STOP=1 "$@"; }
docker compose up -d --renew-anon-volumes pg >/dev/null
PG=$(docker compose ps -q pg)
for _ in $(seq 1 120); do docker exec "$PG" pg_isready -U postgres -h 127.0.0.1 >/dev/null 2>&1 && break; sleep 1; done
SERVER=$(psql_in "$PG" -At -c 'SHOW server_version')
echo "== soak: PostgreSQL $SERVER, $CLIENTS clients, $SOAK_SECONDS s"
psql_in "$PG" -q -c "CREATE EXTENSION IF NOT EXISTS pg_kv" -f /test/cms_setup.sql -f /test/topk_setup.sql

# Sum of RssAnon (private, non-file, non-shared memory) over postgres processes.
rss_anon() {
  docker exec "$PG" sh -c 'for s in /proc/[0-9]*/status; do
      grep -q "^Name:.*postgres" "$s" 2>/dev/null && sed -n "s/^RssAnon:[[:space:]]*\([0-9]*\) kB/\1/p" "$s"
    done' | awk '{ t += $1 } END { print t + 0 }'
}
STATS_COLS="entries, memory_used, zset_members, hash_fields, set_members, hyperloglogs, bloom_filters, cuckoo_filters, count_min_sketches, topks, bitmaps, evictions, expired_reclaimed"

# kv.verify() every 5 s for the whole run.
( set +e; v=0; f=0; end=$((SECONDS + SOAK_SECONDS - 5))
  while [ $SECONDS -lt $end ]; do
    if out=$(psql_in "$PG" -At -c "SELECT kv.verify()" 2>&1); then v=$((v+1)); else f=$((f+1)); echo "$out" >>"$OUT/verify-failures.log"; fi
    sleep 5
  done
  echo "$v $f" >"$OUT/verify.txt" ) &
VERIFIER=$!

# One row per interval: elapsed, RssAnon, kv.stats(). Every sample is taken
# while the load runs (the last one too: the clients' backends exit with it).
( set +e; start=$SECONDS; end=$((SECONDS + SOAK_SECONDS - 5))
  echo "elapsed_s rss_anon_kb $(echo "$STATS_COLS" | tr -d ,)" >"$OUT/samples.txt"
  while [ $((SECONDS + SAMPLE_EVERY)) -lt $end ]; do
    sleep "$SAMPLE_EVERY"
    row=$(psql_in "$PG" -At -F ' ' -c "SELECT $STATS_COLS FROM kv.stats()" 2>/dev/null)
    echo "$((SECONDS - start)) $(rss_anon) $row" >>"$OUT/samples.txt"
  done ) &
SAMPLER=$!

docker exec -w /tmp "$PG" sh -c 'rm -f /tmp/soak_log*'
docker exec -w /tmp "$PG" pgbench -h 127.0.0.1 -U postgres -n -M prepared \
  -c "$CLIENTS" -j "$THREADS" -T "$SOAK_SECONDS" -P "$SAMPLE_EVERY" \
  -l --sampling-rate=0.01 --log-prefix=/tmp/soak_log \
  -D members=2000 -D fields=2000 -D smembers=2000 -D hlls=8 -D blooms=4 -D cuckoos=4 -D sketches=4 -D topks=4 -D bitmaps=4 \
  -f /test/stress.sql@1 -f /test/lock_stress.sql@1 -f /test/zset_stress.sql@1 -f /test/hash_stress.sql@1 \
  -f /test/set_stress.sql@1 -f /test/typed_stress.sql@1 -f /test/hll_stress.sql@1 -f /test/bloom_stress.sql@1 \
  -f /test/cuckoo_stress.sql@1 -f /test/cms_stress.sql@1 -f /test/topk_stress.sql@1 -f /test/bitmap_stress.sql@1 \
  postgres >"$OUT/pgbench.log" 2>&1 || true
wait "$VERIFIER" "$SAMPLER"

# Percentiles (ms) of the sampled latencies: column 3 is the latency in µs.
docker exec "$PG" sh -c 'cat /tmp/soak_log*' | awk '{ print $3 / 1000 }' | sort -g >"$OUT/latencies.txt"
pct() { awk -v p="$1" '{ a[NR] = $1 } END { if (NR == 0) { print "n/a"; exit } i = int(NR * p / 100); if (i < 1) i = 1; printf "%.3f", a[i] }' "$OUT/latencies.txt"; }
SAMPLED=$(wc -l <"$OUT/latencies.txt")
P50=$(pct 50); P95=$(pct 95); P99=$(pct 99); P999=$(pct 99.9); PMAX=$(tail -1 "$OUT/latencies.txt")

TPS=$(printf "%.0f" "$(sed -n "s/^tps = \([0-9.]*\).*/\1/p" "$OUT/pgbench.log" | head -1)")
TX=$(sed -n 's/^number of transactions actually processed: \([0-9]*\).*/\1/p' "$OUT/pgbench.log")
FAILED=$(sed -n 's/^number of failed transactions: \([0-9]*\).*/\1/p' "$OUT/pgbench.log")
grep '^progress:' "$OUT/pgbench.log" | sed -E 's/^progress: ([0-9.]+) s, ([0-9.]+) tps, lat ([0-9.]+) ms stddev ([0-9.]+|NaN).*/\1 \2 \3/' >"$OUT/progress.txt" || true
MEDIAN_TPS=$(awk '{ print $2 }' "$OUT/progress.txt" | sort -g | awk '{ a[NR] = $1 } END { print (NR == 0) ? 0 : a[int((NR + 1) / 2)] }')
MIN_TPS=$(awk '{ print $2 }' "$OUT/progress.txt" | sort -g | head -1)
read -r VERIFY_OK VERIFY_FAILED <"$OUT/verify.txt"
# Warm-up: compare the last sample with the one at 5 minutes (or the first).
WARM_ROW=$(awk -v w=300 'NR > 1 && $1 >= w { print; exit }' "$OUT/samples.txt")
[ -n "$WARM_ROW" ] || WARM_ROW=$(sed -n 2p "$OUT/samples.txt")
RSS_WARM=$(echo "$WARM_ROW" | awk '{ print $2 }')
RSS_END=$(tail -1 "$OUT/samples.txt" | awk '{ print $2 }')
RSS_GROWTH=$((RSS_END - RSS_WARM))

# Everything comes back: flush, then every counter of live data is 0.
psql_in "$PG" -q -c "SELECT kv.flush()" >/dev/null
AFTER=$(psql_in "$PG" -At -F ' ' -c "SELECT entries, zset_members, hash_fields, set_members, hyperloglogs, bloom_filters,
  cuckoo_filters, count_min_sketches, topks, bitmaps, locks FROM kv.stats()")
VERIFY_EMPTY=$(psql_in "$PG" -At -c "SELECT kv.verify()" 2>&1) || VERIFY_EMPTY="FAILED: $VERIFY_EMPTY"

fail=()
[ "${FAILED:-x}" = 0 ] || fail+=("failed transactions: ${FAILED:-unknown}")
[ "${TX:-0}" -gt 0 ] || fail+=("no transactions")
[ "$VERIFY_FAILED" = 0 ] && [ "$VERIFY_OK" -gt 0 ] || fail+=("kv.verify(): $VERIFY_OK ok, $VERIFY_FAILED failed")
awk -v m="$MEDIAN_TPS" -v x="${MIN_TPS:-0}" 'BEGIN { exit !(x >= m / 2) }' || fail+=("throughput dropped to $MIN_TPS tps (median $MEDIAN_TPS)")
[ "$RSS_GROWTH" -le "$RSS_GROWTH_LIMIT_KB" ] || fail+=("backend private memory grew by $RSS_GROWTH kB after warm-up")
[ "$AFTER" = "0 0 0 0 0 0 0 0 0 0 0" ] || fail+=("after kv.flush(): $AFTER (entries zset hash set hll bloom cuckoo cms topk bitmap locks)")
[ "$VERIFY_EMPTY" = 0 ] || fail+=("kv.verify() after kv.flush(): $VERIFY_EMPTY")
RESULT=$([ ${#fail[@]} = 0 ] && echo passed || echo FAILED)

{
  echo "# pg_kv soak test: $SHA"
  echo
  echo "PostgreSQL $SERVER; $CLIENTS clients / $THREADS threads for $SOAK_SECONDS s; every data type's stress script,"
  echo "kv.verify() every 5 s. Result: **$RESULT**."
  echo
  echo "| Check | Value |"
  echo "|---|---|"
  echo "| Transactions (failed) | $TX ($FAILED) |"
  echo "| Throughput: overall / median / lowest $SAMPLE_EVERY-s interval | $TPS / $MEDIAN_TPS / $MIN_TPS tps |"
  echo "| Latency p50 / p95 / p99 / p99.9 / max (ms, $SAMPLED sampled transactions) | $P50 / $P95 / $P99 / $P999 / $PMAX |"
  echo "| Concurrent kv.verify() (ok / failed) | $VERIFY_OK / $VERIFY_FAILED |"
  echo "| Backend private memory after warm-up → end | $RSS_WARM → $RSS_END kB ($RSS_GROWTH kB; limit $RSS_GROWTH_LIMIT_KB) |"
  echo "| After kv.flush(): entries zset hash set hll bloom cuckoo cms topk bitmap locks | $AFTER |"
  echo "| kv.verify() on the empty store | $VERIFY_EMPTY |"
  for f in "${fail[@]}"; do echo; echo "FAIL: $f"; done
  echo
  echo "## Samples (every $SAMPLE_EVERY s)"
  echo
  echo '```'
  cat "$OUT/samples.txt"
  echo '```'
  echo
  echo "## Throughput and mean latency per interval (s, tps, ms)"
  echo
  echo '```'
  cat "$OUT/progress.txt"
  echo '```'
} >"$OUT/report.md"
rm -f "$OUT/latencies.txt"
cat "$OUT/report.md"
[ "$RESULT" = passed ]
