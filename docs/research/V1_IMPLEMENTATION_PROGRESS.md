# pg_kv v1.0 — Implementation Progress

This file is the authoritative record of v1.0 delivery state. Each column is
a separate fact; a later column is never ticked unless the earlier ones are.

- **Implemented**: code written.
- **Built**: compiles with zero warnings on PG 15–18.
- **Tested**: SQL suite and `#[pg_test]` pass on at least one major.
- **Validated 15–18**: `./ci/local.sh 15 16 17 18`, or the GitHub Actions workflow
  (`.github/workflows/ci.yml`, read back with `ci/gha-results.sh`), passed on the exact commit.
- **Committed / Pushed / Merged**: git state of the branch.

## Work items

| Item | Branch | Implemented | Built | Tested | Validated 15–18 | Committed | Pushed | Merged |
|---|---|---|---|---|---|---|---|---|
| 0 research docs | `docs/v1-research` | yes | n/a | n/a | n/a | yes | yes (PR #2) | no |
| 1 conditional SET + locks | `feat/lock-primitives` | yes | yes | yes | yes (3ba519e; results accepted 2026-12-06) | yes | yes | yes (`main` 4bf938d) |
| H1 clock, sweeper, hash seed, UTF-8, memory formula | `fix/ttl-clock-and-sweeper` | yes | yes | yes | yes (dea4bc3) | yes | yes | yes (`main` 4bf938d) |
| P element pool | `refactor/element-pool` | yes | yes | yes | yes (30e29c3) | yes | yes | yes (`main` 4bf938d) |
| 2 Hash | `feat/hash-data-type` | yes | yes | yes | yes (4621f8e) | yes | yes | yes (`main` 4bf938d) |
| 3 Set | `feat/set-data-type` | yes | yes | yes | yes (f9d17fc) | yes | yes | yes (`main` 4bf938d) |
| 4 bytea/jsonb | `feat/binary-json-values` | yes | yes | yes | yes (752e34f) | yes | yes | yes (`main` 4bf938d) |
| 5 observability | `feat/observability` | yes | yes | yes | yes (fe889ce) | yes | yes | yes (`main` 4bf938d) |
| V verify-global | — | no | | | | | | |
| 6A HyperLogLog (+ shared regions) | `feat/hyperloglog` | yes | yes | yes | yes (9e74875, GitHub Actions run 50133455211) | yes | yes | yes (`main`, 2026-12-17) |
| 6B Bloom filter | `feat/bloom-filter` | yes | yes | yes | yes (2b1c93a, GitHub Actions run 50136024021) | yes | yes | yes (`main`, 2026-12-17) |
| 6C Cuckoo filter | `feat/cuckoo-filter` | yes | yes | yes | yes (f92bae4, GitHub Actions run 50137683555) | yes | yes | yes (`main`, 2026-12-17) |
| 6D Count-Min sketch | `feat/count-min-sketch` | yes | yes | yes | yes (ab374fe, GitHub Actions run 50139595866) | yes | yes | yes (`main`, 2026-12-17) |
| 6E Top-K | `feat/topk` | yes | yes | yes | yes (1baf225, GitHub Actions run 50141517613) | yes | yes | yes (`main`, 2026-12-17) |
| 6F Bitmap | `feat/bitmap` | yes | yes | yes | yes (5576fbf, GitHub Actions run 50144444634) | yes | yes | yes (`main`, 2026-12-17) |
| T1 fuzz | `feat/fuzz` | yes | yes | yes (stable replay; libFuzzer 10 min per target, no crash) | yes (4c31062, GitHub Actions run 50149615814) | yes | yes | yes (`main`, 2026-12-17) |
| T2 soak/bench | `feat/soak-bench` | yes | yes | yes (soak 90 s on PG 16 host build) | yes (73c39ef: CI run 50149822856, Benchmark run 50149819393) | yes | yes | yes (`main`, 2026-12-17) |
| M migration guide | `release/1.0.0` | yes | — | — | — | yes | yes | yes (`main`, 2026-12-17) |
| R release 1.0.0 | `release/1.0.0` | yes | yes | yes (PG 16 host: 0.1.0 to 1.0.0 upgrade, catalogs equal a fresh install, functional suites on the updated database) | yes (04e66bd, GitHub Actions run 50151565282; rebased tree identical outside docs) | yes | yes | yes (`main`, 2026-12-17; tag `v1.0.0` not pushed: the session proxy refuses tag pushes) |
| P19 PostgreSQL 19 | `feat/pg19` | yes | yes (0 warnings on 15-19) | yes (pgrx 49/49 and SQL suites on 19.0) | yes (8e86193, GitHub Actions run 50268841789, PG 15-19) | yes | yes | yes (`main`, 2026-12-18) |

## Decisions

| Id | Topic | State |
|---|---|---|
| D1 | `kv.set_nx` / `kv.set_xx` as separate functions | approved 2026-12-06 |
| D1b | lock TTL as `interval` | approved 2026-12-06 |
| D4 | bytea/jsonb: separate `set_bytea`/`get_bytea`/`set_jsonb`/`get_jsonb` | approved 2026-12-06 |
| D6 | HLL p = 14 with an explicit total capacity/memory budget; full region = clear SQL error | approved 2026-12-06 |
| D7 | Hash (50 000 fields) and Set (100 000 members) enabled by default | approved 2026-12-06 |
| D8 | Probabilistic structures: one fixed region per type, capacity GUC default 0, full region = 54000, no eviction | approved 2026-12-07 |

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

### H1, commit dea4bc3 — `./ci/local.sh 15 16 17 18`, 2026-12-06

Evidence: [`evidence/20261206-231417-dea4bc3/`](evidence/20261206-231417-dea4bc3/).

| Major | Server | SQL suite | `#[pg_test]` | Lock mutual exclusion | Rate limit exact | Sweeper vs 16 writers (entries left) | Invalid UTF-8 refused | Build warnings |
|---|---|---|---|---|---|---|---|---|
| 15 | 15.20 | pass | 12/12 | 105 657 / 0 | 1000 | 0 | yes | 0 |
| 16 | 16.16 | pass | 12/12 | 82 598 / 0 | 1000 | 0 | yes | 0 |
| 17 | 17.12 | pass | 12/12 | 86 851 / 0 | 1000 | 0 | yes | 0 |
| 18 | 18.7 | pass | 12/12 ¹ | 76 635 / 0 | 1000 | 0 | yes | 0 |

¹ Docker reused the PG 18 `pgrx-test` layer from `./ci/pgrx-test.sh 18` run
earlier on identical `src/` (12/12, `pgrx-test-pg18-source-run.log`).

All pgbench runs: 0 failed transactions; every `kv.verify()` OK; the smoke
test's memory check (actual segment vs exact formula, README formula within
1%) passed on every major.

H1 review conclusions (clock restart semantics, hashing consistency, sweeper
progress, UTF-8 handling) are in the commit message of dea4bc3 and README.
UTF-8 finding: invalid text never reaches the store; pgrx refuses it while
decoding arguments, with SQLSTATE `XX000` (generic). A cleaner `22021` on
write would need byte-level argument handling in every function; recorded as
debt below.

### P element pool, commit 30e29c3 — `./ci/local.sh 15 16 17 18`, 2026-12-06

Evidence: [`evidence/20261206-233244-30e29c3/`](evidence/20261206-233244-30e29c3/)
(saved with `ci/save-evidence.sh`).

| Major | Server | SQL suite | `#[pg_test]` | Concurrent `kv.verify()` during stress (ok / failed) | Lock mutual exclusion | Rate limit exact | Sweeper (entries left) | Build warnings |
|---|---|---|---|---|---|---|---|---|
| 15 | 15.20 | pass | 15/15 | 11 / 0 | 74 112 / 0 | 1000 | 0 | 0 |
| 16 | 16.16 | pass | 15/15 | 14 / 0 | 83 532 / 0 | 1000 | 0 | 0 |
| 17 | 17.12 | pass | 15/15 | 14 / 0 | 101 055 / 0 | 1000 | 0 | 0 |
| 18 | 18.7 | pass | 15/15 | 15 / 0 | 157 761 / 0 | 1000 | 0 | 0 |

All `#[pg_test]` runs executed in this build (no cache hits). All pgbench
runs: 0 failed transactions. The memory-formula check passed unchanged on
every major (node size and layout are identical to before the refactor).

Pool review (requested before building on it):
- Allocation and reclamation: one free list per pool; `NodeHead::free_next`
  doubles as the in-use marker, so a double free or an oversized element is
  refused instead of corrupting the list or overrunning the node.
- Accounting: `used` per pool; `kv.verify()` checks free + used = nodes, the
  index holds exactly the nodes in use, and (with ≤ 150 shards, holding every
  shard lock) that container counts sum to pool usage with unique owner ids.
- Tests: reclamation on zrem/del/set/expiry/eviction, clean `54000` on a full
  pool, verify under concurrent load.
- Known limit: one LWLock per pool (no striping). Measured contention is
  deferred to the benchmark work (T2); striping would change only `pool.rs`.

### PR 2 Hash, commit 4621f8e — `./ci/local.sh 15 16 17 18`, 2026-12-06

Evidence: [`evidence/20261206-234821-4621f8e/`](evidence/20261206-234821-4621f8e/).

| Major | Server | SQL suite (incl. 20k random ops vs SQL ground truth) | `#[pg_test]` | Concurrent `kv.verify()` (ok / failed) | Lock mutual exclusion | Rate limit exact | Sweeper (entries left) | Build warnings |
|---|---|---|---|---|---|---|---|---|
| 15 | 15.20 | pass | 17/17 | 14 / 0 | 144 644 / 0 | 1000 | 0 | 0 |
| 16 | 16.16 | pass | 17/17 | 14 / 0 | 108 998 / 0 | 1000 | 0 | 0 |
| 17 | 17.12 | pass | 17/17 | 13 / 0 | 96 048 / 0 | 1000 | 0 | 0 |
| 18 | 18.7 | pass | 17/17 | 13 / 0 | 107 051 / 0 | 1000 | 0 | 0 |

All `#[pg_test]` runs executed; all pgbench runs 0 failed transactions.
Memory (D7 check): on a default server `kv.stats().shmem_bytes` =
`pg_shmem_allocations.size` = 89 093 680 bytes, `allocated_size` 80 bytes more
(cache-line alignment); plus `shards + 2` LWLocks of 128 B in PostgreSQL's lock
array. smoke.sql asserts the exact formula, the README formula (< 1 %) and the
allocator overhead (≤ 128 B) on every run.
Finding fixed during validation: `kv.verify()`'s duplicate-id check compared
ids across pools; ids are unique per pool, so it is keyed by (kind, id).

### PR 3 Set, commit f9d17fc — `./ci/local.sh 15 16 17 18`, 2026-12-07

Evidence: [`evidence/20261207-000329-f9d17fc/`](evidence/20261207-000329-f9d17fc/).

| Major | Server | SQL suite (incl. 20k random ops vs SQL ground truth) | `#[pg_test]` | Concurrent `kv.verify()` (ok / failed) | Lock mutual exclusion | Rate limit exact | Sweeper (entries left) | Build warnings |
|---|---|---|---|---|---|---|---|---|
| 15 | 15.20 | pass | 19/19 | 12 / 0 | 90 824 / 0 | 1000 | 0 | 0 |
| 16 | 16.16 | pass | 19/19 | 12 / 0 | 89 026 / 0 | 1000 | 0 | 0 |
| 17 | 17.12 | pass | 19/19 | 15 / 0 | 161 859 / 0 | 1000 | 0 | 0 |
| 18 | 18.7 | pass | 19/19 ¹ | 15 / 0 | 154 266 / 0 | 1000 | 0 | 0 |

¹ Docker layer cache hit; the identical-`src/` run is `pgrx-test-pg18-source-run.log` (19/19).

All pgbench runs: 0 failed transactions. Default memory (D7 final check):
`shmem_bytes` = `pg_shmem_allocations.size` = 99 227 100 bytes,
`allocated_size` 99 227 136 (36 B alignment), plus `shards + 3` LWLocks.

### PR 4 bytea/jsonb, commit 752e34f — `./ci/local.sh 15 16 17 18`, 2026-12-07

Evidence: [`evidence/20261207-001607-752e34f/`](evidence/20261207-001607-752e34f/).

| Major | Server | SQL suite (typed.sql incl.) | `#[pg_test]` | Concurrent `kv.verify()` (ok / failed) | Lock mutual exclusion | Rate limit exact | Sweeper (entries left) | Build warnings |
|---|---|---|---|---|---|---|---|---|
| 15 | 15.20 | pass | 21/21 | 15 / 0 | 114 910 / 0 | 1000 | 0 | 0 |
| 16 | 16.16 | pass | 21/21 | 15 / 0 | 153 530 / 0 | 1000 | 0 | 0 |
| 17 | 17.12 | pass | 21/21 | 15 / 0 | 124 136 / 0 | 1000 | 0 | 0 |
| 18 | 18.7 | pass | 21/21 ¹ | 15 / 0 | 154 281 / 0 | 1000 | 0 | 0 |

¹ Docker layer cache hit; the identical-`src/` run is `pgrx-test-pg18-source-run.log` (21/21).

All pgbench runs (now including readers racing kind-changing bytea/jsonb
writers): 0 failed transactions.

### PR 5 observability, commit fe889ce — `./ci/local.sh 15 16 17 18`, 2026-12-07

Evidence: [`evidence/20261207-002932-fe889ce/`](evidence/20261207-002932-fe889ce/).

| Major | Server | SQL suite (stats.sql incl.) | `#[pg_test]` | Concurrent `kv.verify()` (ok / failed) | Lock mutual exclusion | Rate limit exact | Sweeper (entries left) | Build warnings |
|---|---|---|---|---|---|---|---|---|
| 15 | 15.20 | pass | 22/22 | 14 / 0 | 145 250 / 0 | 1000 | 0 | 0 |
| 16 | 16.16 | pass | 22/22 | 13 / 0 | 139 563 / 0 | 1000 | 0 | 0 |
| 17 | 17.12 | pass | 22/22 | 14 / 0 | 147 586 / 0 | 1000 | 0 | 0 |
| 18 | 18.7 | pass | 22/22 ¹ | 15 / 0 | 123 491 / 0 | 1000 | 0 | 0 |

¹ Docker layer cache hit; the identical-`src/` run is `pgrx-test-pg18-source-run.log` (22/22).

All pgbench runs: 0 failed transactions. Not tested end to end: scraping with a
running `postgres_exporter` (the queries in its YAML are executed verbatim by
`test/stats.sql`, but the exporter image was not run).

### 6A HyperLogLog, commit 9e74875 — GitHub Actions, 2026-12-17

Evidence: [`evidence/20261217-191442-9e74875-gha50133455211/`](evidence/20261217-191442-9e74875-gha50133455211/)
(run [50133455211](https://github.com/Murat7Ay/pg_kv/actions/runs/50133455211), `workflow_dispatch` on
`feat/hyperloglog`; read back with `ci/gha-results.sh`, saved with `ci/save-evidence.sh`).

The cloud session's Docker cannot reach the Debian, PGDG and rustup hosts the
image build needs, so this item was validated on GitHub Actions: the same
Dockerfile, `test/run.sh` and `pgrx-test` target as `./ci/local.sh`, on
ubuntu-24.04 runners with the same 2/2 CPU quotas.

| Major | Server | SQL suite (hll.sql incl.) | `#[pg_test]` | Concurrent `kv.verify()` (ok / failed) | Lock mutual exclusion | Rate limit exact | Sweeper (entries left) | HLL concurrent = sequential | Build warnings |
|---|---|---|---|---|---|---|---|---|---|
| 15 | 15.20 | pass | 27/27 | 21 / 0 | 466 654 / 0 | 1000 | 0 | 4991 = 4991 | 0 |
| 16 | 16.16 | pass | 27/27 | 18 / 0 | 272 230 / 0 | 1000 | 0 | 4991 = 4991 | 0 |
| 17 | 17.12 | pass | 27/27 | 22 / 0 | 477 666 / 0 | 1000 | 0 | 4991 = 4991 | 0 |
| 18 | 18.7 | pass | 27/27 | 21 / 0 | 468 611 / 0 | 1000 | 0 | 4991 = 4991 | 0 |

Every major compiled pg_kv in this run and ran its `#[pg_test]` tests (no
layer cache hits for the tests). All pgbench runs: 0 failed transactions.

### 6B Bloom filter, commit 2b1c93a — GitHub Actions, 2026-12-17

Evidence: [`evidence/20261217-192315-2b1c93a-gha50136024021/`](evidence/20261217-192315-2b1c93a-gha50136024021/)
(run [50136024021](https://github.com/Murat7Ay/pg_kv/actions/runs/50136024021), `workflow_dispatch` on `feat/bloom-filter`).

Before validation the suite was run once on the WIP commit against a host
build on PostgreSQL 16.16 (Ubuntu): every new Bloom test (`bloom.sql`,
`bloom_stress.sql`, `bloom_concurrency.sql`, the Bloom parts of `limits.sql`,
`defaults.sql`, `smoke.sql`, `stats.sql`) passed unchanged, so the squash
changed only the commit message.

| Major | Server | SQL suite (bloom.sql incl.) | `#[pg_test]` | Concurrent `kv.verify()` (ok / failed) | Lock mutual exclusion | Rate limit exact | Sweeper (entries left) | HLL concurrent = sequential | Bloom concurrent (present of 5000 / counted) | Build warnings |
|---|---|---|---|---|---|---|---|---|---|---|
| 15 | 15.20 | pass | 31/31 | 19 / 0 | 330 440 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4995 | 0 ¹ |
| 16 | 16.16 | pass | 31/31 | 21 / 0 | 480 285 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4997 | 0 ¹ |
| 17 | 17.12 | pass | 31/31 | 19 / 0 | 359 490 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4992 | 0 ¹ |
| 18 | 18.7 | pass | 31/31 | 19 / 0 | 278 819 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4995 | 0 ¹ |

¹ The image's release build was a layer-cache hit: an earlier run
(50134981522, cancelled after its builds when the branch was rebased) had
compiled the identical `src/` of fdff81a with 0 warnings on every major
(`build-pgN-source-run.log`). This run's `pgrx-test` builds compiled pg_kv on
every major with 0 warnings and ran all 31 tests. All pgbench runs: 0 failed
transactions.

### 6C Cuckoo filter, commit f92bae4 — GitHub Actions, 2026-12-17

Evidence: [`evidence/20261217-193323-f92bae4-gha50137683555/`](evidence/20261217-193323-f92bae4-gha50137683555/)
(run [50137683555](https://github.com/Murat7Ay/pg_kv/actions/runs/50137683555), `workflow_dispatch` on `feat/cuckoo-filter`).

| Major | Server | SQL suite (cuckoo.sql incl.) | `#[pg_test]` | Concurrent `kv.verify()` (ok / failed) | Lock mutual exclusion | Rate limit exact | Sweeper (entries left) | HLL concurrent = sequential | Bloom concurrent (present / counted) | Cuckoo concurrent (present of 3000 / items) | Build warnings |
|---|---|---|---|---|---|---|---|---|---|---|---|
| 15 | 15.20 | pass | 37/37 | 19 / 0 | 468 213 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4994 | 3000 / 3000 | 0 |
| 16 | 16.16 | pass | 37/37 | 17 / 0 | 216 499 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4998 | 3000 / 3000 | 0 |
| 17 | 17.12 | pass | 37/37 | 20 / 0 | 338 334 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4996 | 3000 / 3000 | 0 |
| 18 | 18.7 | pass | 37/37 | 21 / 0 | 471 853 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4996 | 3000 / 3000 | 0 |

Every major compiled pg_kv (release and `pg_test` builds, 0 warnings) and ran
all 37 `#[pg_test]` tests in this run. All pgbench runs: 0 failed transactions.
Finding fixed during implementation: the draft's unit test
`add_exists_delete_count` never deleted `i0` and expected an empty filter.

### 6D Count-Min sketch, commit ab374fe — GitHub Actions, 2026-12-17

Evidence: [`evidence/20261217-194314-ab374fe-gha50139595866/`](evidence/20261217-194314-ab374fe-gha50139595866/)
(run [50139595866](https://github.com/Murat7Ay/pg_kv/actions/runs/50139595866), `workflow_dispatch` on `feat/count-min-sketch`).

| Major | Server | SQL suite (cms.sql incl.) | `#[pg_test]` | Concurrent `kv.verify()` (ok / failed) | Lock mutual exclusion | Rate limit exact | Sweeper (entries left) | HLL concurrent = sequential | Bloom concurrent | Cuckoo concurrent | Count-Min concurrent (sketch total = recorded, exact estimates) | Build warnings |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 15 | 15.20 | pass | 41/41 | 20 / 0 | 451 100 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4994 | 3000 / 3000 | 957 542 = 957 542, 100/100 | 0 |
| 16 | 16.16 | pass | 41/41 | 22 / 0 | 465 875 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4995 | 3000 / 3000 | 978 182 = 978 182, 100/100 | 0 |
| 17 | 17.12 | pass | 41/41 | 20 / 0 | 479 497 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4996 | 3000 / 3000 | 976 183 = 976 183, 100/100 | 0 |
| 18 | 18.7 | pass | 41/41 | 20 / 0 | 347 394 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4997 | 3000 / 3000 | 693 799 = 693 799, 100/100 | 0 |

Every major compiled pg_kv (release and `pg_test` builds, 0 warnings) and ran
all 41 `#[pg_test]` tests. `cms.sql`: 1 000 items of a skewed 20 000-increment
stream, no underestimate, none past the 0.1 % bound. All pgbench runs: 0
failed transactions.

### 6E Top-K, commit 1baf225 — GitHub Actions, 2026-12-17

Evidence: [`evidence/20261217-195759-1baf225-gha50141517613/`](evidence/20261217-195759-1baf225-gha50141517613/)
(run [50141517613](https://github.com/Murat7Ay/pg_kv/actions/runs/50141517613), `workflow_dispatch` on `feat/topk`).

| Major | Server | SQL suite (topk.sql incl.) | `#[pg_test]` | Concurrent `kv.verify()` (ok / failed) | Lock mutual exclusion | Rate limit exact | Sweeper (entries left) | HLL concurrent = sequential | Bloom concurrent | Cuckoo concurrent | Count-Min concurrent | Top-K concurrent (top 5, counts within 10 % below truth) | Build warnings |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 15 | 15.20 | pass | 45/45 | 20 / 0 | 416 081 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4997 | 3000 / 3000 | 828 779 = 828 779, 100/100 | h1–h5 in order | 0 |
| 16 | 16.16 | pass | 45/45 | 20 / 0 | 449 001 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4995 | 3000 / 3000 | 939 876 = 939 876, 100/100 | h1–h5 in order | 0 |
| 17 | 17.12 | pass | 45/45 | 22 / 0 | 479 476 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4997 | 3000 / 3000 | 966 078 = 966 078, 100/100 | h1–h5 in order | 0 |
| 18 | 18.7 | pass | 45/45 | 22 / 0 | 466 363 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4996 | 3000 / 3000 | 945 497 = 945 497, 100/100 | h1–h5 in order | 0 |

Every major compiled pg_kv (release and `pg_test` builds, 0 warnings) and ran
all 45 `#[pg_test]` tests. All pgbench runs: 0 failed transactions.

### 6F Bitmap, commit 5576fbf — GitHub Actions, 2026-12-17

Evidence: [`evidence/20261217-200938-5576fbf-gha50144444634/`](evidence/20261217-200938-5576fbf-gha50144444634/)
(run [50144444634](https://github.com/Murat7Ay/pg_kv/actions/runs/50144444634), `workflow_dispatch` on `feat/bitmap`).

| Major | Server | SQL suite (bitmap.sql incl.) | `#[pg_test]` | Concurrent `kv.verify()` (ok / failed) | Lock mutual exclusion | Rate limit exact | Sweeper (entries left) | HLL concurrent = sequential | Bloom concurrent | Cuckoo concurrent | Count-Min concurrent | Top-K concurrent | Bitmap concurrent (bits set = offsets recorded) | Build warnings |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 15 | 15.20 | pass | 49/49 | 17 / 0 | 208 509 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4993 | 3000 / 3000 | 369 391 = 369 391, 100/100 | h1–h5 in order | 26 383 = 26 383, 80 000/80 000 agree | 0 |
| 16 | 16.16 | pass | 49/49 | 21 / 0 | 454 276 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4995 | 3000 / 3000 | 949 017 = 949 017, 100/100 | h1–h5 in order | 26 405 = 26 405, 80 000/80 000 agree | 0 |
| 17 | 17.12 | pass | 49/49 | 19 / 0 | 370 484 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4996 | 3000 / 3000 | 742 613 = 742 613, 100/100 | h1–h5 in order | 26 258 = 26 258, 80 000/80 000 agree | 0 |
| 18 | 18.7 | pass | 49/49 | 20 / 0 | 278 499 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4993 | 3000 / 3000 | 543 078 = 543 078, 100/100 | h1–h5 in order | 26 202 = 26 202, 80 000/80 000 agree | 0 |

Every major compiled pg_kv (release and `pg_test` builds, 0 warnings) and ran
all 49 `#[pg_test]` tests. `bitmap.sql`: Redis' documented examples, 3 000
random `kv.setbit` calls and 800 random `kv.bitcount` / `kv.bitpos` ranges in
both units match SQL ground truth. All pgbench runs: 0 failed transactions.

### T1 fuzz harness, commit 4c31062 — GitHub Actions and a local campaign, 2026-12-17

Evidence: [`evidence/20261217-203503-4c31062-gha50149615814/`](evidence/20261217-203503-4c31062-gha50149615814/)
(run [50149615814](https://github.com/Murat7Ay/pg_kv/actions/runs/50149615814)) and
[`evidence/20261217-fuzz-campaign-local/`](evidence/20261217-fuzz-campaign-local/).

- Fuzz job: the stable replay passed (corpus plus 3 000 seeded inputs per target, 7 targets, and the cores' 15 unit
  tests), then libFuzzer ran 60 s per target with no crash: hll 9 539 runs, bloom 337 498, cuckoo 94 117, cms 562 024,
  topk 32 613, bitmap 5 926 354, check 1 003 737. No compiler warning in the fuzz crate.
- PostgreSQL 15-18: SQL suite pass and `#[pg_test]` 49/49 on every major. The extension's build layers were cache hits:
  `src/` is identical to 5576fbf, which compiled with 0 warnings in run 50144444634.
- Local campaign: 600 s per target, AddressSanitizer on, no crash (see its README for runs and coverage). Five planted
  mutants in the cores were caught by the stable replay; one that no stated guarantee can observe was not.

### T2 soak, latency percentiles, benchmarks, regression check, commit 73c39ef — GitHub Actions, 2026-12-17

Evidence: [`evidence/20261217-202621-73c39ef-bench-gha50149819393/`](evidence/20261217-202621-73c39ef-bench-gha50149819393/)
(Benchmark run [50149819393](https://github.com/Murat7Ay/pg_kv/actions/runs/50149819393): `bench.md`, `regress.md`,
`soak.md`). CI run [50149822856](https://github.com/Murat7Ay/pg_kv/actions/runs/50149822856) on the same commit
passed on PostgreSQL 15-18 (it changes no extension code; the suite is unchanged).

- Benchmark (PG 18.7, Redis 8.12.2, Valkey 8.1.13, 2+2 CPUs): pg_kv 1.5-2.3x an UNLOGGED table, 4-24 % behind Redis /
  Valkey on SET/GET/INCR/PFADD, 22-30 % on ZADD (single sorted-set lock: p99 0.84 ms). Server-side cost 2.1 us/op
  against 5.8-9.1 us for the table. The 2-CPU client probably bounds every store on this runner.
- Regression check against v0.1.0 (same runner, alternating rounds): SET -1.4 %, GET -0.9 %, INCR -1.7 %,
  ZADD -2.0 % throughput; server-side cost +0.2 / -2.2 / +0.9 %. No operation past the 10 % threshold, so there was no
  regression to investigate.
- Soak, 1800 s, 32 clients, every data type: 96 668 039 transactions, 0 failed; kv.verify() 333 ok / 0 failed; lowest
  minute 52 337 tps against a median of 53 315; latency p50 0.246, p99 1.334, p99.9 52.1 ms (kv.verify() every 5 s
  holds all shard locks); everything freed by kv.flush(); kv.verify() clean on the empty store.
- Finding fixed afterwards: the report's memory line compared the 305 s sample with one taken at 1832 s, after
  pgbench had closed its connections (171 104 -> 24 060 kB, a meaningless pass). Under load the samples go from
  171 104 kB (305 s) to 171 292 kB (1771 s): +188 kB in 25 minutes, so no backend memory growth. `test/soak.sh` now
  takes every sample while the load runs (checked with a 75 s local run: last sample at 63 s, +164 kB). The fix
  touches only the soak script, which CI does not run; the extension and the suite are those of 73c39ef.

### R: release 1.0.0 (GitHub Actions run 50151565282, commit 04e66bd)

Evidence: `docs/research/evidence/20261217-205244-04e66bd-gha50151565282/`. The released
commit is 04e66bd rebased onto `feat/soak-bench`; `git diff 04e66bd` outside `README.md`,
`docs/research` and `test/soak.sh` is empty, so the extension, SQL and tests are the
validated ones.

| Major | Server | Result | pgrx | Build warnings | Upgrade 0.1.0 to 1.0.0 |
|---|---|---|---:|---:|---|
| 15 | 15.20 | pass | 49/49 | 0 | catalogs = fresh install (80 functions), 13 suites OK, verify OK |
| 16 | 16.16 | pass | 49/49 | 0 | catalogs = fresh install (80 functions), 13 suites OK, verify OK |
| 17 | 17.12 | pass | 49/49 | 0 | catalogs = fresh install (80 functions), 13 suites OK, verify OK |
| 18 | 18.7 | pass | 49/49 | 0 | catalogs = fresh install (80 functions), 13 suites OK, verify OK |

Fuzz job (stable replay + libFuzzer 60 s per target): passed.


### P19: PostgreSQL 19 (GitHub Actions run 50268841789, commit 8e86193)

Evidence: `docs/research/evidence/20261218-095358-8e86193-gha50268841789/`. pgrx 0.19.3 to 0.19.5 (bindings from
PostgreSQL 19.0 instead of 19beta4); no source change. PostgreSQL 15-18 rerun with the new
pgrx: all pass, and the 0.1.0 to 1.0.0 upgrade test passes on each (catalogs equal a fresh
install, 80 functions). On 19 the upgrade test is not applicable (0.1.0 was never built for
19) and reports SKIPPED. Fuzz job passed.

| Major | Server | SQL suite | `#[pg_test]` | Concurrent `kv.verify()` (ok / failed) | Lock mutual exclusion | Rate limit exact | Sweeper (entries left) | HLL concurrent = sequential | Bloom concurrent | Cuckoo concurrent | Count-Min concurrent | Top-K concurrent | Bitmap concurrent (bits set = offsets recorded) | Build warnings |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 15 | 15.20 | pass | 49/49 | 19 / 0 | 451 622 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4992 | 3000 / 3000 | 926410 = 926410, 100/100 exact | h1,h2,h3,h4,h5 (t) | 0 |
| 16 | 16.16 | pass | 49/49 | 21 / 0 | 464 791 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4998 | 3000 / 3000 | 948599 = 948599, 100/100 exact | h1,h2,h3,h4,h5 (t) | 0 |
| 17 | 17.12 | pass | 49/49 | 20 / 0 | 333 859 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4997 | 3000 / 3000 | 565510 = 565510, 100/100 exact | h1,h2,h3,h4,h5 (t) | 0 |
| 18 | 18.7 | pass | 49/49 | 20 / 0 | 335 515 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4995 | 3000 / 3000 | 564840 = 564840, 100/100 exact | h1,h2,h3,h4,h5 (t) | 0 |
| 19 | 19.0 | pass | 49/49 | 20 / 0 | 331 477 / 0 | 1000 | 0 | 4991 = 4991 | 5000 / 4996 | 3000 / 3000 | 562484 = 562484, 100/100 exact | h1,h2,h3,h4,h5 (t) | 0 |

## Parking note (2026-12-17)

Work moved to a cloud session. `main` was fast-forwarded to `feat/observability`
(4bf938d), the last commit validated on PostgreSQL 15-18. Next steps, in order:

1. `feat/hyperloglog` (9e74875): finish `./ci/local.sh 15 16 17 18` (a local run was in
   progress at parking time), save the evidence (`ci/save-evidence.sh`), record it here.
2. `feat/bloom-filter`: run `PG_MAJOR=18 ./test/run.sh` (bloom.sql, bloom_stress.sql,
   bloom_concurrency.sql, limits/defaults/smoke/stats updates are untested), fix,
   squash the WIP commit into one feature commit, validate 15-18, record evidence.
3. 6C Cuckoo: move `docs/research/drafts/cuckoo.rs` to `src/cuckoo.rs`, wire it like
   Bloom (RegionKind::Cuckoo, `pg_kv.max_cuckoo_filters` default 0,
   `pg_kv.cuckoo_filter_bytes`), `kv.cf_reserve/cf_add/cf_addnx/cf_exists/cf_del/cf_count/cf_info`.
4. 6D Count-Min, 6E Top-K, 6F Bitmap, T1, T2, migration docs, release 1.0.0.

Steps 1 and 2 were done in the cloud session (results above).

Decision taken 2026-12-17 (6D, Redis behaviour): `kv.cms_incrby` on a missing key raises
`42704` (undefined_object) instead of creating a sketch, because a sketch's dimensions are
a choice; `kv.cms_query` on a missing key returns 0.

Decision taken 2026-12-17 (6E): `kv.topk_add` / `kv.topk_incrby` on a missing key raise
`42704`, as `kv.cms_incrby` does (Redis behaviour). Top-K items are bounded by
`pg_kv.max_topk_item_bytes` (default 64), fixed per structure at reserve time.
`kv.stats()` became a SQL function over `kv._stats_base()` and `kv._stats_regions()`
because pgrx returns at most 32 columns from one function; columns and order unchanged.

Decision recorded 2026-12-17: `kv.bf_reserve` on an existing key of any kind raises
`42710` (duplicate_object), as Redis' "item exists" (user confirmed).

## Technical debt

- Non-UTF-8 text arguments are refused by pgrx with `XX000` rather than `22021` (H1 finding).
- Verify gaps (orphaned pool nodes): addressed in P (global accounting in `kv.verify()`).
