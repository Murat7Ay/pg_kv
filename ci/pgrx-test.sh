#!/usr/bin/env bash
# Runs the `#[pg_test]` tests (src/tests.rs) with `cargo pgrx test` inside the
# Dockerfile's pgrx-test target, for each given PostgreSQL major. Full build
# logs go to ci/results/pgrx-test-pg<major>.log.
#
#   ./ci/pgrx-test.sh            # PostgreSQL 15 16 17 18 19
#   ./ci/pgrx-test.sh 18
set -uo pipefail
cd "$(dirname "$0")/.."
mkdir -p ci/results
status=0
for pg in ${*:-15 16 17 18 19}; do
  log=ci/results/pgrx-test-pg$pg.log
  printf '\n== pgrx tests: PostgreSQL %s\n' "$pg"
  if DOCKER_BUILDKIT=1 docker build --progress=plain --target pgrx-test --build-arg PG_MAJOR="$pg" . >"$log" 2>&1; then
    grep -E 'test result:' "$log" | tail -1
  else
    grep -E 'panicked|FAILED|failures:|^#[0-9]+ [0-9.]+ error' "$log" | head -40
    echo "pgrx tests FAILED on PostgreSQL $pg (log: $log)"
    status=1
  fi
done
exit $status
