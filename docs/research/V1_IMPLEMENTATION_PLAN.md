# pg_kv v1.0 — Implementation Plan

Companion to `V1_ARCHITECTURE_AUDIT.md`. Status is tracked in
`V1_IMPLEMENTATION_PROGRESS.md`.

## 1. Guiding decisions

- **One pgrx crate, more modules.** A workspace adds build and packaging cost with no
  benefit while every structure shares one segment, one lock tranche and one SQL
  schema. Each structure gets its own module (`store`, `zset`, `bucket`, `lock`,
  `hash`, `set`, `pool`, `hll`, …) with a narrow `impl Kv` surface. `lib.rs` keeps
  only SQL glue; SQL wrappers move to `src/sql/<type>.rs` once `lib.rs` grows past
  what is reviewable.
- **Fixed-size storage only.** Variable-size storage stays out of v1.0.
- **Errors under a lock are values (`KvError`), raised after the guard drops.**
  Every new operation follows this.
- **Lock order:** shard locks in ascending index → pool/structure locks. A
  multi-key operation (`pfmerge`) locks its shards in ascending order, deduplicated.
- **Tests:** the SQL + pgbench suite in `test/run.sh` is the contract (it already
  runs on PG 15–18 in CI and asserts SQLSTATEs). Each PR adds a `test/<feature>.sql`,
  a pgbench concurrency script where concurrency matters, and `kv.verify()` checks.
  `#[pg_test]` needs server binaries in the build image; it is added in the
  test-infrastructure PR (T1) rather than duplicated per feature.
- **Backward compatibility:** no existing signature or return type changes.

## 2. PR sequence

| PR | Branch | Depends on | Content |
|---|---|---|---|
| 0 | `docs/v1-research` | — | This plan, audit, progress tracker |
| 1 | `feat/lock-primitives` | 0 | `kv.set_nx`, `kv.set_xx`, `kv.lock`, `kv.unlock`, `kv.extend`; pinned entries; fallible insert |
| H1 | `fix/ttl-clock-and-sweeper` | 1 | Monotonic clock, incremental sweeper, seeded key hash, UTF-8 validation |
| P | `refactor/element-pool` | 1 | Generic fixed-size element pool + (container, member) index, lock stripes; zset moved onto it with no behaviour change |
| 2 | `feat/hash-data-type` | P | `hset hget hdel hgetall hincrby hlen hexists` |
| 3 | `feat/set-data-type` | P | `sadd srem sismember smembers scard` |
| 4 | `feat/binary-json-values` | 1 | `bytea` / `jsonb` values (API decision D4 first) |
| 5 | `feat/observability` | 2, 3 | Extended `kv.stats()`, per-type counts, reset, exporter example |
| V | `feat/verify-global` | P | All-locks verify mode: pool usage = Σ container sizes, no orphans |
| 6A–6F | `feat/hyperloglog`, `feat/bloom-filter`, `feat/cuckoo-filter`, `feat/count-min-sketch`, `feat/topk`, `feat/bitmap` | 1 | One structure per PR |
| T1 | `test/pgrx-and-fuzz` | P | Pure-Rust core over a heap buffer for cargo-fuzz; `#[pg_test]` harness |
| T2 | `bench/soak-and-compare` | 5 | Soak test, latency percentiles, Redis/Valkey/UNLOGGED comparison |
| R | `release/1.0.0` | all | Version bump, `pg_kv--0.1.0--1.0.0.sql`, upgrade tests, CHANGELOG, migration guide |

H1, V and T1 are additions to the requested roadmap: they fix risks R3–R7 from the
audit and supply the infrastructure the fuzzing requirement needs.

## 3. Per-PR design

### PR 1 — Conditional SET and lock primitives

SQL API (new functions only; `kv.set` is unchanged):

| Function | Returns | Semantics |
|---|---|---|
| `kv.set_nx(key, value, ttl interval = NULL)` | bool | Set only if no live key exists (any kind). Redis `SET NX` |
| `kv.set_xx(key, value, ttl interval = NULL)` | bool | Set only if a live key exists (any kind except a live lock, which raises `55006`) |
| `kv.lock(key, token, ttl interval)` | bool | Create a lock if no live key exists |
| `kv.unlock(key, token)` | bool | Delete the lock only if the token matches |
| `kv.extend(key, token, ttl interval)` | bool | Reset the TTL only if the token matches |
| `kv.force_unlock(key)` | bool | Owner-only break-glass |

#### Lock integrity: every mutation path

The first version stored locks as strings with a "pinned" flag. The audit of every
write path showed it did not protect ownership:
- `kv.set`, `kv.set_xx` and `kv.del` replaced or removed a lock without the token.
- `kv.expire(key, interval)` re-timed it.
- `kv.expire(key, NULL)` made it permanent *and* evictable.

Locks are now a separate kind (`KIND_LOCK`), and every write path checks for it:

| Path | Live lock | Expired lock |
|---|---|---|
| `lock` | false | replaced in place by the new lock (quota checked) |
| `unlock` / `extend` | acts only for the token | false |
| `force_unlock` | removes | false |
| `set`, `set_xx`, `del`, `expire` | `55006`, nothing changes | treated as missing (`set` overwrites, `del` removes and returns false) |
| `set_nx` | false | overwrites |
| `incr`, `zadd`, `zincrby`, `zrem`, `rate_limit` | `42809` | treated as missing |
| `get`, `ttl` | read token / TTL | missing |
| sweeper, insert-time purge, `kv.lock` purge | not touched | reclaimed |
| eviction | never chosen | never chosen (it is reclaimed by the purge that precedes eviction) |
| `flush` (owner-only) | removed | removed |

Invariants checked by `kv.verify()`:
- a lock has `expire_at != 0` and a non-empty token;
- `Shard.locks` equals the number of lock slots;
- `locks ≤ lock_cap_per_shard` and `count ≤ cap_per_shard`.

#### Capacity
- `lock_cap_per_shard = cap_per_shard × pg_kv.lock_shard_percent / 100`, clamped to
  `[1, cap_per_shard − 1]`, default 50 %. A full shard therefore always contains
  evictable entries, so `kv.set` and every other ordinary insert keep the 0.1.0
  guarantee that they never fail for lack of room.
  (`insert_new` still returns `Result`, with a defensive `ShardFull`.)
- `kv.lock` refuses with `54000` when the shard is at its quota *after* purging
  expired entries of that shard. Expired locks therefore never keep holding the
  quota, even if the sweeper is not running. A lock cannot become permanent:
  `expire` refuses locks, and `extend` requires a positive TTL.
- Observability: `kv.stats()` columns `locks` (gauge, includes expired
  not-yet-reclaimed), `locks_fullest_shard` (gauge), `lock_capacity_per_shard`
  (constant), `lock_rejections` (counter). Alert on
  `locks_fullest_shard / lock_capacity_per_shard`.

#### Concurrency
Each operation is one critical section on the key's shard (exclusive LWLock); the
clock is read after the lock is held. Only one shard lock is held at a time, and
the sorted-set lock is taken only after it (when an expired sorted set is
replaced), so the lock order is unchanged. Races with expiry, the sweeper (same
lock), eviction (skips locks) and other writers (refused) cannot break exclusion.

#### Tests
- SQL: `test/locks.sql` (functional, every refused path with its SQLSTATE, ACL of `force_unlock`).
- Mutual exclusion: `test/lock_concurrency*.sql` (32 clients).
- Stress: `test/lock_stress.sql`.
- Quota and reclamation on the tiny-limits server: `test/limits.sql`.
- pgrx: 11 `#[pg_test]` in `src/tests.rs`, including deterministic on-demand
  reclamation with the sweeper off.

#### API trade-offs (D1, D1b)

**NX/XX as separate functions vs options on `kv.set`.** The ways to add options to `kv.set` all have costs:
- *Defaulted parameter on a new overload* (`kv.set(k, v, ttl DEFAULT NULL, mode text DEFAULT NULL)`
  next to the existing one): every 2- and 3-argument call matches both overloads, so
  PostgreSQL rejects existing calls with "function kv.set(...) is not unique". This breaks
  every current caller.
- *Mode as a required 4th argument* (`kv.set(k, v, ttl, mode)` returning boolean,
  existing 3-argument function kept): existing calls keep resolving correctly. But the
  conditional form must always spell a TTL (`kv.set(k, v, NULL, 'nx')`), the function
  returns `void` or `boolean` depending on the argument count, and a mode string is
  validated only at run time (`'nx'`, `'NX'`, typos). The NX+XX conflict needs a run-time
  error.
- *Changing `kv.set` itself* to return boolean with a `mode` parameter: the return
  type cannot change with `CREATE OR REPLACE`. The upgrade script would have to `DROP`
  `kv.set`, which breaks views and `SECURITY DEFINER` wrappers that depend on it, and the
  .NET client's typed reader.
- *Separate functions* (chosen): there is no overload resolution at all, the return type
  is a plain boolean, and NX+XX together cannot even be expressed. Redis users map
  `SET k v NX` → `kv.set_nx(k, v)` directly. The cost is two more function names.

Recommendation: keep `kv.set_nx` / `kv.set_xx`. **Approved as the final API.**

**`interval` vs `ttl_ms bigint` for lock TTLs.** Every existing TTL parameter
(`kv.set`, `kv.expire`, `kv.rate_limit`'s `per`) is an `interval`, and `kv.ttl`
returns milliseconds, like Redis `PTTL`. Choosing `interval` for locks:
- Consistent with the rest of the API, so one type serves every TTL argument.
- Self-describing: `interval '30 seconds'` cannot be mistaken for seconds vs ms. A bare
  `30000` can.
- Callers with milliseconds write `30000 * interval '1 ms'` or `make_interval(secs => ms / 1000.0)`.
  Drivers map `TimeSpan`/`Duration` to `interval` natively (Npgsql, JDBC, psycopg).
- Downside: a little more typing for ms-native callers, and `kv.ttl` reports in ms
  while the setters take intervals (already true in 0.1.0).

A `bigint` overload (`kv.lock(text, text, bigint)`) would make an untyped literal
ambiguous (`kv.lock('k', 't', '30000')` matches both). An integer literal would
silently mean ms in one function and nothing in the others. Recommendation: keep
`interval` only. **Approved as the final API.**

### H1 — Clock, sweeper, hash hardening (no API change)
- TTL and `last_access` from `clock_gettime(CLOCK_MONOTONIC)`; `kv.ttl` math is
  unchanged because it is relative. Shared memory never outlives the boot, so a
  monotonic clock is valid for every process attached to the segment.
- Sweeper: per pass, scan at most N slots per shard (resume position in `Shard`),
  releasing the lock between batches.
- Key hash seeded from a random value drawn at segment creation (sketch structures
  get their own fixed seed so results are reproducible).
- `get`, `zrange`, `hgetall`, `smembers` validate UTF-8 (`22021`) instead of
  `from_utf8_unchecked`.

### P — Element pool (prerequisite for Hash/Set)
A generic pool of fixed-size nodes: `{owner u64, hash u64, next/prev u32, len…}` +
payload, a free list, and an open-addressing `(owner, member) → node` index with
backward-shift deletion — exactly the zset machinery, extracted. Each container type
gets its own pool instance (own GUCs, own sizing, own lock stripes) so a busy sorted
set cannot starve hashes. Containers hold a header in their slot value (`owner id`,
`count`, `head`). Lock order: shard → pool stripe.
Striping: `pool lock = owner_id % stripes`, each stripe owning a partition of the
nodes and index. Trade-off: one container is limited to its stripe's partition.
Decision D2 below.

### PR 2 — Hash
Node payload: `field (max_hash_field_bytes) + value (max_hash_value_bytes)`, doubly
linked per hash for O(1) delete and O(n) `hgetall`. GUCs `pg_kv.max_hash_fields`
(pool size, 0 disables), `pg_kv.max_hash_field_bytes` (64), `pg_kv.max_hash_value_bytes`
(256). `hincrby` parses the value as i64 (`22P02` / `22003` like `incr`). Empty
hash is deleted. `verify`: chain ↔ index ↔ count consistency, no duplicate fields.

### PR 3 — Set
Same pool with payload `member`, no value. `sadd`/`srem` take `text[]`? Single
member first to match the existing single-member `zadd` style; variadic form is a
later addition. `verify` as for hash.

### PR 4 — bytea / jsonb
Decision D4 (below) before code. Stored as new kinds `KIND_BYTES` and `KIND_JSON`
so a text getter on binary data raises WRONGTYPE instead of returning garbage.
`jsonb` stored as its canonical text output (`jsonb_out`) and re-parsed on read:
PostgreSQL's on-disk jsonb format is not a stable cross-version interchange format,
and the segment is per-server so binary storage would only save the parse cost.

### PR 5 — Observability
Extend `kv.stats()` with new columns appended at the end (existing column order is
kept so `SELECT *` consumers do not shift): `expired_reclaimed` (alias of `expired`),
`sweeper_runs`, `memory_used`, `memory_total`, plus `kv.stats_by_type()` returning
one row per kind. `kv.stats_reset()` (owner-only) resets counters, never gauges.
Counters: striped `AtomicU64` per shard to avoid a global cache-line hotspot.

### 6A–6F — Probabilistic structures
Each stored inline in the slot value if it fits `max_value_bytes`, otherwise in a
dedicated fixed-size region with its own GUC. HLL: precision 14 (16 384 registers ×
6 bit = 12 KB dense) would not fit a 512 B slot, so HLL needs a region; precision is
decision D6. Bloom/Cuckoo/CMS/Top-K: fixed region allocation per structure, sized at
`reserve` time from a block pool. Bitmap: bounded by `max_bitmap_bytes`.

## 4. Decisions

| # | Decision | Recommendation | Status |
|---|---|---|---|
| D1 | NX/XX API shape | Separate `kv.set_nx` / `kv.set_xx`; `kv.set` unchanged (trade-offs in §3 PR 1) | **Approved** (2026-12-06) |
| D1b | Lock TTL type | `interval`, like `kv.set` / `kv.expire` (roadmap said `ttl_ms`) | **Approved** (2026-12-06) |
| D1c | Lock protection | Separate kind; ordinary writes refuse live locks (`55006`); never evicted; per-shard quota so ordinary writes never fail | Implemented in PR 1 |
| D2 | Pool locking | Striped pools, one partition per stripe | Decide in PR P |
| D3 | Hash/Set pool shared or separate per type | Separate instances, separate GUCs | Decide in PR P |
| D4 | bytea/jsonb API | Separate functions `kv.set_bytea`/`kv.get_bytea`, `kv.set_jsonb`/`kv.get_jsonb`; `kv.set`/`kv.get` keep their signatures and behaviour; bytea fully binary-safe, jsonb keeps PostgreSQL jsonb semantics | **Approved** (2026-12-06) |
| D7 | Hash/Set enabled by default | Hash 50 000 fields (64 B field, 256 B value), Set 100 000 members; ~72 MB → ~100 MB default shared memory, to be verified against the actual allocation; exhaustion is a clear SQL error, no silent eviction of live entries; document whether a limit of 0 needs a restart to reclaim memory | **Approved** (2026-12-06) |
| D8 | Probabilistic structures: memory and defaults | Each of HLL, Bloom, Cuckoo, Count-Min, Top-K, Bitmap gets its own preallocated fixed-size region and an independent capacity GUC, default 0 (disabled); enabling needs a restart; a full region returns 54000; live structures are never evicted or overwritten. Default-off is resource discipline, not reduced support: all six are implemented, tested and documented in full | **Approved** (2026-12-07) |
| D5 | `stats()` evolution | Append columns, add `stats_by_type()` | Decide in PR 5 |
| D6 | HLL precision / storage | p = 14 (~0.81% standard error); total HLL capacity and memory budget defined explicitly by GUC; a full HLL region returns a clear SQL error, never unbounded allocation or silent eviction of live structures | **Approved** (2026-12-06) |

## 5. Validation per PR

1. `cargo fmt --check` (toolchain image), build with zero warnings for PG 15–18.
2. `./ci/local.sh` (all four majors, full SQL suite + new feature tests + verify).
3. GitHub Actions CI on the PR (PG 15–18).
4. `bench/run.sh` regression for SET/GET/INCR when hot paths change.
