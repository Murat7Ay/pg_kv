# pg_kv v1.0 — Implementation Progress

Status legend: **done** (merged), **in review** (PR open), **local** (tested
locally only), **planned**, **blocked**.

## PRs

| PR | Branch | Status | Local CI (PG 15–18) | GitHub CI | Link |
|---|---|---|---|---|---|
| 0 research docs | `docs/v1-research` | in review | n/a (docs only) | — | — |
| 1 conditional SET + locks | `feat/lock-primitives` | planned | — | — | — |

## Open decisions

See `V1_IMPLEMENTATION_PLAN.md` §4. Needing approval now: none blocking PR 1
(D1/D1b/D1c are implemented in PR 1 and open for review there).

## Technical debt

- Audit risks R3–R7 (clock, sweeper, hash seed, UTF-8, verify gaps): planned H1 / V.
- README memory formula understates usage by the 4/3 load factor.
- No `#[pg_test]` / fuzz harness yet (T1).

## Test results log

_None yet._
