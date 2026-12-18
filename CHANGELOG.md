# Changelog

## v1.0.0 (2026-12-18)

Upgrading from 0.1.0 needs a restart, which empties the cache, and `ALTER EXTENSION pg_kv UPDATE` in every database that has the extension. Views over `kv.stats()` must be dropped first. Read [docs/MIGRATION.md](docs/MIGRATION.md) and its mandatory warnings before upgrading.

### Upgrade

- `pg_kv--0.1.0--1.0.0.sql`: creates the new functions, recreates `kv.stats()` with its new columns (the 0.1.0 columns keep their names and order) and keeps the 0.1.0 privileges. There is no downgrade script.
- `test/upgrade.sh`, in CI on PostgreSQL 15-18 (the majors 0.1.0 was built for), upgrades a 0.1.0 data directory with the 1.0.0 image. It checks that the update is refused while a view depends on `kv.stats()`, that privileges are kept, that no downgrade path exists and that the functional suites pass afterwards. Every updated database's catalog must equal a fresh 1.0.0 install's.
- With default settings shared memory grows from 71 MB to 99 MB (hash and set pools, on by default).

### Added

- PostgreSQL 19 support (`pg19` feature, CI matrix 15-19). pgrx 0.19.3 to 0.19.5, the first release built against PostgreSQL 19.0 rather than 19beta4; no source change was needed.
- Hashes: `kv.hset`, `kv.hget`, `kv.hdel`, `kv.hgetall`, `kv.hincrby`, `kv.hlen`, `kv.hexists`. Fields come from a preallocated pool, `pg_kv.max_hash_fields` (default 50 000), with names up to `pg_kv.max_hash_field_bytes` (64) and values up to `pg_kv.max_hash_value_bytes` (256). A full pool fails with `54000` and never evicts. With the defaults, shared memory grows by about 18 MB.
- Sets: `kv.sadd`, `kv.srem`, `kv.sismember`, `kv.smembers`, `kv.scard`. Members come from a preallocated pool, `pg_kv.max_set_members` (default 100 000) of up to `pg_kv.max_set_member_bytes` (64). A full pool fails with `54000` and never evicts. With the defaults, shared memory grows by about 10 MB.
- Binary and JSON values: `kv.set_bytea(key, bytea, ttl)` / `kv.get_bytea(key)` (binary-safe) and `kv.set_jsonb(key, jsonb, ttl)` / `kv.get_jsonb(key)` (stored as canonical jsonb text, so jsonb semantics are kept exactly). They are separate kinds: `kv.get` on them, or `kv.get_bytea` on text, raises `WRONGTYPE`. `kv.set` and `kv.get` are unchanged.
- Observability:
  - `kv.stats()` gains `expired_reclaimed`, `sweeper_runs`, `memory_used`, `memory_total` and `stats_reset`.
  - `kv.stats_by_type()`: keys, elements and bytes per kind.
  - Owner-only `kv.stats_reset()` zeroes the counters, not the gauges.
  - `docs/monitoring/postgres_exporter-queries.yaml` maps them to Prometheus metrics.
- `kv.stats()` gains `hash_fields`, `hash_capacity`, `set_members` and `set_capacity`, appended after the existing columns.
- Probabilistic-structure regions (`src/region.rs`): each type gets its own preallocated region of fixed-size blocks. Regions are off by default (capacity 0). A full region fails with `54000` and never evicts a live structure. A region's lock guards only its free list; a structure's contents are guarded by its key's shard lock. `kv.verify()` checks every region's free list, that each structure's block is in use and owned by exactly one key, and, with up to 150 shards, that blocks in use equal keys of the type.
- HyperLogLog: `kv.pfadd(key, VARIADIC elements)`, `kv.pfcount(VARIADIC keys)`, `kv.pfmerge(dest, VARIADIC sources)`. Precision 14, 0.81 % standard error, Ertl's estimator, 12 KB per structure. Enable with `pg_kv.max_hyperloglogs` (default 0, off). `kv.stats()` gains `hyperloglogs` and `hyperloglog_capacity`; `kv.stats_by_type()` reports `hyperloglog`.
- Bloom filters: `kv.bf_reserve(key, error_rate, capacity)`, `kv.bf_add`, `kv.bf_madd`, `kv.bf_exists`, `kv.bf_mexists`, `kv.bf_card`, `kv.bf_info`. Filters do not scale: adding a new item to a filter at its capacity fails with `54000`, so the error rate holds. `kv.bf_reserve` fails with `42710` on an existing key. Enable with `pg_kv.max_bloom_filters` (default 0, off); each filter takes one `pg_kv.bloom_filter_bytes` block (default 16 384). `kv.stats()` gains `bloom_filters` and `bloom_filter_capacity`; `kv.stats_by_type()` reports `bloom`.
- Cuckoo filters: `kv.cf_reserve(key, capacity)`, `kv.cf_add`, `kv.cf_addnx`, `kv.cf_exists`, `kv.cf_del`, `kv.cf_count`, `kv.cf_info`. Partial-key cuckoo hashing with 4-slot buckets of 16-bit fingerprints; items can be deleted. Filters do not scale: an add at capacity, or one that finds no free slot within 500 relocations, fails with `54000` and changes nothing (relocations are undone). `kv.cf_reserve` fails with `42710` on an existing key. Enable with `pg_kv.max_cuckoo_filters` (default 0, off); each filter takes one `pg_kv.cuckoo_filter_bytes` block (default 16 384, 3 891 items). `kv.stats()` gains `cuckoo_filters` and `cuckoo_filter_capacity`; `kv.stats_by_type()` reports `cuckoo`.
- Count-Min sketches: `kv.cms_initbydim(key, width, depth)`, `kv.cms_initbyprob(key, error, probability)` (Redis' sizing), `kv.cms_incrby`, `kv.cms_query`, `kv.cms_info`. 32-bit counters that do not wrap: an increment past 4 294 967 295 fails with `22003` and changes nothing. `kv.cms_incrby` on a missing key fails with `42704`; creating one on an existing key with `42710`. Enable with `pg_kv.max_count_min_sketches` (default 0, off); each sketch takes one `pg_kv.count_min_sketch_bytes` block (default 65 536). `kv.stats()` gains `count_min_sketches` and `count_min_sketch_capacity`; `kv.stats_by_type()` reports `count_min`.
- Top-K (HeavyKeeper, as Redis' TOPK): `kv.topk_reserve(key, k, width DEFAULT 8, depth DEFAULT 7, decay DEFAULT 0.9)`, `kv.topk_add` (variadic; returns the expelled items), `kv.topk_incrby`, `kv.topk_query`, `kv.topk_list` (item, count), `kv.topk_info`. Items up to `pg_kv.max_topk_item_bytes` (64). Adds on a missing key fail with `42704`; reserving an existing key with `42710`. Enable with `pg_kv.max_topk` (default 0, off); each structure takes one `pg_kv.topk_bytes` block (default 65 536). `kv.stats()` gains `topks` and `topk_capacity`; `kv.stats_by_type()` reports `topk`. `kv.stats()` is now a SQL function over `kv._stats_base()` and `kv._stats_regions()` (pgrx returns at most 32 columns from one function); its columns and their order are unchanged.
- Bitmaps (Redis' SETBIT, GETBIT, BITCOUNT, BITPOS): `kv.setbit(key, offset, value)` (returns the previous bit), `kv.getbit`, `kv.bitcount(key, range_start DEFAULT 0, range_end DEFAULT -1, unit DEFAULT 'byte')`, `kv.bitpos(key, bit, range_start DEFAULT 0, range_end DEFAULT NULL, unit DEFAULT 'byte')`. Every bitmap is one fixed block of `pg_kv.bitmap_bytes` (default 131 072, offsets 0 to 1 048 575); `kv.setbit` past the end fails with `54000` and changes nothing, `kv.getbit` past it returns 0. Enable with `pg_kv.max_bitmaps` (default 0, off). `kv.stats()` gains `bitmaps` and `bitmap_capacity`; `kv.stats_by_type()` reports `bitmap`.
- Fuzz harness (`fuzz/`) for the pure-Rust cores: HyperLogLog, Bloom, Cuckoo, Count-Min, Top-K and bitmaps against plain models, plus every `check()` on arbitrary bytes. CI replays it on stable and runs libFuzzer for a minute per target.
- Benchmarks: `bench/run.sh` adds Valkey, ZADD and PFADD, and reports p50 / p99 latency next to throughput. `bench/regress.sh` compares the current tree with an earlier release (default `v0.1.0`) on the same machine and flags operations more than 10 % worse. `test/soak.sh` runs the full mixed workload for 30 minutes with `kv.verify()` throughout and fails on any failed transaction, throughput collapse, backend memory growth or a pool or region that `kv.flush()` does not empty. The Benchmark workflow runs all three.

- `kv.set_nx(key, value, ttl)` and `kv.set_xx(key, value, ttl)`: Redis `SET NX` / `SET XX`. They return whether the value was stored. `kv.set` is unchanged.
- Locks: `kv.lock(key, token, ttl)`, `kv.unlock(key, token)`, `kv.extend(key, token, ttl)`. A lock is its own kind of key with an owner token and a mandatory TTL, and only the token holder can change it while it is live.
- Lock protections:
  - `kv.set`, `kv.set_xx`, `kv.del` and `kv.expire` on a live lock raise `55006`.
  - Eviction never removes a lock.
  - The owner-only `kv.force_unlock(key)` is the break-glass.
- `pg_kv.lock_shard_percent` (default 50): each shard keeps at most this share of its capacity for locks. `kv.lock` fails with `54000` beyond it, so ordinary writes never fail because of locks. Expired locks are reclaimed on demand before a refusal.
- `kv.stats()` gains `locks`, `locks_fullest_shard`, `lock_capacity_per_shard` and `lock_rejections`. They are appended after the existing columns.
- `kv.verify()` cross-checks element pools against their containers: element counts add up to pool usage, container ids are unique, no container is empty, and every pool's index holds exactly its nodes in use. With up to 150 shards it holds every shard lock (shared) while it runs.
- `kv.verify()` also checks slot states, kinds, value sizes of fixed-size kinds, lock invariants (TTL and token present), per-shard lock counts and capacity limits.
- `#[pg_test]` tests (`src/tests.rs`), run by `cargo pgrx test` in the new Dockerfile target `pgrx-test`, in CI and in `ci/local.sh`.
- Reading text back validates it as UTF-8 and raises `22021` instead of assuming it. SQL cannot reach this today (pgrx refuses non-UTF-8 arguments on write, tested from a `SQL_ASCII` database); it guards against a future write path that skips that check.
- README: operational warnings at the top; exact lock semantics, capacity, monitoring and limitations (no fencing, lost on restart and failover).

### Changed

- TTLs, LRU timestamps and token buckets use the monotonic boot clock instead of the wall clock. Clock steps and NTP corrections no longer shorten or extend TTLs and locks.
- The sweeper scans at most 1024 slots per shard-lock acquisition instead of a whole shard.
- Inserting into a full shard no longer scans the whole shard for expired entries under its exclusive lock. Before, that scan ran on every insert while any entry of the shard had a TTL. The 16-entry eviction sample now reclaims an expired entry when it finds one, as Redis does, so an insert costs O(samples). `kv.lock` at its quota still purges its shard, but only once a lock may have expired.
- Keys and sorted-set members are hashed with SipHash-1-3 keyed by a random per-start seed, instead of unkeyed FNV-1a, against hash flooding.
- README: the memory formula includes the hash table's 4/3 headroom.
- Sorted sets keep their members in a generic element pool (`src/pool.rs`) that hashes and sets will share. Node size and memory use are unchanged. Freeing a node that is already free is refused instead of corrupting the free list.

## v0.1.0 (2026-10-19)

First public release: an early version for feedback, not production ready yet.

### What it does

pg_kv is a PostgreSQL extension, written in Rust with pgrx, that keeps a Redis-style keyspace in shared memory instead of tables. There is no WAL, no MVCC row versions and nothing for VACUUM to clean up.

**Strings and counters:**
- `kv.set`, `kv.get`, `kv.del`, `kv.incr`, `kv.ttl`, `kv.expire`.
- TTLs are enforced on read, and a background worker reclaims expired entries.
- When full, it evicts with sampled LRU.

**Rate limiting:**
- `kv.rate_limit` and `kv.rate_limit_info`: a token bucket that is atomic per key.
- `kv.rate_limit_info` reports `retry_after_ms` and `reset_after_ms`.
- Idle buckets expire on their own.

**Sorted sets:**
- `kv.zadd`, `kv.zincrby`, `kv.zscore`, `kv.zrank`, `kv.zrevrank`, `kv.zrange`, `kv.zrem`, `kv.zcard`.
- They are backed by a treap with subtree sizes, so rank and select-by-rank are O(log n).

**Value kinds:** as in Redis, using the wrong kind of key raises WRONGTYPE.

**Errors and checks:**
- Every error carries a SQLSTATE. For example, `42809` is WRONGTYPE and `54000` means a limit was hit.
- `kv.verify()` checks every internal invariant.

**Safe defaults:**
- `CREATE EXTENSION` refuses to install unless pg_kv is in `shared_preload_libraries`.
- `kv.flush()` and `kv.verify()` are owner-only.
- Using the cache requires `USAGE` on schema `kv`.

**Docker images:**
- PostgreSQL 15, 16, 17 and 18 on GitHub Container Registry: `ghcr.io/murat7ay/pg_kv:pg18` and similar.
- They preload pg_kv even when the container command is overridden.

### Numbers (early, from a Windows/Docker Desktop machine)

Server-side cost per operation, one statement plus commit, compared with an `UNLOGGED` table:

| Operation | pg_kv vs UNLOGGED |
|---|---|
| writes (SET, INCR) | about 5–7× cheaper |
| reads (GET) | about 3× cheaper |

- After the benchmark the UNLOGGED table held 18k dead tuples; pg_kv's memory stayed fixed.
- Redis is likely faster per network round trip. A fair Linux comparison is still to come.

### Known limitations

- **It is a cache:**
  - not transactional (writes inside a rolled-back transaction stay);
  - not durable (empty after a restart);
  - not replicated (standbys have their own cache).
- **Server setup:**
  - It needs `shared_preload_libraries`, so it is not available on managed Postgres services.
  - The keyspace is shared by every database in the cluster.
- **Storage:**
  - Values are text only.
  - Key and value slots are fixed-size and preallocated.
- **Sorted sets:** writes are serialized by a single lock.
- **PostgreSQL 19** is not supported yet.

### Tested

`test/run.sh` runs these on PostgreSQL 15.19, 16.15, 17.11 and 18.6, with no build warnings:
- functional tests;
- randomized comparison against SQL ground truth;
- concurrent stress followed by invariant checks;
- rate-limit exactness under concurrency;
- tiny-limits eviction and pool exhaustion;
- installation checks.

The runs used `ci/local.sh`.
