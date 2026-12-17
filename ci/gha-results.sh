#!/usr/bin/env bash
# GitHub Actions stand-in for ci/local.sh when Docker cannot build here: turns
# one run of .github/workflows/ci.yml into ci/results/<time>-<commit>-gha<run>/
# with the layout ci/save-evidence.sh reads (report.md, build-pgN.log,
# test-pgN.log, pgrx-test-pgN.log).
#
#   gh api -X POST repos/{owner}/{repo}/actions/workflows/ci.yml/dispatches -f ref=<branch>
#   ./ci/gha-results.sh <run-id>      # once the run has completed
set -euo pipefail
cd "$(dirname "$0")/.."
RUN=${1:?usage: ci/gha-results.sh <run-id>}
REPO=$(gh api "repos/{owner}/{repo}" --jq .full_name)
read -r SHA BRANCH EVENT STATUS CONCL < <(gh api "repos/$REPO/actions/runs/$RUN" \
  --jq '[.head_sha, .head_branch, .event, .status, (.conclusion // "none")] | @tsv')
[ "$STATUS" = completed ] || { echo "run $RUN is $STATUS"; exit 1; }
SHORT=${SHA:0:7}
OUT=ci/results/$(date +%Y%m%d-%H%M%S)-$SHORT-gha$RUN
mkdir -p "$OUT"
declare -A RESULT TIME WARN SERVER
MAJORS=""
while IFS=$'\t' read -r id name concl started completed; do
  if [ "${name#Fuzz}" != "$name" ]; then
    gh api "repos/$REPO/actions/jobs/$id/logs" | sed -E 's/^[0-9T:.-]+Z //' >"$OUT/fuzz.log"
    FUZZ=$([ "$concl" = success ] && echo passed || echo "$concl")
    continue
  fi
  pg=${name#PostgreSQL }
  [ "$pg" = "$name" ] && continue
  MAJORS+=" $pg"
  # Strip the runner's timestamps; split the log at the workflow's steps.
  gh api "repos/$REPO/actions/jobs/$id/logs" | sed -E 's/^[0-9T:.-]+Z //' >"$OUT/job-pg$pg.log"
  awk -v b="$OUT/build-pg$pg.log" -v t="$OUT/test-pg$pg.log" -v p="$OUT/pgrx-test-pg$pg.log" -v u="$OUT/upgrade-pg$pg.log" '
    /^##\[group\]Run docker\/build-push-action/ { n++; f = (n == 1 ? b : n == 2 ? p : "") }
    /^##\[group\]Run \.\/test\/run\.sh/ { f = t }
    /^##\[group\]Run \.\/test\/upgrade\.sh/ { f = u }
    /^##\[group\]Run docker compose logs/ { f = "" }
    f { print > f }' "$OUT/job-pg$pg.log"
  RESULT[$pg]=$([ "$concl" = success ] && echo passed || echo "$concl")
  TIME[$pg]=$(( $(date -d "$completed" +%s) - $(date -d "$started" +%s) ))
  WARN[$pg]=$(grep -cE '^#[0-9]+ [0-9.]+ warning' "$OUT/build-pg$pg.log" 2>/dev/null || true)
  SERVER[$pg]=$(sed -n 's/^== server: //p' "$OUT/test-pg$pg.log" 2>/dev/null | head -1)
done < <(gh api "repos/$REPO/actions/runs/$RUN/jobs" --jq '.jobs[] | [.id, .name, .conclusion, .started_at, .completed_at] | @tsv' | sort -t$'\t' -k2)

{
  echo "# GitHub Actions CI: $SHORT"
  echo
  echo "Run [$RUN](https://github.com/$REPO/actions/runs/$RUN) ($EVENT on \`$BRANCH\`, commit $SHA): $CONCL."
  echo "Runner: ubuntu-24.04, server/client CPU quotas 2/2 (.github/workflows/ci.yml)."
  echo
  echo "| Major | Server | Result | Build warnings | Time |"
  echo "|---|---|---|---:|---:|"
  for pg in $MAJORS; do
    echo "| $pg | ${SERVER[$pg]:-n/a} | ${RESULT[$pg]} | ${WARN[$pg]:-n/a} | ${TIME[$pg]} s |"
  done
  if [ -n "${FUZZ:-}" ]; then
    echo
    echo "Fuzz job (pure-Rust cores, fuzz/README.md): $FUZZ; \`fuzz.log\`."
  fi
  echo
  echo "Logs: \`$OUT/\`"
} >"$OUT/report.md"
cat "$OUT/report.md"
[ "$CONCL" = success ]
