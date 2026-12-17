#!/usr/bin/env bash
# Performance regression check: the current tree's pg_kv against an earlier
# release (BASELINE, default v0.1.0) on the same machine. Both servers run with
# the same settings and CPU quota; only one is under load at a time, and the
# runs alternate within every round. Reports the median throughput, p99
# latency and server-side cost per operation of both, and flags every
# operation that is more than REGRESSION_PCT (default 10) % slower.
#
#   docker compose build pg && ./bench/regress.sh
#   BASELINE=v0.1.0 ROUNDS=5 DURATION=20 ./bench/regress.sh
set -euo pipefail
export MSYS_NO_PATHCONV=1
cd "$(dirname "$0")/.."
PG_MAJOR=${PG_MAJOR:-18}
BASELINE=${BASELINE:-v0.1.0}
CLIENTS=${CLIENTS:-16}
SERVER_CPUS=${SERVER_CPUS:-4}
CLIENT_CPUS=${CLIENT_CPUS:-3}
export PG_MAJOR SERVER_CPUS CLIENT_CPUS
THREADS=${THREADS:-$CLIENT_CPUS}
DURATION=${DURATION:-15}
ROUNDS=${ROUNDS:-3}
REGRESSION_PCT=${REGRESSION_PCT:-10}
LATENCY_SAMPLE=${LATENCY_SAMPLE:-0.1}
OPS="set get incr zadd"
STAMP=$(date +%Y%m%d-%H%M%S)
OUT=bench/results/regress-$STAMP.md
RAW=bench/results/regress-$STAMP.raw
HEAD_SHA=$(git rev-parse --short HEAD)
BASE_SHA=$(git rev-parse --short "$BASELINE^{commit}")

echo "== building $BASELINE ($BASE_SHA) as pg_kv-baseline:$PG_MAJOR"
git archive --format=tar "$BASELINE" | docker build -q -t "pg_kv-baseline:$PG_MAJOR" --build-arg "PG_MAJOR=$PG_MAJOR" - >/dev/null

dc() { docker compose --profile regress "$@"; }
median() { sort -g | awk '{ a[NR] = $1 } END { if (NR == 0) print "nan"; else print (NR % 2) ? a[(NR + 1) / 2] : (a[NR / 2] + a[NR / 2 + 1]) / 2 }'; }
dc up -d --renew-anon-volumes pg pg-base pgbench >/dev/null
for s in pg pg-base; do
  until dc exec -T "$s" pg_isready -U postgres -h 127.0.0.1 >/dev/null 2>&1; do sleep 1; done
  dc exec -T "$s" psql -U postgres -X -q -f /bench/setup.sql >>"$RAW" 2>&1
done

run_pgbench() { # $1 = server, $2 = script; prints "tps p99_ms"
  local res pct
  res=$(dc exec -T pgbench sh -c "rm -f /tmp/rl.*; pgbench -h $1 -U postgres -n -M prepared \
        -c $CLIENTS -j $THREADS -T $DURATION -l --sampling-rate=$LATENCY_SAMPLE --log-prefix=/tmp/rl \
        -f /bench/$2.sql postgres 2>&1")
  echo "== $1 $2" >>"$RAW"; echo "$res" >>"$RAW"
  pct=$(dc exec -T pgbench sh -c "cat /tmp/rl.* | awk '{ print \$3 / 1000 }' | sort -g | \
        awk '{ a[NR] = \$1 } END { q = int(NR * 0.99); if (q < 1) q = 1; print (NR ? a[q] : \"nan\") }'")
  echo "$(echo "$res" | sed -n 's/^tps = \([0-9.]*\).*/\1/p' | head -1) $pct"
}

declare -A TPS P99
for op in $OPS; do
  for r in $(seq 1 "$ROUNDS"); do
    # Alternate which server goes first, so neither always runs on a warmer machine.
    order="pg pg-base"; [ $((r % 2)) = 0 ] && order="pg-base pg"
    for s in $order; do
      echo "== round $r: $s $op"
      read -r t l <<<"$(run_pgbench "$s" "kv_$op")"
      TPS[${s}_$op]+="$t"$'\n'; P99[${s}_$op]+="$l"$'\n'
    done
  done
done

# Server-side cost (no network): the pg_kv lines of bench/server_side.sql.
declare -A NS
for r in $(seq 1 "$ROUNDS"); do
  for s in pg pg-base; do
    dc exec -T "$s" psql -U postgres -X -q -f /bench/setup.sql >/dev/null 2>&1
    res=$(dc exec -T "$s" psql -U postgres -X -q -f /bench/server_side.sql 2>&1 | grep 'pg_kv.*ns/op')
    echo "== server-side $s round $r" >>"$RAW"; echo "$res" >>"$RAW"
    for op in SET GET INCR; do
      NS[${s}_$op]+="$(echo "$res" | awk -v o="$op" '$1 == o { print $3 }')"$'\n'
    done
  done
done

PGVER=$(dc exec -T pg psql -U postgres -X -At -c "SHOW server_version")
HOST_CPUS=$(dc exec -T pg nproc)
flag() { # $1 = current, $2 = baseline, $3 = "higher" if higher is better
  awk -v c="$1" -v b="$2" -v hb="$3" -v lim="$REGRESSION_PCT" 'BEGIN {
    if (c == "nan" || b == "nan" || b == 0) { print "—"; exit }
    d = (c - b) / b * 100; worse = (hb == "higher") ? -d : d
    printf "%+.1f %%%s", d, (worse > lim) ? " **regression**" : "" }'
}
REGRESSIONS=0
{
  echo "# pg_kv regression check — $STAMP"
  echo
  echo "Current tree ($HEAD_SHA) vs $BASELINE ($BASE_SHA), PostgreSQL $PGVER, each server limited to $SERVER_CPUS CPUs, pgbench in a"
  echo "separate $CLIENT_CPUS-CPU container. Host: ${BENCH_ENV:-local machine}, $HOST_CPUS CPUs. $CLIENTS clients, ${DURATION}s per run,"
  echo "median of $ROUNDS alternating rounds. Flagged: more than $REGRESSION_PCT % worse."
  echo
  echo "| Operation | ops/s now | ops/s $BASELINE | Δ | p99 ms now | p99 ms $BASELINE | Δ |"
  echo "|---|---:|---:|---:|---:|---:|---:|"
  for op in $OPS; do
    c=$(printf '%s' "${TPS[pg_$op]}" | median); b=$(printf '%s' "${TPS[pg-base_$op]}" | median)
    cl=$(printf '%s' "${P99[pg_$op]}" | median); bl=$(printf '%s' "${P99[pg-base_$op]}" | median)
    echo "| $(echo "$op" | tr a-z A-Z) | $(printf "%'.0f" "$c") | $(printf "%'.0f" "$b") | $(flag "$c" "$b" higher) | $cl | $bl | $(flag "$cl" "$bl" lower) |"
  done
  echo
  echo "Server-side cost per operation (no network; one statement + commit each):"
  echo
  echo "| Operation | ns/op now | ns/op $BASELINE | Δ |"
  echo "|---|---:|---:|---:|"
  for op in SET GET INCR; do
    c=$(printf '%s' "${NS[pg_$op]}" | median); b=$(printf '%s' "${NS[pg-base_$op]}" | median)
    echo "| $op | $c | $b | $(flag "$c" "$b" lower) |"
  done
} | tee "$OUT"
grep -q 'regression\*\*' "$OUT" && REGRESSIONS=1
echo
echo "Raw output: $RAW"
[ "$REGRESSIONS" = 0 ] || echo "regressions flagged: see $OUT"
