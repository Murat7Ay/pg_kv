# pg_kv v1.0 — Implementation Progress

This file is the authoritative record of v1.0 delivery state. Each column is
a separate fact; a later column is never ticked unless the earlier ones are.

- **Implemented**: code written.
- **Built**: compiles with zero warnings on PG 15–18.
- **Tested**: SQL suite and `#[pg_test]` pass on at least one major.
- **Validated 15–18**: `./ci/local.sh 15 16 17 18` passed on the exact commit.
- **Committed / Pushed / Merged**: git state of the branch.

## Work items

| Item | Branch | Implemented | Built | Tested | Validated 15–18 | Committed | Pushed | Merged |
|---|---|---|---|---|---|---|---|---|
| 0 research docs | `docs/v1-research` | yes | n/a | n/a | n/a | yes | yes (PR #2) | no |
| 1 conditional SET + locks | `feat/lock-primitives` | yes | yes | yes | yes (3ba519e; results accepted 2026-12-06) | yes | **no** (awaiting authorization) | no |
| H1 clock, sweeper, hash seed, UTF-8, memory formula | `fix/ttl-clock-and-sweeper` | yes | no | no | no | no | no | no |
| P element pool | — | no | | | | | | |
| 2 Hash | — | no | | | | | | |
| 3 Set | — | no | | | | | | |
| 4 bytea/jsonb | — | no (D4 approved) | | | | | | |
| 5 observability | — | no | | | | | | |
| V verify-global | — | no | | | | | | |
| 6A–6F probabilistic | — | no (D6 approved) | | | | | | |
| T1 fuzz, T2 soak/bench | — | no | | | | | | |
| R release 1.0.0 | — | no | | | | | | |

## Decisions

| Id | Topic | State |
|---|---|---|
| D1 | `kv.set_nx` / `kv.set_xx` as separate functions | approved 2026-12-06 |
| D1b | lock TTL as `interval` | approved 2026-12-06 |
| D4 | bytea/jsonb: separate `set_bytea`/`get_bytea`/`set_jsonb`/`get_jsonb` | approved 2026-12-06 |
| D6 | HLL p = 14 with an explicit total capacity/memory budget; full region = clear SQL error | approved 2026-12-06 |
| D7 | Hash (50 000 fields) and Set (100 000 members) enabled by default | approved 2026-12-06 |

## Test results log

### PR 1, commit 3ba519e — `./ci/local.sh 15 16 17 18`, 2026-12-06

Evidence: [`evidence/20261206-224613-3ba519e/`](evidence/20261206-224613-3ba519e/) (report, full SQL/load test log per major, pgrx test-result lines; full build logs stay local in `ci/results/`).

| Major | Server | SQL suite | `#[pg_test]` | Lock mutual exclusion (acquisitions / violations) | Rate limit exact (allowed of 1000) | Stress verify | Build warnings |
|---|---|---|---|---|---|---|---|
| 15 | 15.20 | pass | 11/11 pass | 85 395 / 0 | 1000 | OK | 0 |
| 16 | 16.16 | pass | 11/11 pass | 87 675 / 0 | 1000 | OK | 0 |
| 17 | 17.12 | pass | 11/11 pass | 96 414 / 0 | 1000 | OK | 0 |
| 18 | 18.7 | pass | 11/11 pass ¹ | 68 615 / 0 | 1000 | OK | 0 |

¹ The PG 18 `pgrx-test` Docker layer was a cache hit: it had run and passed
(11/11) earlier the same evening on identical inputs, so the run did not
execute it again.

All pgbench runs: 0 failed transactions.

## Technical debt

- Audit risks R3–R7 (clock, sweeper, hash seed, UTF-8, verify gaps): addressed in H1, not yet validated.
- README memory formula understates usage by the 4/3 load factor: fixed in H1.
- No fuzz harness yet (T1).
