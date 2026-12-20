# pg_kv

**A Redis-style key/value cache inside PostgreSQL shared memory: no WAL, no MVCC bloat, enforced TTL.**

> Status: **v1.0.0.** Tested on PostgreSQL 15–19. Upgrading from 0.1.0, or moving from Redis or an `UNLOGGED` table: read the [migration guide](docs/MIGRATION.md) and its mandatory warnings first.

> [!WARNING]
> - **KV OPERATIONS ARE NOT TRANSACTIONAL. ROLLBACK DOES NOT UNDO KV OPERATIONS.**
> - **DATA IS NOT REPLICATED. ALL DATA IS LOST AFTER A POSTGRESQL RESTART OR FAILOVER. DESIGN LOCKS AND SESSIONS ACCORDINGLY.**
> - **`shared_preload_libraries` IS REQUIRED. pg_kv DOES NOT WORK ON MANAGED SERVICES THAT DO NOT ALLOW THIS CONFIGURATION, INCLUDING TYPICAL RESTRICTED RDS DEPLOYMENTS. VERIFY PROVIDER-SPECIFIC SUPPORT.**
> - **PGBOUNCER IS RECOMMENDED TO CONTROL CONNECTION OVERHEAD AND DATABASE CONNECTION PRESSURE.**

```bash
docker run -d --name pg_kv -e POSTGRES_PASSWORD=postgres -p 5432:5432 ghcr.io/murat7ay/pg_kv:pg18
psql -h localhost -U postgres -c "CREATE EXTENSION pg_kv" -c "SELECT kv.set('hello', 'world'), kv.get('hello')"
```

The "just use Postgres" answer for caching today is usually an `UNLOGGED` table. That works, but every `SET` is an `UPDATE`:
- It creates a new row version.
- It touches the index.
- It leaves dead tuples behind for VACUUM.

pg_kv keeps entries in a fixed shared-memory segment instead, so updates overwrite in place and never bloat anything. Next to strings and counters it has **rate limiting** and **sorted sets** (leaderboards).

## Why pg_kv?

"Use Postgres instead of Redis" is the most common claim of the *Postgres for everything* movement: caching is the first use case on both postgresforeverything.com and postgresisenough.dev. Their recipe is an `UNLOGGED` table. That skips WAL but keeps MVCC, so a hot cache key is rewritten, re-indexed and vacuumed on every update. In [our first benchmark](#benchmark-results-spike-2026-10-19), an UNLOGGED cache table held **18,499 dead tuples** next to its 100k live rows.

No extension filled this gap. We checked GitHub, PGXN and the Pigsty catalogue (600+ packaged extensions) on 2026-10-18:

| Existing project | What it is | Why it does not fill the gap |
|---|---|---|
| [spat](https://github.com/Florents-Tselai/spat) | Shared-memory KV store, C | 30★, alpha ("not production ready"), AGPL-3.0, no commits since 2025-06. TTL is stored but not enforced, and there is no eviction, `INCR` or sorted-set rank |
| pg_local_cache | Shared-memory row cache, RESP2 protocol | Caches table rows by primary key; not a general KV, no TTL |
| omni_shmem (Omnigres) | Named shared-memory byte arenas | Low-level building block: no TTL, eviction or atomics |
| Postgres Pro `in_memory` | In-memory FDW tables | Proprietary (Enterprise only) |
| pgmemcache, redis_fdw | Clients for external servers | You still run Redis or memcached |
| Redka | Redis API on top of SQL tables | A separate Go server, and table-backed again |

Two more capabilities had no extension at all:
- **Rate limiting:** the only shared-memory rate-limit extension found was an empty stub. Table-based token buckets bloat the same way, and `pg_qos` limits roles, not arbitrary keys such as API keys or IPs.
- **Sorted-set rank:** Postgres has no index that answers "what rank is this score?", so `count(*) WHERE score > x` is O(n).

pg_kv covers all three with one small SQL API under the permissive PostgreSQL license, which managed clouds can adopt. Its trade-offs are those of a cache, and they are spelled out [below](#semantics-read-this-before-using-it).

### Strings and counters

```sql
CREATE EXTENSION pg_kv;

SELECT kv.set('session:42', '{"user": 1}', interval '30 minutes');
SELECT kv.get('session:42');          -- '{"user": 1}'
SELECT kv.ttl('session:42');          -- remaining ms (-1 = no TTL, -2 = missing)
SELECT kv.incr('views:post:7');       -- 1, 2, 3 ...
SELECT kv.incr('views:post:7', 10);   -- atomic add
SELECT kv.expire('views:post:7', interval '1 day');
SELECT kv.del('session:42');
SELECT * FROM kv.stats();             -- entries, hits, misses, evictions, expired, zset_members, shmem_bytes ...
SELECT kv.flush();
```

### Conditional set and locks

```sql
SELECT kv.set_nx('job:42', 'queued');                    -- Redis SET NX: true only if the key did not exist
SELECT kv.set_xx('job:42', 'running', interval '1 h');   -- Redis SET XX: true only if the key exists

SELECT kv.lock('lock:invoice:7', 'worker-a', interval '30 seconds');   -- true = acquired
SELECT kv.extend('lock:invoice:7', 'worker-a', interval '30 seconds'); -- true only for the owner
SELECT kv.unlock('lock:invoice:7', 'worker-a');                        -- true only for the owner
```

How `set_nx` / `set_xx` behave:
- A live key of **any kind** counts as existing, and an expired key counts as missing.
- `set_xx` replaces a string, sorted set or token bucket by the string, but not a live lock.
- Both return whether they stored the value. `kv.set` itself is unchanged.

**Locks** are their own kind of key: the value is the owner's token, and there is always a TTL. Only the token holder can change a live lock:

| Operation on a key holding a live lock | Result |
|---|---|
| `kv.lock` (any token) | `false`: already held. Locks are not reentrant |
| `kv.unlock` / `kv.extend` with the token | releases it / sets a new TTL from now |
| `kv.unlock` / `kv.extend` with another token | `false`, nothing changes |
| `kv.get`, `kv.ttl` | the token, the time left |
| `kv.set_nx` | `false` |
| `kv.set`, `kv.set_xx`, `kv.del`, `kv.expire` | error `55006` (`object_in_use`), nothing changes |
| `kv.incr`, `kv.zadd`, `kv.rate_limit`, … | error `42809` (WRONGTYPE) |
| eviction (cache full) | never evicted |
| `kv.force_unlock(key)` (owner-only, like `kv.flush`) | removes it: break-glass for a stuck owner |
| `kv.flush()` (owner-only) | removes it |

Once its TTL has passed, a lock is a missing key for every operation. Any session can then take it, `kv.set` can write the key, and the sweeper reclaims it. The old owner gets `false` from `unlock` and `extend`; it can neither release nor extend the next owner's lock. `unlock`, `extend` and `force_unlock` on a key of another kind raise WRONGTYPE.

Each call is one atomic step under the key's shard lock. The existence check, token comparison, TTL change and deletion happen in that one step, and the expiry check uses a clock reading taken after the lock is held. As a result, two sessions can never both hold a lock, even when they race with expiry, the sweeper or eviction.

**Capacity:**
- Locks share the key capacity (`pg_kv.max_entries`), but each shard keeps at most `pg_kv.lock_shard_percent` (default 50 %) of its entries for locks.
- Ordinary writes therefore never fail because of locks; when a shard is full, they evict non-lock entries.
- `kv.lock` fails with `54000` when the key's shard already holds its quota of live locks.

**Reclamation of expired locks:** they still count against the quota until they are reclaimed. That happens in three places:
- the `pg_kv sweeper` worker, every `pg_kv.sweep_interval_ms`;
- any insert into a full shard;
- `kv.lock` itself, which reclaims expired entries of its shard before it refuses with `54000`.

So an expired lock never blocks a new one, even when the sweeper is not running. A lock cannot be made permanent: `kv.expire` refuses locks, and `kv.extend` needs a positive TTL.

**Monitoring** (`kv.stats()`):

| Column | Kind | Meaning |
|---|---|---|
| `locks` | gauge | lock entries, including expired ones not reclaimed yet |
| `locks_fullest_shard` | gauge | locks in the shard closest to its quota |
| `lock_capacity_per_shard` | constant | the per-shard quota |
| `lock_rejections` | counter | `kv.lock` calls refused with `54000` |

Alert when `locks_fullest_shard` approaches `lock_capacity_per_shard`. Keys hash evenly over shards, so keep live locks well below `lock_capacity_per_shard × pg_kv.shards`.

What locks do **not** give you:
- **No fencing tokens.** A lock holder that pauses (GC, network stall) past its TTL can still act on an external system after someone else acquired the lock. Make external writes idempotent, or check a version there.
- **No durability or failover.** A restart, crash or failover empties the cache, so every lock is free immediately afterwards. Standbys have their own, independent cache.
- **Not a consensus protocol.** It is a single-server lock, like Redis `SET NX PX` on one node.
- **Unlike Redis,** `kv.set` and `kv.del` cannot break a lock. Use the token, wait for the TTL, or use the owner-only `kv.force_unlock`.

### Rate limiting (token bucket)

```sql
-- 100 requests per minute per API key, refilling smoothly (bursts up to 100)
SELECT kv.rate_limit('api:' || api_key, 100, interval '1 minute');            -- true / false

-- weighted calls, and everything needed for Retry-After / X-RateLimit-* headers
SELECT * FROM kv.rate_limit_info('upload:' || user_id, 50, interval '1 hour', cost => 5);
--  allowed | remaining | retry_after_ms | reset_after_ms
```

How the limiter behaves:
- The check is atomic per key. In the test suite, 16 sessions hammered one bucket for 10 seconds and got **exactly** its capacity of allowed calls.
- An absent bucket counts as a full one. Each bucket's TTL is therefore set to the moment it would be full again, so idle buckets expire by themselves.
- It is meant for PostgREST and Supabase `db-pre-request` hooks, or any SQL-side throttling.

### Sorted sets (leaderboards)

```sql
SELECT kv.zadd('lb', 'player:9', 1520);          -- true if the member is new
SELECT kv.zincrby('lb', 'player:9', 30);         -- 1550
SELECT kv.zrevrank('lb', 'player:9');            -- 0 = top of the board, O(log n)
SELECT kv.zrank('lb', 'player:9');               -- ascending rank
SELECT kv.zscore('lb', 'player:9');              -- 1550
SELECT * FROM kv.zrange('lb', 0, 9, reverse => true);   -- top 10: rank | member | score
SELECT kv.zcard('lb');
SELECT kv.zrem('lb', 'player:9');                -- an emptied set is deleted, as in Redis
```

Ordering and ranges:
- Members are ordered by score, then by member bytes, which is Redis' tie-break.
- `zrange` takes inclusive ranks, and negative ranks count from the end, as in Redis.
- Postgres has no index that answers rank cheaply: `count(*) WHERE score > x` is O(n). Here the rank comes from a treap that keeps subtree sizes.

### Hashes

```sql
SELECT kv.hset('user:42', 'name', 'Ada');        -- true if the field is new
SELECT kv.hget('user:42', 'name');               -- 'Ada', NULL if missing
SELECT kv.hincrby('user:42', 'visits');          -- 1, then 2, ... (a missing field starts at 0)
SELECT kv.hexists('user:42', 'email');           -- false
SELECT kv.hlen('user:42');                       -- 2
SELECT * FROM kv.hgetall('user:42');             -- field | value, in insertion order
SELECT kv.hdel('user:42', 'name');               -- an emptied hash is deleted, as in Redis
SELECT kv.expire('user:42', interval '30 minutes');  -- TTLs apply to the whole hash
```

Capacity and errors:
- Fields come from one pool shared by every hash, `pg_kv.max_hash_fields` fields (default 50 000). Field names are at most `pg_kv.max_hash_field_bytes` (64) bytes and values at most `pg_kv.max_hash_value_bytes` (256) bytes.
- When the pool is full, adding a field fails with `54000` (`the hash field pool is full`). Nothing is evicted to make room, and existing fields are unchanged. Updating an existing field still works, since it needs no new node.
- Oversized field names or values fail with `54000`. `kv.hincrby` on a value that is not an integer fails with `22P02`, and on overflow with `22003`, like `kv.incr`.
- A hash key is a key like any other: it counts against `pg_kv.max_entries`, it can be evicted (its fields go back to the pool), and `kv.del`, `kv.set` and expiry free its fields.

### Sets

```sql
SELECT kv.sadd('online', 'user:42');             -- true if the member is new
SELECT kv.sismember('online', 'user:42');        -- true
SELECT kv.scard('online');                       -- 1
SELECT * FROM kv.smembers('online');             -- members in insertion order
SELECT kv.srem('online', 'user:42');             -- an emptied set is deleted, as in Redis
```

Members come from one pool shared by every set, `pg_kv.max_set_members` members (default 100 000), each at most `pg_kv.max_set_member_bytes` (64) bytes. When the pool is full, `kv.sadd` of a new member fails with `54000` (`the set member pool is full`); nothing is evicted to make room. A set key is a key like any other: it counts against `pg_kv.max_entries`, can expire and be evicted, and its members go back to the pool.

### Probabilistic structures

HyperLogLog, Bloom filters, Cuckoo filters, Count-Min sketches, Top-K and bitmaps share one model:
- Each type has its own preallocated region of fixed-size blocks and its own capacity setting.
- **All of them are off by default** (capacity 0). To enable one, set its capacity and restart PostgreSQL.
- While a type is off, its functions fail with `55000` and a hint naming the setting.
- A full region fails with `54000` when a new structure is created. Live structures are never evicted or overwritten to make room. Existing structures keep working.
- A structure is a key like any other. It counts against `pg_kv.max_entries`, can expire, and can be evicted by the ordinary keyspace LRU when its shard is full. `kv.set` or `kv.del` over it, expiry and eviction return its block to the region.

#### HyperLogLog (distinct counts)

```sql
-- postgresql.conf: pg_kv.max_hyperloglogs = 1000   (12 MB; restart)
SELECT kv.pfadd('visitors:2026-12-07', 'user:42', 'user:7');   -- true if the estimate may have changed
SELECT kv.pfcount('visitors:2026-12-07');                      -- ≈ distinct elements added
SELECT kv.pfcount('visitors:2026-12-06', 'visitors:2026-12-07'); -- ≈ distinct in the union
SELECT kv.pfmerge('visitors:week', 'visitors:2026-12-06', 'visitors:2026-12-07');
```

- **Precision:** precision 14, 16 384 6-bit registers in a 12 KB block per HyperLogLog.
- **Accuracy:** the standard error is 0.81 % at any cardinality. The estimator is Ertl's improved one, the one Redis uses.
- **Elements:** text, compared as bytes. Hashing uses a fixed key, so the same elements give the same estimate on every server and after restarts.
- **Capacity:** `pg_kv.max_hyperloglogs` structures (default 0, off). Memory is `max_hyperloglogs × (12 288 + 4) B`, all of it reserved at server start.
- `kv.pfadd` creates a missing key, even with no elements (`VARIADIC ARRAY[]::text[]`). `kv.pfmerge` creates a missing destination and includes its own registers. Both keep an existing key's TTL.
- **Multiple keys:** `kv.pfcount` and `kv.pfmerge` read each source key under its own shard lock, one after another, not as one atomic snapshot (Redis is single-threaded, so its reads are atomic). Missing keys count as empty.
- **Errors:** a `NULL` element, or a `NULL` key among `kv.pfcount`'s keys or `kv.pfmerge`'s sources, fails with `22004`. (A `NULL` first argument returns `NULL`, as for every pg_kv function.) A full region fails with `54000`, and nothing is created.

#### Bloom filters (membership with false positives)

```sql
-- postgresql.conf: pg_kv.max_bloom_filters = 100   (16 KB each by default; restart)
SELECT kv.bf_reserve('seen:emails', 0.001, 5000);   -- 5 000 items at 0.1 % false positives
SELECT kv.bf_add('seen:emails', 'a@example.com');   -- true if it was not in the filter yet
SELECT kv.bf_exists('seen:emails', 'a@example.com'); -- true; never a false negative
SELECT kv.bf_madd('seen:emails', 'b@example.com', 'c@example.com');  -- {t,t}
SELECT kv.bf_mexists('seen:emails', 'b@example.com', 'z@example.com'); -- {t,f}
SELECT kv.bf_card('seen:emails');                   -- items added
SELECT * FROM kv.bf_info('seen:emails');            -- capacity, items, error_rate, hashes, bits, size_bytes
```

- **Sizing:** `kv.bf_reserve(key, error_rate, capacity)` sizes the filter with the standard formulas: `bits = -capacity × ln(error_rate) / ln(2)²` and `hashes = round(bits / capacity × ln 2)`.
  - It fails with `42710` when the key exists (of any kind). It fails with `22023` for an `error_rate` outside (0, 1) or a capacity below 1.
  - If the filter needs more than `pg_kv.bloom_filter_bytes` (default 16 384), it fails with `54000`. The hint says the largest capacity that fits at that error rate.
  - At 1 % error a 16 KB block holds about 13 600 items, at 0.1 % about 9 000.
- **Default filter:** `kv.bf_add` / `kv.bf_madd` on a missing key create a filter at 1 % error, with the largest capacity a block holds.
- **No scaling** (Redis' `NONSCALING`): a filter never grows. Once it holds `capacity` items, adding a new item fails with `54000` and changes nothing, so the configured error rate holds.
  - An item that already tests present still returns `false`.
  - `kv.bf_madd` adds in order. The items before the one that hit the capacity stay added. If the call itself created the filter, the filter is removed again.
- **`bf_card`:** counts each item once. An item that already tested present when it was added (a false positive) is not counted.
- **Hashing:** a 128-bit SipHash-1-3 with a fixed key, with double hashing for the bit positions, so filters behave identically on every server.
- **Capacity:** `pg_kv.max_bloom_filters` filters (default 0, off), each `pg_kv.bloom_filter_bytes`, reserved at server start.

#### Cuckoo filters (membership with deletion)

```sql
-- postgresql.conf: pg_kv.max_cuckoo_filters = 100   (16 KB each by default; restart)
SELECT kv.cf_reserve('active:sessions', 3000);           -- room for 3 000 items
SELECT kv.cf_add('active:sessions', 's-1');              -- true; adding again stores a second copy
SELECT kv.cf_addnx('active:sessions', 's-1');            -- false: (probably) there already
SELECT kv.cf_exists('active:sessions', 's-1');           -- true; never a false negative
SELECT kv.cf_count('active:sessions', 's-1');            -- 2 (copies of its fingerprint)
SELECT kv.cf_del('active:sessions', 's-1');              -- true: one copy removed
SELECT * FROM kv.cf_info('active:sessions');             -- capacity, items, deletes, buckets, bucket_size,
                                                         -- fingerprint_bits, max_iterations, size_bytes
```

- **Structure:** partial-key cuckoo hashing (Fan et al., 2014). Buckets of 4 slots hold 16-bit fingerprints; an item can live in two buckets, and either bucket is computable from the other and the fingerprint, which is what makes deletion possible. The false-positive rate is at most 8 / 65 536 (about 0.012 %) when the filter is full, and lower before.
- **Sizing:** `kv.cf_reserve(key, capacity)` takes `capacity / 0.95` slots, rounded up to a power-of-two number of buckets.
  - It fails with `42710` when the key exists (of any kind), and with `22023` for a capacity below 1.
  - If the filter needs more than `pg_kv.cuckoo_filter_bytes` (default 16 384), it fails with `54000`. The hint says the largest capacity that fits. A block holds a 48-byte header and 8 bytes per bucket, so 16 384 bytes hold 1 024 buckets, 3 891 items.
- **Default filter:** `kv.cf_add` / `kv.cf_addnx` on a missing key create a filter with the largest capacity a block holds.
- **No scaling:** a filter never grows. Once it holds `capacity` items, `kv.cf_add` and a `kv.cf_addnx` of a new item fail with `54000` and change nothing. An insert that finds no free slot within 500 relocations also fails with `54000`, and every relocation is undone first, so no stored item is ever dropped. Below the 95 % load the reservation allows for, that does not happen in practice; adding the same item more than 8 times does it (all of its slots hold it).
- **Deletion:** `kv.cf_del` removes one copy. Only delete items you added: deleting an item that was never added can remove another item's colliding fingerprint, which then tests absent (true of every cuckoo filter). A filter that empties keeps its key.
- **`cf_count`:** copies of the item's fingerprint, so it can exceed the true count by colliding items.
- **Hashing:** a 128-bit SipHash-1-3 with a fixed key (bucket and fingerprint from independent halves), so filters behave identically on every server.
- **Capacity:** `pg_kv.max_cuckoo_filters` filters (default 0, off), each `pg_kv.cuckoo_filter_bytes`, reserved at server start.

#### Count-Min sketches (frequency estimates)

```sql
-- postgresql.conf: pg_kv.max_count_min_sketches = 100   (64 KB each by default; restart)
SELECT kv.cms_initbyprob('hits:urls', 0.001, 0.01);  -- off by <= 0.1 % of the total, 99 % of the time
SELECT kv.cms_initbydim('hits:ips', 2000, 5);        -- or explicit width x depth
SELECT kv.cms_incrby('hits:urls', '/home', 1);       -- the new estimate
SELECT kv.cms_query('hits:urls', '/home');           -- never below the true count
SELECT * FROM kv.cms_info('hits:urls');              -- width, depth, count (total), size_bytes
```

- **Structure:** `depth` rows of `width` 32-bit counters (Cormode and Muthukrishnan). An increment adds to one counter per row; the estimate is the smallest of them, so it never undercounts.
- **Sizing:** `kv.cms_initbyprob(key, error, probability)` uses Redis' formulas, `width = ceil(2 / error)` and `depth = ceil(log2(1 / probability))`; `(0.001, 0.01)` gives 2000 x 7. `kv.cms_initbydim(key, width, depth)` takes them directly.
  - Both fail with `42710` when the key exists (of any kind), and with `22023` for a dimension below 1 or an `error` / `probability` outside (0, 1).
  - A sketch needs `24 + 4 x width x depth` bytes. If that is more than `pg_kv.count_min_sketch_bytes` (default 65 536, which holds 16 378 counters), creation fails with `54000`.
- **No default sketch:** `kv.cms_incrby` on a missing key fails with `42704` (`undefined_object`), as Redis' CMS.INCRBY does, because a sketch's size is a choice. `kv.cms_query` on a missing key returns 0 and `kv.cms_info` no row.
- **Counters do not wrap:** an increment that would take any of the item's counters past 4 294 967 295 fails with `22003` and changes nothing; so does an increment above that value. A negative increment is `22023`; 0 returns the estimate.
- **Hashing:** a 128-bit SipHash-1-3 with a fixed key, with double hashing for the row positions, so sketches behave identically on every server.
- **Capacity:** `pg_kv.max_count_min_sketches` sketches (default 0, off), each `pg_kv.count_min_sketch_bytes`, reserved at server start.

#### Top-K (heavy hitters)

```sql
-- postgresql.conf: pg_kv.max_topk = 100   (64 KB each by default; restart)
SELECT kv.topk_reserve('top:pages', 10, 1000, 5, 0.9);  -- k, width, depth, decay (defaults 8, 7, 0.9)
SELECT kv.topk_add('top:pages', '/a', '/b', '/a');       -- per item: the item it expelled, or NULL
SELECT kv.topk_incrby('top:pages', '/c', 50);            -- the expelled item, or NULL
SELECT kv.topk_query('top:pages', '/a');                 -- true if '/a' is in the top 10
SELECT * FROM kv.topk_list('top:pages');                 -- item, count; heaviest first
SELECT * FROM kv.topk_info('top:pages');                 -- k, width, depth, decay, items, item_bytes, size_bytes
```

- **Structure:** HeavyKeeper (Gong et al., 2018), as Redis' TOPK uses it. `depth` rows of `width` buckets each hold a fingerprint and a count. An item's own or an empty bucket counts it; a bucket held by another item is decayed with probability `decay ^ count` per unit and taken over at 0. A min-heap keeps the `k` items with the largest estimates; an item whose estimate exceeds the heap's minimum replaces it, and the add returns the expelled item. Counts never exceed the true count of an item (fingerprints are 32 bits) and saturate at 4 294 967 295.
- **Sizing:** `kv.topk_reserve(key, k, width DEFAULT 8, depth DEFAULT 7, decay DEFAULT 0.9)` uses Redis' defaults; Redis recommends `width ≈ k × ln(k)` and `depth ≈ ln(k)`.
  - It fails with `42710` when the key exists (of any kind), and with `22023` for `k`, `width` or `depth` below 1 or a `decay` outside (0, 1].
  - A Top-K needs `40 + 8 × width × depth + k × (12 + pg_kv.max_topk_item_bytes, rounded up to 8)` bytes. If that is more than `pg_kv.topk_bytes` (default 65 536), it fails with `54000`.
- **Items** are stored in the heap, at most `pg_kv.max_topk_item_bytes` bytes (default 64, fixed per structure when it is reserved); a longer item fails with `54000` and nothing in the call is added.
- **No default structure:** `kv.topk_add` and `kv.topk_incrby` on a missing key fail with `42704`, as in Redis. `kv.topk_query` returns false and `kv.topk_list` / `kv.topk_info` no rows.
- **`kv.topk_incrby`** takes 1 to 100 000 (`22023` otherwise): each unit may flip a decay coin per row. The coin flips come from a generator stored in the structure, so the same inputs give the same result on every server.
- **Capacity:** `pg_kv.max_topk` structures (default 0, off), each `pg_kv.topk_bytes`, reserved at server start.

#### Bitmaps (bit arrays)

```sql
-- postgresql.conf: pg_kv.max_bitmaps = 100   (128 KB each by default: offsets 0..1 048 575; restart)
SELECT kv.setbit('seen:2026-12-17', 4711, 1);    -- the previous bit (0)
SELECT kv.getbit('seen:2026-12-17', 4711);       -- 1
SELECT kv.bitcount('seen:2026-12-17');           -- set bits; byte range (0, -1) by default
SELECT kv.bitcount('seen:2026-12-17', 0, 999, 'bit');
SELECT kv.bitpos('seen:2026-12-17', 1);          -- first set bit, or -1
SELECT kv.bitpos('seen:2026-12-17', 0, 2, -1);   -- first clear bit from byte 2 on
```

- **Semantics follow Redis' SETBIT, GETBIT, BITCOUNT and BITPOS.** Bit 0 is the most significant bit of byte 0. A bitmap's length is its highest byte written, plus one: `kv.bitcount` and `kv.bitpos` ranges count from it, negative positions count back from its end, and `unit` is `'byte'` (default) or `'bit'`. `kv.bitpos` for a 0 with no `range_end` returns the first bit past the length when every bit in range is set, as Redis does.
- **Fixed size:** every bitmap is one block of `pg_kv.bitmap_bytes` bytes (default 131 072, so offsets 0 to 1 048 575). `kv.setbit` past the end fails with `54000` and changes nothing; `kv.getbit` past the end returns 0.
- **No structure to create:** `kv.setbit` creates the bitmap on first use. On a missing key `kv.getbit` and `kv.bitcount` return 0 and `kv.bitpos` returns 0 for a 0 and -1 for a 1; none of them creates the key.
- **Arguments:** a negative offset, a value other than 0 or 1, a bit other than 0 or 1, or a unit other than `'byte'` / `'bit'` fail with `22023`.
- **Capacity:** `pg_kv.max_bitmaps` bitmaps (default 0, off), each `pg_kv.bitmap_bytes` plus a 16-byte header, reserved at server start.

### Binary and JSON values

```sql
SELECT kv.set_bytea('img:1', '504e47'::bytea, interval '1 hour');
SELECT kv.get_bytea('img:1');                    -- the same bytes, NUL bytes included
SELECT kv.set_jsonb('cfg', '{"retries": 3, "hosts": ["a", "b"]}');
SELECT kv.get_jsonb('cfg') ->> 'retries';        -- '3': jsonb operators work on the result
```

- `kv.set_bytea` / `kv.get_bytea` store any bytes unchanged.
- `kv.set_jsonb` / `kv.get_jsonb` keep jsonb semantics. The value is stored as its canonical jsonb text and parsed again on read, so key order, duplicate keys (last wins) and numeric precision are exactly those of a jsonb column. JSON `null` comes back as `'null'::jsonb`, a missing key as SQL `NULL`.
- Both take an optional TTL and replace any previous value, like `kv.set`. The value (for jsonb, its canonical text) must fit `pg_kv.max_value_bytes`.
- Kinds are strict: `kv.get` on a bytea or jsonb key, or `kv.get_bytea` on a text key, fails with `WRONGTYPE`. `kv.set`, `kv.del`, `kv.expire` and `kv.ttl` work on them like on any key.
- `kv._set_jsonb_text` and `kv._get_jsonb_text` are internal helpers of `kv.set_jsonb` / `kv.get_jsonb`. They validate their input, but are not part of the API.

### Value kinds

A key holds a string, binary data, a jsonb value, a token bucket, a sorted set, a hash, a set, a HyperLogLog, a Bloom filter, a Cuckoo filter, a Count-Min sketch, a Top-K, a bitmap or a lock:
- An operation on the wrong kind fails with `WRONGTYPE`, as in Redis.
- `kv.set`, `kv.set_xx` and `kv.del` work on any kind except a live lock (`55006`). `kv.get` and `kv.ttl` read a lock's token and time left.
- `kv.ttl` and `kv.expire` work on any kind too, so a whole leaderboard can expire.

### .NET / ASP.NET Core

[PgKv for .NET](https://github.com/Murat7Ay/pg_kv-dotnet) wraps the SQL API in three NuGet packages:

| Package | |
|---|---|
| [![PgKv](https://img.shields.io/nuget/vpre/PgKv?label=PgKv)](https://www.nuget.org/packages/PgKv) | `PgKvClient`: strings, counters, token buckets, sorted sets; typed exceptions from the SQLSTATEs |
| [![PgKv.RateLimiting](https://img.shields.io/nuget/vpre/PgKv.RateLimiting?label=PgKv.RateLimiting)](https://www.nuget.org/packages/PgKv.RateLimiting) | a `System.Threading.RateLimiting` token bucket shared by every app instance |
| [![PgKv.AspNetCore](https://img.shields.io/nuget/vpre/PgKv.AspNetCore?label=PgKv.AspNetCore)](https://www.nuget.org/packages/PgKv.AspNetCore) | one-line policy for the rate limiting middleware, 429 with `Retry-After` |

The main use case is ASP.NET Core rate limiting across instances without Redis:

```csharp
builder.Services.AddPgKv(connectionString, o => o.KeyPrefix = "orders-api:");
builder.Services.AddRateLimiter(o => o
    .AddPgKvTokenBucketLimiter("api", ctx => ctx.Request.Headers["X-Api-Key"].ToString(),
        bucket => { bucket.TokenLimit = 100; bucket.TokensPerPeriod = 100; bucket.ReplenishmentPeriod = TimeSpan.FromMinutes(1); })
    .UsePgKvRejectionResponse());
```

## How it works

- **Shared memory** is sized at server start.
  - Keys: `max_entries × 4/3 × (max_key_bytes + max_value_bytes + 40 B)`. The 4/3 is the hash table's headroom, since shards stay at most 75 % full. With the defaults that is about 60 MB.
  - Sorted-set member pool: `max_zset_members × (max_member_bytes + 48 B + 4/3 × 4 B)`, about 12 MB with the defaults.
  - Hash field pool: `max_hash_fields × (max_hash_field_bytes + max_hash_value_bytes + 32 B + 4/3 × 4 B)`, about 18 MB with the defaults.
  - Set member pool: `max_set_members × (max_set_member_bytes + 32 B + 4/3 × 4 B)`, about 10 MB with the defaults.
  - Probabilistic structures: one region per type, `capacity × (block size + 4 B)`. HyperLogLog blocks are 12 288 B, Bloom, Cuckoo, Count-Min and Top-K blocks `pg_kv.bloom_filter_bytes`, `pg_kv.cuckoo_filter_bytes`, `pg_kv.count_min_sketch_bytes` and `pg_kv.topk_bytes`, bitmap blocks `pg_kv.bitmap_bytes + 16` (all rounded up to 8). Every region is 0 B by default.
  - Each pool and region is preallocated whole at server start and never grows. Setting a pool's size GUC to 0 disables that type and gives back its memory, but like every pg_kv setting it takes effect only after a restart.
  - `SELECT shmem_bytes FROM kv.stats()` reports the exact figure; PostgreSQL's `pg_shmem_allocations` view shows the same segment plus at most a cache line of alignment. The defaults come to about 99 MB. Besides the segment, pg_kv takes `pg_kv.shards + 9` LWLocks (128 B each) from PostgreSQL's lock array: one per shard, one per element pool and one per probabilistic region. A region's lock guards only its free list. A structure's contents are guarded by its key's shard lock.
- **Sharding:** the key table is split into `pg_kv.shards` shards (default 64), each with its own LWLock. Reads take a shared lock and writes an exclusive one, on that shard only.
- **Hash table per shard:** open addressing with linear probing and backward-shift deletion, so there are no tombstones. Each shard stays at most about 75% full.
- **Hashing:** keys and sorted-set members are hashed with SipHash-1-3, keyed with a random seed drawn at server start. Clients cannot precompute keys that collide into one shard or probe run (hash flooding).
- **TTL is enforced on read:** an expired key is never returned.
- **TTL clock:** TTLs run on the monotonic boot clock (`CLOCK_BOOTTIME` on Linux), not the wall clock. Changing the system time or an NTP step does not shorten or extend them. The clock keeps counting while the machine is suspended.
- **Expired-entry cleanup:** the `pg_kv sweeper` background worker reclaims expired entries every `pg_kv.sweep_interval_ms`, even if nobody reads them. That includes idle rate-limit buckets and whole sorted sets.
  - It scans 1024 slots per shard-lock acquisition and releases the lock in between, so a sweep over a large shard never blocks that shard for long.
- **Eviction:** when a shard is full, pg_kv samples 16 entries, like Redis' `maxmemory-samples`. If a sampled entry has expired, it is reclaimed. Otherwise the least recently used sampled entry that is not a lock is evicted. An evicted sorted set returns its members to the pool.
  - Making room costs a handful of slots, not a scan of the shard, even when the shard is full of entries with TTLs.
  - Expired entries the sample misses are left for the sweeper.
- **Sorted sets:**
  - The key's slot stores a small header.
  - Members live in a shared node pool, organised as a treap with subtree sizes, so insert, delete, rank and select-by-rank are all O(log n).
  - A separate open-addressing index maps (set, member) to its node.
  - Members across all sets share one LWLock. Lock order is always shard, then sorted-set lock.

## Installation

**Docker images** for each supported major are published on GitHub Container Registry:

| Image | Contents |
|---|---|
| `ghcr.io/murat7ay/pg_kv:pg15` … `:pg19` | latest pg_kv (1.0.0) on the official `postgres:<major>` image |
| `ghcr.io/murat7ay/pg_kv:1.0.0-pg15` … `:1.0.0-pg19` | pg_kv 1.0.0, pinned |
| `ghcr.io/murat7ay/pg_kv:0.1.0-pg15` … `:0.1.0-pg18` | pg_kv 0.1.0, pinned |
| `ghcr.io/murat7ay/pg_kv:latest` | same as `:pg18` |

**From source:**
- Use [pgrx](https://github.com/pgcentralfoundation/pgrx) 0.19 and run `cargo pgrx install --release --pg-config <path to pg_config>`.
- Alternatively, build the image yourself: `docker build --build-arg PG_MAJOR=17 -t pg_kv:17 .`

Then, in either case:

- **Loading:** pg_kv has to be in `shared_preload_libraries`, because its shared memory is reserved at server start.
- **If it is not preloaded:** `CREATE EXTENSION pg_kv` fails with SQLSTATE `55000` and a hint. It does not install functions that can only raise errors. `kv.preloaded()` reports the state.
- **The Docker image** writes `shared_preload_libraries = 'pg_kv'` into `postgresql.conf.sample`. Every cluster it initializes therefore preloads pg_kv, even when the container command is overridden, as Testcontainers and Kubernetes do.

## Configuration (postgresql.conf, restart required)

| GUC | Default | Meaning |
|---|---|---|
| `shared_preload_libraries` | — | must include `pg_kv` (the Docker image sets it) |
| `pg_kv.max_entries` | 65536 | capacity (keys of any kind) |
| `pg_kv.max_key_bytes` | 128 | max key size |
| `pg_kv.max_value_bytes` | 512 | max value size (min 32) |
| `pg_kv.shards` | 64 | lock shards |
| `pg_kv.sweep_interval_ms` | 1000 | expiry sweep period |
| `pg_kv.max_zset_members` | 100000 | total sorted-set members across all sets (0 disables sorted sets); `zadd` fails when the pool is full |
| `pg_kv.max_member_bytes` | 64 | max sorted-set member size |
| `pg_kv.max_hash_fields` | 50000 | total hash fields across all hashes (0 disables hashes); adding a field fails with `54000` when the pool is full |
| `pg_kv.max_hash_field_bytes` | 64 | max hash field name size (1–65535) |
| `pg_kv.max_hash_value_bytes` | 256 | max hash field value size (32–65535) |
| `pg_kv.max_set_members` | 100000 | total set members across all sets (0 disables sets); `kv.sadd` of a new member fails with `54000` when the pool is full |
| `pg_kv.max_set_member_bytes` | 64 | max set member size (1–65535) |
| `pg_kv.max_hyperloglogs` | 0 (off) | HyperLogLog structures (0–1 048 576), 12 KB each, reserved at start; creating one fails with `54000` when all are in use |
| `pg_kv.max_bloom_filters` | 0 (off) | Bloom filters (0–1 048 576), one block each, reserved at start; creating one fails with `54000` when all are in use |
| `pg_kv.bloom_filter_bytes` | 16384 | size of every Bloom block, header (40 B) included (64–64 MiB); the largest filter `kv.bf_reserve` can create |
| `pg_kv.max_cuckoo_filters` | 0 (off) | Cuckoo filters (0–1 048 576), one block each, reserved at start; creating one fails with `54000` when all are in use |
| `pg_kv.cuckoo_filter_bytes` | 16384 | size of every Cuckoo block, header (48 B) included (64–64 MiB); the largest filter `kv.cf_reserve` can create (buckets are a power of two) |
| `pg_kv.max_count_min_sketches` | 0 (off) | Count-Min sketches (0–1 048 576), one block each, reserved at start; creating one fails with `54000` when all are in use |
| `pg_kv.count_min_sketch_bytes` | 65536 | size of every Count-Min block, header (24 B) included (64–64 MiB): `(bytes - 24) / 4` counters, the largest sketch `kv.cms_initbydim` / `kv.cms_initbyprob` can create |
| `pg_kv.max_topk` | 0 (off) | Top-K structures (0–1 048 576), one block each, reserved at start; creating one fails with `54000` when all are in use |
| `pg_kv.topk_bytes` | 65536 | size of every Top-K block, header (40 B) included (64–64 MiB); the largest Top-K `kv.topk_reserve` can create |
| `pg_kv.max_topk_item_bytes` | 64 | largest item a Top-K stores (1–4096), fixed per structure when it is reserved |
| `pg_kv.max_bitmaps` | 0 (off) | bitmaps (0–1 048 576), one block each, reserved at start; creating one fails with `54000` when all are in use |
| `pg_kv.bitmap_bytes` | 131072 | data bytes of every bitmap (1–64 MiB), so bit offsets 0 to 8 × this − 1 |
| `pg_kv.lock_shard_percent` | 50 | share of each shard's capacity that locks may take (1–90); `kv.lock` fails with `54000` beyond it |

## Semantics: read this before using it

- **Not transactional.** `kv.set` inside a transaction that rolls back still happened, the same as calling Redis from your app. This is intentional for a cache.
- **Not durable.** The cache is empty after a restart or crash.
- **Not replicated.** Standbys have their own, independent cache.
- **Fixed-size slots and pools.** Memory is preallocated and does not grow; oversized keys, values, members or fields raise an error, and a full element pool refuses new elements instead of evicting live ones.
- **One keyspace per cluster.** The shared memory is shared by every database on the server. Installing the extension in two databases gives both the same keys, so prefix keys per application or tenant.

## Monitoring

```sql
SELECT * FROM kv.stats();          -- one row: counters, gauges, capacities, memory
SELECT * FROM kv.stats_by_type();  -- keys, elements and bytes per kind of key
SELECT kv.stats_reset();           -- owner-only: zero the counters
```

`kv.stats()` columns (new columns are only ever appended, so `SELECT *` consumers keep working):

| Column | Kind | Meaning |
|---|---|---|
| `entries` / `capacity` | gauge | live keys of every kind / maximum keys |
| `hits`, `misses` | counter | reads that found / did not find a key |
| `sets` | counter | successful writes |
| `evictions` | counter | live keys evicted to make room |
| `expired`, `expired_reclaimed` | counter | expired keys reclaimed (the same value; `expired_reclaimed` is the clearer name) |
| `sweeper_runs` | counter | completed sweeper passes |
| `locks`, `locks_fullest_shard`, `lock_capacity_per_shard` | gauge | locks held, in the fullest shard, and the per-shard quota |
| `lock_rejections` | counter | `kv.lock` calls refused by the quota |
| `zset_members` / `zset_capacity`, `hash_fields` / `hash_capacity`, `set_members` / `set_capacity` | gauge | element pool usage and size |
| `memory_used` | gauge | bytes held by live data: occupied slots, pool nodes and region blocks |
| `memory_total`, `shmem_bytes` | gauge | bytes of shared memory reserved by pg_kv |
| `hyperloglogs` / `hyperloglog_capacity` | gauge | HyperLogLog blocks in use / region size (`pg_kv.max_hyperloglogs`) |
| `bloom_filters` / `bloom_filter_capacity` | gauge | Bloom blocks in use / region size (`pg_kv.max_bloom_filters`) |
| `cuckoo_filters` / `cuckoo_filter_capacity` | gauge | Cuckoo blocks in use / region size (`pg_kv.max_cuckoo_filters`) |
| `count_min_sketches` / `count_min_sketch_capacity` | gauge | Count-Min blocks in use / region size (`pg_kv.max_count_min_sketches`) |
| `topks` / `topk_capacity` | gauge | Top-K blocks in use / region size (`pg_kv.max_topk`) |
| `bitmaps` / `bitmap_capacity` | gauge | bitmap blocks in use / region size (`pg_kv.max_bitmaps`) |
| `stats_reset` | timestamptz | when the counters were last reset (server start or `kv.stats_reset()`) |

`kv.stats()` reads per-shard counters under shared locks and is cheap. `kv.stats_by_type()` scans every slot, O(`pg_kv.max_entries`), so poll it at monitoring intervals, not per request.

For Prometheus, [`docs/monitoring/postgres_exporter-queries.yaml`](docs/monitoring/postgres_exporter-queries.yaml) maps both functions to metrics for `postgres_exporter`'s custom queries. The cache is per server: scrape the primary and every standby separately.

## Access control

- **Who can use the cache:** a role needs `USAGE` on schema `kv`. PostgreSQL does not give `PUBLIC` access to new schemas, so grant it explicitly:

  ```sql
  GRANT USAGE ON SCHEMA kv TO app_role;
  ```

- **Owner-only functions:**
  - `kv.flush()` empties the whole cluster's cache.
  - `kv.verify()` scans all of it. With up to 150 shards it holds every shard lock (shared) for the whole check, so writers wait for it.
  - `kv.force_unlock()` breaks any lock.
  - `kv.stats_reset()` zeroes the statistics counters.

  They are revoked from `PUBLIC` and callable by the extension owner only. Use `GRANT EXECUTE ON FUNCTION kv.flush() TO ...` to allow others.

## Error codes

Errors carry a SQLSTATE, so clients can react without parsing messages:

| SQLSTATE | Condition | When |
|---|---|---|
| `42809` | `wrong_object_type` | WRONGTYPE: e.g. `kv.get` on a sorted set, hash, bytea or jsonb key, `kv.zadd`, `kv.hset` or `kv.sadd` on a string, `kv.unlock` on a string |
| `54000` | `program_limit_exceeded` | key, value, token, member or hash field/value larger than its limit; sorted-set member, hash field or set member pool full; probabilistic region full (new structure); Bloom or Cuckoo filter at its capacity, a Cuckoo insert with no free slot, or a reservation larger than `pg_kv.bloom_filter_bytes` / `pg_kv.cuckoo_filter_bytes` / `pg_kv.count_min_sketch_bytes` / `pg_kv.topk_bytes`; a Top-K item longer than its item size; a `kv.setbit` offset past the end of a bitmap; the key's shard is at its lock quota (`kv.lock`) |
| `55006` | `object_in_use` | `kv.set`, `kv.set_xx`, `kv.del` or `kv.expire` on a key that holds a live lock |
| `22023` | `invalid_parameter_value` | non-positive interval or TTL, bad `capacity`/`cost`, NaN score, empty lock token |
| `22P02` | `invalid_text_representation` | `kv.incr` on a value that is not an integer |
| `22003` | `numeric_value_out_of_range` | `kv.incr` overflow; a Count-Min counter past 4 294 967 295 |
| `55000` | `object_not_in_prerequisite_state` | pg_kv not preloaded; a type disabled by its capacity setting (sorted sets, hashes, sets, HyperLogLog, Bloom and Cuckoo filters, Count-Min sketches, Top-K, bitmaps) |
| `42710` | `duplicate_object` | `kv.bf_reserve`, `kv.cf_reserve`, `kv.cms_initbydim`, `kv.cms_initbyprob` or `kv.topk_reserve` on a key that already exists |
| `42704` | `undefined_object` | `kv.cms_incrby`, `kv.topk_add` or `kv.topk_incrby` on a missing key |
| `22004` | `null_value_not_allowed` | a `NULL` element in `kv.pfadd`, `kv.bf_madd`, `kv.bf_mexists` or `kv.topk_add`, or a `NULL` key among `kv.pfcount`'s keys or `kv.pfmerge`'s sources |
| `XX001` | `data_corrupted` | `kv.verify()` found an inconsistency |

## Tests

```bash
docker compose build pg
./test/run.sh
PG_MAJOR=16 ./test/run.sh     # any of 15, 16, 17, 18, 19 (builds pg_kv:16 if missing)
```

CI (`.github/workflows/ci.yml`) runs the suite against PostgreSQL 15, 16, 17, 18 and 19 on every push and pull request. Rust and cargo-pgrx are built once in a shared stage, and the matrix jobs reuse its layer cache.

The same pipeline runs locally with only Docker:

```bash
./ci/local.sh                  # PostgreSQL 15-19
./ci/local.sh 18               # one major
POST_STATUS=1 ./ci/local.sh    # also set a "local-ci" commit status on GitHub
```

It writes the logs and a report to `ci/results/<time>-<commit>/`. The CPU quotas match a GitHub runner (`SERVER_CPUS=2 CLIENT_CPUS=2`) unless you override them.

The pure-Rust cores of the probabilistic structures and bitmaps also have a **fuzz harness** (`fuzz/`, see `fuzz/README.md`). One target per structure runs fuzzed operations against the core and a plain model: no false negatives, no underestimates, exact bits, refused operations change nothing, and the structure's `check()` passes after every step. One more target feeds arbitrary bytes to every `check()`, which must never panic. CI replays every target on stable over the saved corpus and 3 000 seeded inputs, then fuzzes each one for a minute with libFuzzer:

```bash
cd fuzz && cargo test --release                                       # stable replay
cargo +nightly fuzz run cuckoo --features libfuzzer -- -max_total_time=600
```

The suite has six parts. The sixth is the **`#[pg_test]` tests** (`src/tests.rs`), which `cargo pgrx test` runs in the Dockerfile's `pgrx-test` target (`./ci/pgrx-test.sh [majors]`). They pin down single-session semantics function by function: return values, SQLSTATEs, `kv.verify()` after mutations. They also cover on-demand reclamation of expired locks deterministically, on a server whose sweeper never runs. Concurrency, eviction under load and server configurations stay in the SQL and pgbench parts:

- **Functional SQL tests** (`smoke.sql`, `rate_limit.sql`, `zset.sql`, `locks.sql`) for strings, TTL, eviction, conditional sets, locks, the token bucket, sorted sets and access control. Every error case asserts its SQLSTATE, not only the message. Sorted sets are also run through 30k random `zadd`/`zincrby`/`zrem` operations, and every member's score and rank is compared against a plain SQL table used as ground truth.
- **Concurrent stress:** 32 clients mix string, lock and sorted-set operations, including whole-set deletes and expiry, while `kv.verify()` runs every half second. `kv.verify()` checks every invariant:
  - shard counters match the slots;
  - every key is reachable;
  - every sorted set is a well-formed treap whose members are all indexed;
  - every probabilistic structure's block is in use, owned by exactly one key and well formed (HyperLogLog registers hold possible ranks; a Bloom filter's header is consistent and no bit is set past its array; a Cuckoo filter's item count equals its occupied slots; every Count-Min row sums to the sketch's total; a Top-K heap is ordered, holds distinct items with matching fingerprints and fits its item size; no bitmap bit is set past its length);
  - each element pool's free list, index and usage count agree;
  - the containers' element counts add up to each pool's usage, and no two containers share an id, so no element is orphaned or shared (with up to 150 shards; above that, a backend cannot hold every shard lock at once, and `kv.verify()` says in a NOTICE that it skipped this cross-check).
- **HyperLogLog under concurrency:** 32 clients add random elements of 1..5000 to one HyperLogLog. Its estimate, and its union with a HyperLogLog built sequentially from 1..5000, must equal that sequential one's exactly, so no register update was lost. 32 clients add random items of 1..5000 to one Bloom filter; afterwards every item must test present (no false negative) and the item count must be 4 900–5 000. `hll.sql` checks accuracy at cardinalities from 10 to 100 000, unions, merges, TTLs and every error. 32 clients add random items of 1..3000 to one Cuckoo filter (add-if-absent) while each adds and deletes an item of its own; afterwards every item must test present, the item count must be 2 990–3 000 and `kv.verify()` must pass, so no slot write, delete or count update was lost. 32 clients increment random items of one Count-Min sketch while recording the same increments in ordinary counters; the sketch's total and every estimate must match. 32 clients add a skewed stream to one Top-K; its top 5 must be the 5 heavy items in order, with counts at most and within 10 % of their recorded true counts. `bloom.sql` checks sizing, the false-positive rate, capacity refusal and every error; `cuckoo.sql` the same plus deletion, counts and a fill to 95 % load; `cms.sql` compares a skewed stream of 20 000 increments against SQL ground truth (no underestimate, at most 1 % of items past the error bound) and checks counter overflow; `topk.sql` finds the heavy hitters of a 30 000-item stream against SQL ground truth and checks expulsion and every error. 32 clients set 32 000 random bits of one bitmap (racing on shared bytes) while recording each offset in an ordinary key; afterwards the bitmap must hold exactly the recorded bits. `bitmap.sql` checks Redis' documented examples, 3 000 random `kv.setbit` calls and 800 random `kv.bitcount` / `kv.bitpos` ranges in both units against SQL ground truth, the end of the bitmap, TTLs and every error.
- **Rate-limit exactness:** 16 clients hit one bucket and must get exactly its capacity.
- **Lock exclusivity:** 32 clients compete for 4 locks; while holding one, each bumps a holder counter that must read exactly 1, and tries foreign-token unlock and extend, which must fail.
- **Tiny-limits server** (1024 keys, 200 sorted-set members) covers:
  - pool exhaustion, without leaving an empty set behind;
  - the per-shard lock quota: no lock is evicted, `kv.lock` fails with `54000`, ordinary keys still fit, and expired locks are reclaimed to make room;
  - reuse of freed nodes;
  - eviction freeing sorted-set members;
  - full HyperLogLog (4), Bloom (3), Cuckoo (3), Count-Min (3), Top-K (3) and bitmap (3) regions: `54000`, nothing created, nothing evicted, freed blocks reused; oversized Bloom, Cuckoo, Count-Min and Top-K reservations and a full Cuckoo filter are refused;
  - the same stress run under constant eviction.
- **Installation checks:**
  - the image preloads pg_kv with its default command;
  - with every setting at its default, the probabilistic structures are off (`55000` with a hint) while hashes and sets are on (`defaults.sql`);
  - `CREATE EXTENSION` is refused, and nothing is installed, on a server that did not preload it.

## Benchmark

```bash
./bench/run.sh            # pg_kv vs UNLOGGED table vs Redis vs Valkey, results in bench/results/
SERVER_CPUS=2 CLIENT_CPUS=2 ROUNDS=5 ./bench/run.sh
./bench/regress.sh        # this tree vs v0.1.0 (BASELINE=<ref>) on the same machine
SOAK_SECONDS=1800 ./test/soak.sh
```

How the benchmark is set up:
- Each server gets the same CPU quota (`SERVER_CPUS`).
- The clients (`pgbench`, `redis-benchmark`, `valkey-benchmark`) run in separate containers with `CLIENT_CPUS` and connect over the network.
- Only one server is under load at a time.
- Operations: SET, GET, INCR and ZADD on every store, PFADD on pg_kv, Redis and Valkey. The UNLOGGED-table versions are an upsert, a primary-key lookup, an upsert with `RETURNING` and an upsert into a table with a score index.
- Throughput is the median of `ROUNDS` interleaved rounds. Latency is reported as p50 and p99: pgbench logs a sample of its transactions (`LATENCY_SAMPLE`, default 10 %), and redis-benchmark / valkey-benchmark report their own percentiles.

**Regression check** (`bench/regress.sh`): builds pg_kv from an earlier release (`BASELINE`, default `v0.1.0`) and runs it next to the current tree, with the same settings and CPU quota. The two servers alternate within every round. It reports throughput, p99 latency and server-side cost per operation for both, and flags any operation more than `REGRESSION_PCT` (10) % worse.

**Soak test** (`test/soak.sh`): the full mixed stress workload (every data type, 32 clients) for `SOAK_SECONDS` (default 1800), with `kv.verify()` every 5 s. It fails if:
- any transaction or `kv.verify()` fails;
- a one-minute interval falls below half the median throughput;
- backend private memory (`RssAnon` of the postgres processes) grows by more than 64 MB after a five-minute warm-up;
- `kv.flush()` afterwards does not return every slot, pool element and region block.

The report includes p50 to p99.9 latency over a 1 % sample of all transactions, and a `kv.stats()` sample every minute.

The **Benchmark** workflow (`.github/workflows/bench.yml`, started by hand) runs all three on Linux GitHub runners: the benchmark and regression check on one, the soak test on another. That avoids the Docker Desktop networking that made the Redis numbers below inconclusive. The reports go to the job summaries.

## Benchmark results

pg_kv 1.0.0 on a GitHub Actions `ubuntu-24.04` runner (4 vCPUs, Intel Xeon 6975P-C), 2026-12-17: PostgreSQL 18.7, Redis 8.12.2 and Valkey 8.1.13, each server limited to 2 CPUs, the clients in a separate 2-CPU container, 16 clients, median of 3 rounds ([full report](docs/research/evidence/20261217-202621-73c39ef-bench-gha50149819393/)).

| Operation | pg_kv ops/s | UNLOGGED ops/s | Redis ops/s | Valkey ops/s | pg_kv p50 / p99 ms | Redis p50 / p99 ms |
|---|---:|---:|---:|---:|---:|---:|
| SET | 144,552 | 68,800 | 150,038 | 160,000 | 0.080 / 0.217 | 0.095 / 0.151 |
| GET | 143,965 | 93,722 | 150,038 | 159,957 | 0.080 / 0.214 | 0.095 / 0.167 |
| INCR | 143,516 | 63,647 | 160,043 | 171,380 | 0.081 / 0.218 | 0.087 / 0.151 |
| ZADD | 98,979 | 53,324 | 141,210 | 126,289 | 0.066 / 0.836 | 0.103 / 0.175 |
| PFADD | 139,713 | — | 171,478 | 184,615 | 0.083 / 0.224 | 0.079 / 0.143 |

How to read it:
- **Against an UNLOGGED table:** pg_kv does 1.5–2.3× the throughput, at about half the latency. Server-side, with no network, an operation costs 2.1 µs in pg_kv and 5.8–9.1 µs in the table. After the runs, the leaderboard table held 683,332 dead tuples next to 46,900 live rows (86 MB). pg_kv used the same fixed shared memory throughout.
- **Against Redis and Valkey:** pg_kv is 4–24 % behind on strings, counters and HyperLogLog, and 22–30 % behind on ZADD. Its p99 latency is 0.05–0.08 ms higher.
  - On this 4-vCPU runner the 2-CPU client is likely the bottleneck for every store, so the gap on a larger machine can be wider. Measure your own workload with `bench/run.sh`.
  - ZADD's p99 (0.84 ms) comes from the single lock all sorted-set writes share; see [Known limitations](#known-limitations--next-steps).
- **Against 0.1.0** (`bench/regress.sh`, same runner): every operation is within 2 % in throughput and in server-side cost. Nothing regressed.
- **Soak** (`test/soak.sh`): 30 minutes of the mixed workload, every data type, 32 clients. 96.7 million transactions ran, with 0 failed and 333 concurrent `kv.verify()` runs passing. Throughput held steady at 52,337–55,834 tps per minute. Backend private memory grew by 188 kB under load. `kv.flush()` returned every slot, pool element and region block. The p99.9 of 52 ms comes from `kv.verify()` itself, which holds every shard lock while it runs (here every 5 s).

## Benchmark results (spike, 2026-10-19)

Superseded by the Linux results above; kept for reference.


**Caveat:** this machine runs Docker Desktop on Windows (WSL2), with other containers also running on it. The numbers are noisy and the absolute values do not carry over to anywhere else. These comparisons are reliable:
- the **server-side cost** below, which involves no network;
- the **pg_kv vs UNLOGGED** throughput, measured interleaved within the same rounds.

The Redis comparison is **not conclusive** yet. Through Docker Desktop's network, every operation, Redis included, tops out around 10–17k ops/s, so the network is what is being measured. That comparison has to be re-run on Linux.

**Expect Redis to win on raw throughput per round trip.** In one shorter run on a quieter machine it was about twice as fast as pg_kv over the network: its protocol is lighter than a SQL statement.

pg_kv's point is something else. It removes a separate Redis where Postgres is already there, and it makes caching from SQL (triggers, PostgREST hooks, functions) cheap and bloat-free.

### Server-side cost per operation

Measured with no network round trip: one statement plus a commit per operation, 100k operations each. The range covers 3 runs.

| Operation | pg_kv | UNLOGGED table | pg_kv is |
|---|---:|---:|---|
| SET (upsert) | 10–21 µs | 53–149 µs | **~5–7× cheaper** |
| GET | 10–13 µs | 26–44 µs | **~3× cheaper** |
| INCR | 8–13 µs | 58–69 µs | **~5–7× cheaper** |

### Throughput over the network

Setup: 16 clients, each server limited to 4 CPUs, clients in separate containers. Values are the median of 3 interleaved rounds (`bench/results/20261019-012615.md`).

| Operation | pg_kv ops/s | UNLOGGED ops/s | pg_kv / UNLOGGED | Redis ops/s (inconclusive here) |
|---|---:|---:|---:|---:|
| SET | 22,186 | 14,040 | 1.6× | 10,552 |
| GET | 16,832 | 10,657 | 1.6× | 13,557 |
| INCR | 10,154 | 5,286 | 1.9× | 13,641 |

### Bloat

After the runs:
- the UNLOGGED cache table held **18,499 dead tuples** next to its 100,000 live rows and waits for autovacuum;
- the counters table held 5,439 dead tuples.

pg_kv used the same 108 MB of preallocated shared memory before, during and after. It creates no dead tuples, needs no VACUUM and writes no WAL.

## Known limitations / next steps

- **Fixed-size slots waste memory** on small values. 200k entries × (128 B key + 256 B value) uses 108 MB. Variable-size storage (slab classes) is planned after v1.0.
- **UTF-8 only.** The keyspace is shared by every database of the cluster and stores text as UTF-8 bytes. A key, value, member or token that is not valid UTF-8 (possible only in a `SQL_ASCII` or other non-UTF-8 database) is refused before anything is stored, with SQLSTATE `XX000` raised by pgrx while decoding the argument. Valid UTF-8 bytes written from a non-UTF-8 database are stored unchanged and read back as UTF-8.
- **Requires `shared_preload_libraries`.** A no-preload mode built on PG17's DSM registry is possible.
- **Tested on PostgreSQL 15, 16, 17, 18 and 19** (CI matrix). The upgrade from 0.1.0 is tested on 15-18 only: 0.1.0 was never built for 19, so a PostgreSQL 19 server starts on 1.0.0.
- **One lock for all sorted sets.** Sorted-set writes are serialized; reads run in parallel. Striping the pool per set is the next step if contention shows up.
- **No benchmark yet for rate limiting.** `bench/run.sh` covers SET, GET, INCR, ZADD and PFADD.

## License

[PostgreSQL License](LICENSE) © 2026 Murat Ay.
