# Migration guide

This guide covers three moves:
- [upgrading pg_kv 0.1.0 to 1.0.0](#upgrading-from-010-to-100);
- [moving a cache from Redis or Valkey](#moving-from-redis-or-valkey);
- [moving a cache from an `UNLOGGED` table](#moving-from-an-unlogged-table).

## Mandatory warnings

Read these before you start. They apply to every pg_kv deployment, and to every migration below.

> [!WARNING]
> - **KV OPERATIONS ARE NOT TRANSACTIONAL. ROLLBACK DOES NOT UNDO KV OPERATIONS.**
> - **DATA IS NOT REPLICATED. ALL DATA IS LOST AFTER A POSTGRESQL RESTART OR FAILOVER. DESIGN LOCKS AND SESSIONS ACCORDINGLY.**
> - **`shared_preload_libraries` IS REQUIRED. pg_kv DOES NOT WORK ON MANAGED SERVICES THAT DO NOT ALLOW THIS CONFIGURATION, INCLUDING TYPICAL RESTRICTED RDS DEPLOYMENTS. VERIFY PROVIDER-SPECIFIC SUPPORT.**
> - **PGBOUNCER IS RECOMMENDED TO CONTROL CONNECTION OVERHEAD AND DATABASE CONNECTION PRESSURE.**

These additionally apply to the upgrade from 0.1.0:

> [!WARNING]
> - **THE UPGRADE NEEDS A FULL POSTGRESQL RESTART, AND THE RESTART EMPTIES THE CACHE.** The shared-memory layout changed. Every key, counter, rate-limit bucket, sorted set and lock is gone afterwards. Plan the restart like any other, and make sure the application tolerates an empty cache.
> - **LOCKS HELD ACROSS THE RESTART ARE RELEASED WITHOUT THEIR HOLDERS KNOWING.** A process that held a `kv.lock` before the restart may still believe it does, while another one takes the same lock. Stop lock holders, or let their work fail safely, before you restart.
> - **RUN `ALTER EXTENSION pg_kv UPDATE` IN EVERY DATABASE THAT HAS THE EXTENSION, RIGHT AFTER THE RESTART.** The keyspace is shared by the whole cluster, but the SQL functions belong to each database. Until a database is updated, `kv.stats()` fails there (`42883`, its 0.1.0 entry point is gone) and none of the new functions exist. The other 0.1.0 functions keep working.
> - **DROP VIEWS AND FUNCTIONS THAT DEPEND ON `kv.stats()` BEFORE THE UPDATE, AND CREATE THEM AGAIN AFTER IT.** `kv.stats()` gains columns, so the update drops and recreates it. With a dependent view the update fails with `2BP01` and changes nothing.
> - **THERE IS NO DOWNGRADE SCRIPT.** To go back, see [rolling back](#rolling-back).
> - **SHARED MEMORY GROWS BY ABOUT 28 MB WITH DEFAULT SETTINGS** (71 MB to 99 MB on the same `pg_kv.max_entries`), for the hash and set pools that are now on by default. Check that the server has the memory, or lower `pg_kv.max_hash_fields` / `pg_kv.max_set_members`.

## Upgrading from 0.1.0 to 1.0.0

### Steps

1. **Check for dependencies on `kv.stats()`** in every database that has pg_kv:

   ```sql
   SELECT DISTINCT d.classid::regclass AS catalog, d.objid, pg_describe_object(d.classid, d.objid, d.objsubid) AS object
   FROM pg_depend d
   WHERE d.refobjid = 'kv.stats()'::regprocedure AND d.deptype = 'n';
   ```

   Drop what it lists. Keep the definitions, so you can create them again in step 6. Dependencies through `pg_rewrite` are views. A SQL function with a `BEGIN ATOMIC` body is listed too. A plain-string function body is not tracked, and it keeps working after the update.

2. **Install the 1.0.0 files** next to the 0.1.0 ones. A 1.0.0 package (or `cargo pgrx install`) adds `pg_kv--1.0.0.sql` and `pg_kv--0.1.0--1.0.0.sql` and replaces `pg_kv.so` and `pg_kv.control`. With Docker, switch the image to the 1.0.0 tag and keep the same data volume.

3. **Review the settings.** All 0.1.0 settings keep their names and meaning. 1.0.0 adds:
   - the hash and set pools, on by default;
   - lock and observability settings;
   - one capacity setting per probabilistic type (HyperLogLog, Bloom, Cuckoo, Count-Min, Top-K, bitmaps), all 0 (off) by default.

   See [Configuration](../README.md#configuration-postgresqlconf-restart-required). Every new setting needs a restart, so set them now.

4. **Restart PostgreSQL** (a reload is not enough). The cache is now empty.

5. **Update the extension in every database** that has it:

   ```sql
   SELECT datname FROM pg_database WHERE datallowconn;   -- then, in each one that has pg_kv:
   ALTER EXTENSION pg_kv UPDATE TO '1.0.0';
   SELECT extversion FROM pg_extension WHERE extname = 'pg_kv';   -- 1.0.0
   ```

   The update runs in one transaction: if it fails, nothing changed. Like `CREATE EXTENSION`, it refuses to run on a server that does not preload pg_kv.

6. **Create the dependent objects again** that you dropped in step 1. `kv.stats()` keeps every 0.1.0 column, with the same names and order. Columns are only ever appended, so `SELECT *` consumers see new columns at the end.

7. **Check the result.** Run `SELECT kv.verify()` as the owner, and `SELECT * FROM kv.stats()`.

Privileges carry over: `USAGE` on schema `kv` and anything granted on the 0.1.0 functions stay as they were. `kv.flush()` and `kv.verify()` stay owner-only. The new break-glass and reset functions, `kv.force_unlock()` and `kv.stats_reset()`, are owner-only too.

### What changes for existing callers

The 0.1.0 functions keep their signatures. These behaviours changed:
- **TTLs, LRU timestamps and token buckets use the monotonic boot clock.** Wall-clock steps and NTP corrections no longer shorten or extend TTLs.
- **Keys are hashed with a random per-start seed** (SipHash-1-3). This defends against hash flooding. Eviction order and slot placement differ from 0.1.0 and from one start to the next.
- **A full shard evicts by sampling 16 entries.** Before, an insert into a full shard scanned the whole shard for expired entries. Now an expired entry found in the sample is reclaimed first, as in Redis.
- **New kinds of key.** A key can now hold a hash, a set, binary or JSON data, a lock or a probabilistic structure. `kv.get` on any of them raises `WRONGTYPE` (`42809`), like `kv.get` on a sorted set in 0.1.0.
- **`kv.set` and `kv.del` on a live lock fail with `55006`.** Eviction never removes a lock.
- **`kv.stats()` has more columns**, appended after the 0.1.0 ones, and is now a SQL function.
- **New error codes**, all listed under [Error codes](../README.md#error-codes):
  - `54000` when a hash, set or probabilistic region is full;
  - `55000` when a disabled type is used;
  - `42710` when a structure is reserved on an existing key;
  - `42704` when a Count-Min or Top-K structure is used on a missing key;
  - `22021` for stored text that is not valid UTF-8.

### Rolling back

There is no 1.0.0 → 0.1.0 script. The cache is empty after every restart anyway, so roll back by reinstalling:
1. Install the 0.1.0 files.
2. Restart PostgreSQL.
3. In every database: `DROP EXTENSION pg_kv; CREATE EXTENSION pg_kv VERSION '0.1.0';`
4. Create the objects that depended on the extension again, and the grants on schema `kv`.

## Moving from Redis or Valkey

pg_kv implements a subset of Redis' commands as SQL functions in schema `kv`. Arguments and results follow Redis unless the table says otherwise. TTLs are `interval`s, and `kv.ttl` returns milliseconds, like `PTTL`.

| Redis / Valkey | pg_kv |
|---|---|
| `SET k v [EX s]` | `kv.set(k, v, interval '<s> seconds')` |
| `SET k v NX` / `XX` | `kv.set_nx(k, v [, ttl])` / `kv.set_xx(k, v [, ttl])`, returning whether it stored |
| `GET`, `DEL` | `kv.get(k)`, `kv.del(k)` |
| `INCR`, `INCRBY k n` | `kv.incr(k)`, `kv.incr(k, n)` |
| `EXPIRE` / `PEXPIRE`, `PTTL` | `kv.expire(k, interval)`, `kv.ttl(k)` (ms; `-1` no TTL, `-2` missing) |
| `SET k token NX PX ms` + Lua unlock | `kv.lock(k, token, ttl)`, `kv.unlock(k, token)`, `kv.extend(k, token, ttl)` |
| `ZADD`, `ZINCRBY`, `ZSCORE`, `ZRANK`, `ZREVRANK`, `ZRANGE`, `ZREM`, `ZCARD` | `kv.zadd(k, member, score)` (one member per call), `kv.zincrby`, `kv.zscore`, `kv.zrank`, `kv.zrevrank`, `kv.zrange(k, start, stop, reverse)`, `kv.zrem`, `kv.zcard` |
| `HSET`, `HGET`, `HDEL`, `HGETALL`, `HINCRBY`, `HLEN`, `HEXISTS` | `kv.hset(k, field, value)` (one field per call), `kv.hget`, `kv.hdel`, `kv.hgetall` (rows), `kv.hincrby`, `kv.hlen`, `kv.hexists` |
| `SADD`, `SREM`, `SISMEMBER`, `SMEMBERS`, `SCARD` | `kv.sadd(k, member)` (one member per call), `kv.srem`, `kv.sismember`, `kv.smembers` (rows), `kv.scard` |
| `PFADD`, `PFCOUNT`, `PFMERGE` | `kv.pfadd`, `kv.pfcount`, `kv.pfmerge` (variadic) |
| `BF.*`, `CF.*`, `CMS.*`, `TOPK.*` (Redis Stack / RedisBloom) | `kv.bf_*`, `kv.cf_*`, `kv.cms_*`, `kv.topk_*`; filters do not scale: a full one fails with `54000` |
| `SETBIT`, `GETBIT`, `BITCOUNT`, `BITPOS` | `kv.setbit`, `kv.getbit`, `kv.bitcount`, `kv.bitpos`; a bitmap has a fixed size (`pg_kv.bitmap_bytes`) |
| `FLUSHALL` | `kv.flush()` (owner-only) |
| a rate limiter in Lua | `kv.rate_limit(k, capacity, per [, cost])`, `kv.rate_limit_info` |

What is different, besides the mandatory warnings:
- **No `MULTI`/`EXEC`, `WATCH`, Lua scripts, pub/sub, streams, lists, `KEYS`/`SCAN` or persistence.** Each function call is atomic on its key. A PL/pgSQL function that calls several is not atomic as a whole.
- **Inside a transaction, a pg_kv call takes effect at once and stays even on rollback.** Calls in a trigger or a long transaction are visible to other sessions before the transaction commits.
- **Fixed sizes.** Keys, values, members and fields have maximum sizes, and every pool and region is preallocated. An oversized argument, a full pool or a full region fails with `54000`: no element is evicted to make room. When the keyspace itself is full, whole keys of any kind except locks are evicted (sampled LRU), as with `allkeys-lru`.
- **Missing keys:** reads return `NULL`, `0` or no rows as Redis does. Adding to a Count-Min or Top-K structure that was never created fails with `42704`, as in Redis.
- **One keyspace per PostgreSQL cluster, shared by every database.** Prefix keys per application or tenant.
- **Throughput per round trip is lower than Redis'**: a SQL statement costs more to parse and run than a RESP command. Measure your own workload with `bench/run.sh`, which runs pg_kv, Redis and Valkey on the same machine. Use connection pooling (PgBouncer) and `-M prepared`-style prepared statements in drivers.
- **Moving data:** treat the move as a cold start and let the cache refill from its source of truth. Copying a live Redis dataset key by key is possible with a script (`SCAN` + `kv.set`), but rarely worth it for a cache.

## Moving from an `UNLOGGED` table

An `UNLOGGED` cache table survives a clean restart. pg_kv does not: **every restart, crash or failover empties it.** That is the one behaviour to design for. In exchange, updates rewrite nothing and leave no dead tuples, so there is no VACUUM, no table bloat and no WAL.

| `UNLOGGED` table | pg_kv |
|---|---|
| `INSERT ... ON CONFLICT (k) DO UPDATE SET v = ...` | `kv.set(k, v [, ttl])` |
| `SELECT v FROM cache WHERE k = $1 AND (expires_at IS NULL OR expires_at > now())` | `kv.get(k)`: TTLs are enforced on read, and a background worker reclaims expired keys |
| a counter row `UPDATE ... SET n = n + 1 RETURNING n` | `kv.incr(k)` |
| `DELETE FROM cache WHERE expires_at < now()` (cron) | nothing to schedule |
| table size grows with the data | fixed shared memory, sized by `pg_kv.max_entries` and the pool settings |

What to check before switching:
- **Restart semantics:** an empty cache after a restart must be acceptable.
- **Transactions:** code that relied on rolling back a cache write together with other changes must stop relying on it.
- **Sizes:** keys and values must fit the slot sizes (`pg_kv.max_key_bytes`, `pg_kv.max_value_bytes`), and the number of keys must fit `pg_kv.max_entries`. Past that, the least recently used keys are evicted.
- **Access:** grant `USAGE` on schema `kv` to the roles that use the cache.
