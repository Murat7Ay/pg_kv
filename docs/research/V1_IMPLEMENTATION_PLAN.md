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
| `kv.set_xx(key, value, ttl interval = NULL)` | bool | Set only if a live key exists (any kind, replaced by a string). Redis `SET XX` |
| `kv.lock(key, token, ttl interval)` | bool | `SET NX` with mandatory TTL, entry pinned (not evictable) |
| `kv.unlock(key, token)` | bool | Delete only if the live value equals `token` |
| `kv.extend(key, token, ttl interval)` | bool | Reset TTL only if the live value equals `token` |

Why not `kv.set(..., nx => true)`: adding a defaulted parameter to an overload of
`kv.set` makes two-argument calls ambiguous ("function is not unique"), and changing
`kv.set`'s return type from `void` to `boolean` needs `DROP FUNCTION` in the upgrade
script. Separate names also make "NX and XX together" unrepresentable instead of an
error case.

Behaviour:
- Locks are plain string keys: `kv.get(lock)` returns the token; `kv.ttl` works;
  `kv.set` / `kv.del` on a lock key behave as on any key (and unpin it).
- `ttl` must be positive and non-NULL for `lock` / `extend` (`22023`); a lock
  without expiry is a deadlock waiting for a crashed client. Empty token → `22023`.
- `unlock` / `extend` on a non-string live key → `42809` (WRONGTYPE); on a missing or
  expired key → false.
- **Pinned entries are never evicted.** If a shard is full of live pinned entries
  after purging expired ones, the insert fails with `54000` instead of breaking
  mutual exclusion. Pinned entries always have a TTL, so the sweeper reclaims them.
- `now` is read after the shard lock is acquired for the lock primitives, so a long
  lock wait cannot make an expired lock look live (or vice versa).

Shared memory: `Slot.state: u32` becomes `state: u16, flags: u16` (slot header stays
40 B); `FLAG_PINNED = 1`. `MAGIC` bumped. No new locks.

Concurrency: every operation is one critical section on one shard's exclusive lock;
acquisition, comparison, TTL change and deletion are atomic with respect to other
writers, expiry (expiry is evaluated inside the same critical section), the sweeper
(takes the same lock) and eviction (pinned entries are skipped). `kv.set` /
`kv.del` from another session can still overwrite or delete a lock — the same as in
Redis — and the documentation says so.

Limitations to document: no fencing tokens (a paused owner whose lock expired can
still act on external systems); all locks vanish on restart / failover; standbys
have independent caches; not a consensus protocol.

Tests: `test/locks.sql` (NX/XX matrix incl. expired keys and other kinds, lock /
unlock / extend with right and wrong tokens, expiry and reacquisition, pin survives
eviction pressure on the tiny server, `54000` when a shard is all locks, SQLSTATEs,
`kv.verify()`), `test/lock_concurrency.sql` (pgbench: many clients compete for a few
locks; a holder counter must never exceed 1).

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
| D1 | NX/XX API shape | Separate `kv.set_nx` / `kv.set_xx`; `kv.set` unchanged | Implemented in PR 1, open for review there |
| D1b | Lock TTL type | `interval`, like `kv.set` / `kv.expire` (roadmap said `ttl_ms`) | Same |
| D1c | Locks evictable? | No: pinned; full shard of locks → `54000` | Same |
| D2 | Pool locking | Striped pools, one partition per stripe | Decide in PR P |
| D3 | Hash/Set pool shared or separate per type | Separate instances, separate GUCs | Decide in PR P |
| D4 | bytea/jsonb API | Separate functions (`set_bytea`, `get_bytea`, `set_jsonb`, `get_jsonb`): `kv.set(text, jsonb)` overloads make untyped literals ambiguous | **Needs approval before PR 4** |
| D5 | `stats()` evolution | Append columns, add `stats_by_type()` | Decide in PR 5 |
| D6 | HLL precision / storage | p = 14, dense registers in a dedicated region | **Needs approval before 6A** |

## 5. Validation per PR

1. `cargo fmt --check` (toolchain image), build with zero warnings for PG 15–18.
2. `./ci/local.sh` (all four majors, full SQL suite + new feature tests + verify).
3. GitHub Actions CI on the PR (PG 15–18).
4. `bench/run.sh` regression for SET/GET/INCR when hot paths change.
