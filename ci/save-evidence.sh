#!/usr/bin/env bash
# Copies the reviewable part of a ci/local.sh run into docs/research/evidence/:
# report, the SQL/pgbench test log per major and the pgrx test-result lines.
# Full build logs stay in ci/results/ (gitignored).
#
#   ./ci/save-evidence.sh ci/results/<stamp>-<commit>
set -euo pipefail
cd "$(dirname "$0")/.."
src=${1:?usage: ci/save-evidence.sh ci/results/<run>}
dst=docs/research/evidence/$(basename "$src")
mkdir -p "$dst"
cp "$src"/report.md "$src"/test-pg*.log "$dst"/
cp "$src"/upgrade-pg*.log "$dst"/ 2>/dev/null || true
for f in "$src"/pgrx-test-pg*.log; do
  [ -e "$f" ] || continue
  out="$dst/$(basename "$f")"
  sed 's/\x1b\[[0-9;]*m//g' "$f" | grep -E 'running [0-9]+ test|^#[0-9]+ [0-9.]+ test |test result' > "$out" || true
  # A cache hit means the tests did not run in this build: say so.
  if ! grep -q 'test result' "$out"; then
    echo "pgrx-test layer CACHED: not re-run in this build (same inputs as an earlier run)" >> "$out"
  fi
done
# The fuzz job (GitHub Actions only): test results and libFuzzer's summaries.
if [ -e "$src/fuzz.log" ]; then
  grep -E 'test result|corpus inputs|Running `|Done [0-9]+ runs|DONE|SUMMARY|panicked|^warning|^error' "$src/fuzz.log" > "$dst/fuzz.log" || true
fi
echo "$dst"
