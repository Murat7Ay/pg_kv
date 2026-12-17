#!/usr/bin/env bash
# Benchmark pg_kv vs an UNLOGGED table (same Postgres server) vs Redis vs Valkey.
#
# - Servers get the same CPU quota (SERVER_CPUS, default 4); clients run in separate
#   containers (CLIENT_CPUS, default 3) and connect over the compose network, like
#   an application would. BENCH_ENV labels the machine in the report.
# - Every Postgres measurement is repeated ROUNDS times with the pg_kv and
#   UNLOGGED runs interleaved; the median is reported. Redis and Valkey likewise.
# - Latency percentiles: pgbench logs a sample of its transactions
#   (LATENCY_SAMPLE, default 10 %); redis-benchmark / valkey-benchmark report
#   their own p50 and p99.
# - bench/server_side.sql additionally measures per-operation server cost with
#   no network round trip at all.
#
#   ./bench/run.sh                         # 16 clients, 15 s per run, 3 rounds
#   CLIENTS=64 DURATION=30 ROUNDS=5 ./bench/run.sh
set -euo pipefail
export MSYS_NO_PATHCONV=1   # keep /bench/... paths intact under Git Bash on Windows

cd "$(dirname "$0")/.."
CLIENTS=${CLIENTS:-16}
SERVER_CPUS=${SERVER_CPUS:-4}
CLIENT_CPUS=${CLIENT_CPUS:-3}
export SERVER_CPUS CLIENT_CPUS
THREADS=${THREADS:-$CLIENT_CPUS}
DURATION=${DURATION:-15}
ROUNDS=${ROUNDS:-3}
REDIS_REQUESTS=${REDIS_REQUESTS:-600000}
LATENCY_SAMPLE=${LATENCY_SAMPLE:-0.1}
STAMP=$(date +%Y%m%d-%H%M%S)
OUT=bench/results/$STAMP.md
RAW=bench/results/$STAMP.raw
# Operations every store runs; PFADD has no UNLOGGED-table equivalent.
PG_OPS="set get incr zadd"
KV_ONLY_OPS="pfadd"
REDIS_OPS="SET GET INCR ZADD PFADD"

dc() { docker compose --profile bench "$@"; }
psql_pg() { dc exec -T pg psql -U postgres -X -q -t -A "$@"; }
median() { sort -g | awk '{ a[NR] = $1 } END { if (NR == 0) print "nan"; else print (NR % 2) ? a[(NR + 1) / 2] : (a[NR / 2] + a[NR / 2 + 1]) / 2 }'; }

dc up -d --renew-anon-volumes pg redis valkey pgbench redis-bench valkey-bench >/dev/null
until dc exec -T pg pg_isready -U postgres -h 127.0.0.1 >/dev/null 2>&1; do sleep 1; done
until dc exec -T redis redis-cli ping >/dev/null 2>&1; do sleep 1; done
until dc exec -T valkey valkey-cli ping >/dev/null 2>&1; do sleep 1; done

echo "== setup" | tee "$RAW"
psql_pg -f /bench/setup.sql >>"$RAW" 2>&1

# $1 = script name; prints "tps p50_ms p99_ms" (percentiles of the sampled
# transactions; column 3 of pgbench's log is the latency in µs).
run_pgbench() {
  local res
  res=$(dc exec -T pgbench sh -c "rm -f /tmp/bl.*; pgbench -h pg -U postgres -n -M prepared \
        -c $CLIENTS -j $THREADS -T $DURATION -l --sampling-rate=$LATENCY_SAMPLE --log-prefix=/tmp/bl \
        -f /bench/$1.sql postgres 2>&1")
  echo "== pgbench $1" >>"$RAW"; echo "$res" >>"$RAW"
  local pct
  pct=$(dc exec -T pgbench sh -c "cat /tmp/bl.* | awk '{ print \$3 / 1000 }' | sort -g | \
        awk '{ a[NR] = \$1 } END { if (NR == 0) { print \"nan nan\"; exit }
              p = int(NR * 0.5); if (p < 1) p = 1; q = int(NR * 0.99); if (q < 1) q = 1; print a[p], a[q] }'")
  echo "$(echo "$res" | sed -n 's/^tps = \([0-9.]*\).*/\1/p' | head -1) $pct"
}

table_stats() { # $1 = table
  psql_pg -c "SELECT pg_size_pretty(pg_total_relation_size('$1')) || ' (live ' || n_live_tup || ', dead ' || n_dead_tup
                     || ', autovacuum runs ' || autovacuum_count || ')'
              FROM pg_stat_user_tables WHERE relname = '$1'"
}

declare -A TPS P50 P99
for op in $PG_OPS $KV_ONLY_OPS; do
  stores="kv unlogged"
  case " $KV_ONLY_OPS " in *" $op "*) stores="kv";; esac
  for r in $(seq 1 "$ROUNDS"); do
    for store in $stores; do
      echo "== round $r: $store $op"
      read -r t a b <<<"$(run_pgbench "${store}_$op")"
      TPS[${store}_$op]+="$t"$'\n'; P50[${store}_$op]+="$a"$'\n'; P99[${store}_$op]+="$b"$'\n'
    done
  done
done
UL_SET_SIZE=$(table_stats cache_unlogged)
UL_INCR_SIZE=$(table_stats counters_unlogged)
UL_ZSET_SIZE=$(table_stats zset_unlogged)
KV_STATS=$(psql_pg -c "SELECT entries || ' entries in ' || pg_size_pretty(shmem_bytes) || ' of fixed shared memory' FROM kv.stats()")

# $1 = server service, $2 = client service, $3 = benchmark binary, $4 = label.
# CSV columns: test, rps, avg, min, p50, p95, p99, max (ms).
run_redis_like() {
  local srv=$1 cli=$2 bin=$3 label=$4 res line op
  dc exec -T "$srv" "${bin%-benchmark}-cli" flushall >/dev/null
  dc exec -T "$cli" "$bin" -h "$srv" -q -t set -n 200000 -r 100000 -d 64 >/dev/null
  for r in $(seq 1 "$ROUNDS"); do
    echo "== round $r: $label"
    res=$(dc exec -T "$cli" "$bin" -h "$srv" --csv -c "$CLIENTS" --threads "$THREADS" \
          -n "$REDIS_REQUESTS" -r 100000 -d 64 -t set,get,incr,zadd)
    res+=$'\n'$(dc exec -T "$cli" "$bin" -h "$srv" --csv -c "$CLIENTS" --threads "$THREADS" \
          -n "$REDIS_REQUESTS" -r 100000 PFADD bench_h "e:__rand_int__" | sed 's/^"PFADD[^"]*"/"PFADD"/')
    echo "== $bin round $r" >>"$RAW"; echo "$res" >>"$RAW"
    for op in $REDIS_OPS; do
      line=$(echo "$res" | tr -d '"' | awk -F, -v t="$op" '$1 == t')
      TPS[${label}_$op]+="$(echo "$line" | cut -d, -f2)"$'\n'
      P50[${label}_$op]+="$(echo "$line" | cut -d, -f5)"$'\n'
      P99[${label}_$op]+="$(echo "$line" | cut -d, -f7)"$'\n'
    done
  done
}
run_redis_like redis redis-bench redis-benchmark redis
run_redis_like valkey valkey-bench valkey-benchmark valkey

echo "== server-side cost per operation"
psql_pg -f /bench/setup.sql >/dev/null 2>&1
SERVER_SIDE=$(dc exec -T pg psql -U postgres -X -q -f /bench/server_side.sql 2>&1 | grep 'ns/op' | sed 's/^/    /')
echo "$SERVER_SIDE" >>"$RAW"

PGVER=$(psql_pg -c "SHOW server_version")
REDISVER=$(dc exec -T redis redis-server --version | sed -n 's/.*v=\([^ ]*\).*/\1/p')
VALKEYVER=$(dc exec -T valkey valkey-server --version | sed -n 's/.*v=\([^ ]*\).*/\1/p')
HOST_CPUS=$(dc exec -T pg nproc)
CPU_MODEL=$(dc exec -T pg sh -c "grep -m1 'model name' /proc/cpuinfo | cut -d: -f2" | sed 's/^ *//')

fmt() { [ "$1" = nan ] || [ -z "$1" ] && { echo "—"; return; }; printf "%'.0f" "$1"; }
ms() { [ "$1" = nan ] || [ -z "$1" ] && { echo "—"; return; }; printf "%.3f" "$1"; }
cell() { # $1 = array name, $2 = key; median of the rounds, or "—"
  local -n arr=$1
  [ -n "${arr[$2]:-}" ] && printf '%s' "${arr[$2]}" | median || echo nan
}
{
  echo "# pg_kv benchmark — $STAMP"
  echo
  echo "PostgreSQL $PGVER, Redis $REDISVER and Valkey $VALKEYVER, each server limited to $SERVER_CPUS CPUs; clients in separate"
  echo "$CLIENT_CPUS-CPU containers over the compose network. Host: ${BENCH_ENV:-local machine}, $HOST_CPUS CPUs ($CPU_MODEL)."
  echo "$CLIENTS clients / $THREADS client threads, 100k keys, 64-byte values, 50k sorted-set members."
  echo "Median of $ROUNDS rounds (${DURATION}s per Postgres run, $REDIS_REQUESTS requests per Redis/Valkey test)."
  echo "Postgres latencies: percentiles of a $(awk -v s="$LATENCY_SAMPLE" 'BEGIN { print s * 100 }') % sample of the transactions."
  echo
  echo "## Throughput over the network (ops/s)"
  echo
  echo "| Operation | pg_kv | UNLOGGED table | Redis | Valkey | pg_kv / UNLOGGED |"
  echo "|---|---:|---:|---:|---:|---:|"
  for op in $PG_OPS $KV_ONLY_OPS; do
    up=$(echo "$op" | tr a-z A-Z)
    k=$(cell TPS "kv_$op"); u=$(cell TPS "unlogged_$op")
    ratio=$(awk -v k="$k" -v u="$u" 'BEGIN { if (u == "nan" || u == 0) print "—"; else printf "%.1f×", k / u }')
    echo "| $up | $(fmt "$k") | $(fmt "$u") | $(fmt "$(cell TPS "redis_$up")") | $(fmt "$(cell TPS "valkey_$up")") | $ratio |"
  done
  echo
  echo "## Latency p50 / p99 (ms)"
  echo
  echo "| Operation | pg_kv | UNLOGGED table | Redis | Valkey |"
  echo "|---|---:|---:|---:|---:|"
  for op in $PG_OPS $KV_ONLY_OPS; do
    up=$(echo "$op" | tr a-z A-Z)
    row="| $up"
    for key in "kv_$op" "unlogged_$op" "redis_$up" "valkey_$up"; do
      row+=" | $(ms "$(cell P50 "$key")") / $(ms "$(cell P99 "$key")")"
    done
    echo "$row |"
  done
  echo
  echo "## Server-side cost per operation (no network; one statement + commit each)"
  echo
  echo '```'
  echo "$SERVER_SIDE"
  echo '```'
  echo
  echo "## Storage after the runs"
  echo
  echo "- pg_kv: $KV_STATS (does not grow with updates, nothing to vacuum)"
  echo "- cache_unlogged: $UL_SET_SIZE"
  echo "- counters_unlogged: $UL_INCR_SIZE"
  echo "- zset_unlogged: $UL_ZSET_SIZE"
} | tee "$OUT"
echo
echo "Raw output: $RAW"
