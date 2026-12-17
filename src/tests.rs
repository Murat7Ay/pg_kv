// Included by lib.rs into `mod tests` (a #[pg_schema] module).
// `#[pg_test]` tests, run by `cargo pgrx test` (Docker target `pgrx-test`,
// see `ci/pgrx-test.sh`).
//
// They complement the SQL + pgbench suite in `test/`: these pin down single-
// session semantics function by function (return values, SQLSTATEs,
// `kv.verify()` after mutations); concurrency, eviction under load and server
// configurations stay in `test/run.sh`.
//
// The cache is shared by the whole cluster and is not transactional, so the
// per-test transaction rollback does not isolate tests: each test uses its own
// key prefix, cleans up, and must not call `kv.flush()`. The tests run one at a
// time (RUST_TEST_THREADS=1 in the Dockerfile): they share one cache, and the
// capacity test below fills a shard. The test server has 1024 keys in 4 shards (256 per shard, lock
// quota 128), a 512-node sorted-set pool, and its sweeper never runs (see `pg_test` in lib.rs).

use pgrx::prelude::*;

fn one<T: pgrx::IntoDatum + pgrx::FromDatum>(sql: &str) -> Option<T> {
    Spi::get_one::<T>(sql).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

fn yes(sql: &str) {
    assert_eq!(one::<bool>(sql), Some(true), "expected true: {sql}");
}

fn no(sql: &str) {
    assert_eq!(one::<bool>(sql), Some(false), "expected false: {sql}");
}

fn text(sql: &str) -> Option<String> {
    one::<String>(sql)
}

/// Asserts that `stmt` raises the PL/pgSQL condition `condition` (a SQLSTATE
/// name such as `object_in_use`), i.e. checks the SQLSTATE, not the message.
fn raises(stmt: &str, condition: &str) {
    Spi::run(&format!(
        "DO $test$ BEGIN PERFORM {stmt}; RAISE EXCEPTION 'no error from: %', $q${stmt}$q$; \
         EXCEPTION WHEN {condition} THEN NULL; END $test$"
    ))
    .unwrap_or_else(|e| panic!("{stmt} did not raise {condition}: {e}"));
}

fn verify() {
    assert!(one::<i64>("SELECT kv.verify()").is_some_and(|n| n >= 0));
}

#[pg_test]
fn set_nx_and_set_xx() {
    no("SELECT kv.set_xx('t1:a', 'v')");
    assert_eq!(text("SELECT kv.get('t1:a')"), None);
    yes("SELECT kv.set_nx('t1:a', '1')");
    no("SELECT kv.set_nx('t1:a', '2')");
    assert_eq!(text("SELECT kv.get('t1:a')").as_deref(), Some("1"));
    yes("SELECT kv.set_xx('t1:a', '3', interval '1 hour')");
    assert_eq!(text("SELECT kv.get('t1:a')").as_deref(), Some("3"));
    assert!(one::<i64>("SELECT kv.ttl('t1:a')").is_some_and(|t| t > 3_500_000));
    yes("SELECT kv.set_xx('t1:a', '4')");
    assert_eq!(one::<i64>("SELECT kv.ttl('t1:a')"), Some(-1));
    // other kinds count as existing; set_xx replaces them by a string
    Spi::run("SELECT kv.zadd('t1:z', 'm', 1)").unwrap();
    no("SELECT kv.set_nx('t1:z', 'v')");
    yes("SELECT kv.set_xx('t1:z', 'v')");
    assert_eq!(text("SELECT kv.get('t1:z')").as_deref(), Some("v"));
    raises("kv.set_nx('t1:b', 'v', interval '0 seconds')", "invalid_parameter_value");
    raises("kv.set_nx('t1:b', repeat('v', 100000))", "program_limit_exceeded");
    Spi::run("SELECT kv.del('t1:a'), kv.del('t1:z')").unwrap();
    verify();
}

#[pg_test]
fn set_nx_on_expired_key() {
    Spi::run("SELECT kv.set('t2:a', 'old', interval '20 milliseconds'), pg_sleep(0.05)").unwrap();
    no("SELECT kv.set_xx('t2:a', 'x')");
    yes("SELECT kv.set_nx('t2:a', 'new')");
    assert_eq!(text("SELECT kv.get('t2:a')").as_deref(), Some("new"));
    Spi::run("SELECT kv.del('t2:a')").unwrap();
    verify();
}

#[pg_test]
fn lock_lifecycle() {
    yes("SELECT kv.lock('t3:l', 'a', interval '1 hour')");
    no("SELECT kv.lock('t3:l', 'b', interval '1 hour')");
    no("SELECT kv.lock('t3:l', 'a', interval '1 hour')");
    assert_eq!(text("SELECT kv.get('t3:l')").as_deref(), Some("a"));
    no("SELECT kv.unlock('t3:l', 'b')");
    no("SELECT kv.extend('t3:l', 'b', interval '2 hours')");
    yes("SELECT kv.extend('t3:l', 'a', interval '2 hours')");
    assert!(one::<i64>("SELECT kv.ttl('t3:l')").is_some_and(|t| t > 3_600_000));
    yes("SELECT kv.unlock('t3:l', 'a')");
    no("SELECT kv.unlock('t3:l', 'a')");
    no("SELECT kv.extend('t3:l', 'a', interval '1 second')");
    yes("SELECT kv.lock('t3:l', 'b', interval '1 hour')");
    yes("SELECT kv.unlock('t3:l', 'b')");
    verify();
}

#[pg_test]
fn expired_lock_is_free_and_stale_owner_is_powerless() {
    yes("SELECT kv.lock('t4:l', 'a', interval '20 milliseconds')");
    Spi::run("SELECT pg_sleep(0.05)").unwrap();
    no("SELECT kv.extend('t4:l', 'a', interval '1 hour')");
    no("SELECT kv.unlock('t4:l', 'a')");
    yes("SELECT kv.lock('t4:l', 'b', interval '1 hour')");
    no("SELECT kv.unlock('t4:l', 'a')");
    assert_eq!(text("SELECT kv.get('t4:l')").as_deref(), Some("b"));
    yes("SELECT kv.unlock('t4:l', 'b')");
    verify();
}

#[pg_test]
fn ordinary_writes_cannot_touch_a_live_lock() {
    yes("SELECT kv.lock('t5:l', 'a', interval '1 hour')");
    raises("kv.set('t5:l', 'x')", "object_in_use");
    raises("kv.set_xx('t5:l', 'x')", "object_in_use");
    raises("kv.del('t5:l')", "object_in_use");
    raises("kv.expire('t5:l', interval '1 second')", "object_in_use");
    raises("kv.expire('t5:l', NULL)", "object_in_use");
    raises("kv.incr('t5:l')", "wrong_object_type");
    raises("kv.zadd('t5:l', 'm', 1)", "wrong_object_type");
    raises("kv.rate_limit('t5:l', 10, interval '1 minute')", "wrong_object_type");
    no("SELECT kv.set_nx('t5:l', 'x')");
    // nothing above changed the lock
    assert_eq!(text("SELECT kv.get('t5:l')").as_deref(), Some("a"));
    assert!(one::<i64>("SELECT kv.ttl('t5:l')").is_some_and(|t| t > 3_500_000));
    yes("SELECT kv.unlock('t5:l', 'a')");
    verify();
}

#[pg_test]
fn lock_functions_reject_other_kinds() {
    Spi::run("SELECT kv.set('t6:s', 'a'), kv.zadd('t6:z', 'm', 1)").unwrap();
    no("SELECT kv.lock('t6:s', 'a', interval '1 second')");
    raises("kv.unlock('t6:s', 'a')", "wrong_object_type");
    raises("kv.extend('t6:s', 'a', interval '1 second')", "wrong_object_type");
    raises("kv.unlock('t6:z', 'a')", "wrong_object_type");
    raises("kv.force_unlock('t6:s')", "wrong_object_type");
    assert_eq!(text("SELECT kv.get('t6:s')").as_deref(), Some("a"));
    Spi::run("SELECT kv.del('t6:s'), kv.del('t6:z')").unwrap();
    verify();
}

#[pg_test]
fn force_unlock_breaks_any_lock() {
    yes("SELECT kv.lock('t7:l', 'a', interval '1 hour')");
    yes("SELECT kv.force_unlock('t7:l')");
    no("SELECT kv.force_unlock('t7:l')");
    assert_eq!(text("SELECT kv.get('t7:l')"), None);
    verify();
}

#[pg_test]
fn lock_argument_validation() {
    raises("kv.lock('t8:l', 'a', interval '0 seconds')", "invalid_parameter_value");
    raises("kv.lock('t8:l', 'a', interval '-1 second')", "invalid_parameter_value");
    raises("kv.lock('t8:l', '', interval '1 second')", "invalid_parameter_value");
    raises("kv.unlock('t8:l', '')", "invalid_parameter_value");
    raises("kv.extend('t8:l', '', interval '1 second')", "invalid_parameter_value");
    raises("kv.extend('t8:l', 'a', interval '0 seconds')", "invalid_parameter_value");
    raises("kv.lock(repeat('k', 100000), 'a', interval '1 second')", "program_limit_exceeded");
    raises("kv.lock('t8:l', repeat('t', 100000), interval '1 second')", "program_limit_exceeded");
    // STRICT: NULL in, NULL out, and no lock taken
    assert_eq!(one::<bool>("SELECT kv.lock('t8:l', 'a', NULL)"), None);
    assert_eq!(text("SELECT kv.get('t8:l')"), None);
    no("SELECT kv.unlock(repeat('k', 100000), 'a')");
}

#[pg_test]
fn lock_is_not_transactional() {
    // The test runs inside a transaction that pgrx rolls back afterwards; a
    // subtransaction rollback must not undo the lock either.
    Spi::run(
        "DO $$ BEGIN
           BEGIN
             PERFORM kv.lock('t9:l', 'a', interval '1 hour');
             RAISE EXCEPTION 'roll back';
           EXCEPTION WHEN raise_exception THEN NULL;
           END;
         END $$",
    )
    .unwrap();
    yes("SELECT kv.unlock('t9:l', 'a')");
}

#[pg_test]
fn stats_report_locks() {
    yes("SELECT kv.lock('t10:l', 'a', interval '1 hour')");
    assert!(one::<i64>("SELECT locks FROM kv.stats()").is_some_and(|n| n >= 1));
    assert!(one::<i64>("SELECT lock_capacity_per_shard FROM kv.stats()").is_some_and(|n| n >= 1));
    assert!(one::<i64>("SELECT locks_fullest_shard FROM kv.stats()").is_some_and(|n| n >= 1));
    yes("SELECT kv.unlock('t10:l', 'a')");
    verify();
}

#[pg_test]
fn lock_quota_and_on_demand_reclamation() {
    assert_eq!(one::<i64>("SELECT lock_capacity_per_shard FROM kv.stats()"), Some(128));
    let rejections = one::<i64>("SELECT lock_rejections FROM kv.stats()").unwrap();
    // Take locks until one shard reaches its quota (54000).
    Spi::run(
        "DO $$ DECLARE n int := 0; BEGIN
           LOOP
             BEGIN
               IF NOT kv.lock('t11:' || n + 1, 't', interval '1 hour') THEN
                 RAISE EXCEPTION 'fresh lock not acquired';
               END IF;
               n := n + 1;
             EXCEPTION WHEN program_limit_exceeded THEN EXIT;
             END;
             EXIT WHEN n >= 600;
           END LOOP;
           PERFORM kv.set('t11:n', n::text);
         END $$",
    )
    .unwrap();
    let n: i64 = text("SELECT kv.get('t11:n')").unwrap().parse().unwrap();
    Spi::run("SELECT kv.del('t11:n')").unwrap();
    assert!((128..600).contains(&n), "{n} locks before the quota");
    raises(&format!("kv.lock('t11:{}', 't', interval '1 hour')", n + 1), "program_limit_exceeded");
    assert!(one::<i64>("SELECT lock_rejections FROM kv.stats()").unwrap() >= rejections + 2);
    assert_eq!(one::<i64>("SELECT locks_fullest_shard FROM kv.stats()"), Some(128));
    // Ordinary keys still fit in the shard at its lock quota.
    Spi::run(&format!("SELECT kv.set('t11:{0}', 'v'), kv.del('t11:{0}')", n + 1)).unwrap();
    // Let every lock expire through its owner. The sweeper is off, so only
    // kv.lock's own purge can reclaim them.
    yes(&format!("SELECT bool_and(kv.extend('t11:' || i, 't', interval '1 millisecond')) FROM generate_series(1, {n}) i"));
    Spi::run("SELECT pg_sleep(0.02)").unwrap();
    let (locks, expired) = (
        one::<i64>("SELECT locks FROM kv.stats()").unwrap(),
        one::<i64>("SELECT expired FROM kv.stats()").unwrap(),
    );
    assert!(locks >= n, "expired locks are counted until reclaimed: {locks} locks, n = {n}, expired counter {expired}");
    // The same keys again: shards at their quota must purge expired locks.
    yes(&format!("SELECT bool_and(kv.lock('t11:' || i, 'u', interval '1 hour')) FROM generate_series(1, {n}) i"));
    assert_eq!(one::<i64>("SELECT locks_fullest_shard FROM kv.stats()"), Some(128));
    yes(&format!("SELECT bool_and(kv.unlock('t11:' || i, 'u')) FROM generate_series(1, {n}) i"));
    verify();
}

#[pg_test]
fn full_shards_reclaim_expired_entries_before_evicting() {
    // Fill the whole (tiny) cache with short-lived entries and let them expire.
    // The sweeper is off, so only inserts can reclaim them.
    Spi::run("SELECT count(kv.set('t12:e' || i, 'v', interval '20 milliseconds')) FROM generate_series(1, 2000) i").unwrap();
    Spi::run("SELECT pg_sleep(0.05)").unwrap();
    let (ev0, ex0) = (
        one::<i64>("SELECT evictions FROM kv.stats()").unwrap(),
        one::<i64>("SELECT expired FROM kv.stats()").unwrap(),
    );
    // 300 inserts into full shards (~75 of 256 slots each): each insert samples
    // up to 16 live entries, finds an expired one among them and reclaims it
    // instead of evicting a live entry. (Sampling is approximate, as in Redis:
    // once live entries dominate a shard, a sample can miss the expired ones.)
    Spi::run("SELECT count(kv.set('t12:n' || i, 'v')) FROM generate_series(1, 300) i").unwrap();
    let (ev, ex) = (
        one::<i64>("SELECT evictions FROM kv.stats()").unwrap() - ev0,
        one::<i64>("SELECT expired FROM kv.stats()").unwrap() - ex0,
    );
    assert_eq!(ev, 0, "a live entry was evicted while expired ones were left ({ex} reclaimed)");
    assert!(ex >= 1, "nothing was reclaimed");
    yes("SELECT bool_and(kv.get('t12:n' || i) = 'v') FROM generate_series(1, 300) i");
    Spi::run("SELECT count(kv.del('t12:n' || i)) FROM generate_series(1, 300) i").unwrap();
    verify();
}

// ---------------------------------------------------------- element pools

fn zset_used() -> i64 {
    one::<i64>("SELECT zset_members FROM kv.stats()").unwrap_or(-1)
}

/// Every way a sorted set goes away (zrem of the last member, del, set over
/// it, expiry, eviction) returns its nodes to the pool, and kv.verify()'s
/// global accounting agrees at each step.
#[pg_test]
fn element_pool_reclaims_nodes_on_every_removal_path() {
    let base = zset_used();
    Spi::run("SELECT kv.zadd('tp:a', 'm' || i, i) FROM generate_series(1, 50) i").unwrap();
    assert_eq!(zset_used(), base + 50);
    verify();
    // zrem down to empty deletes the key.
    Spi::run("SELECT kv.zrem('tp:a', 'm' || i) FROM generate_series(1, 50) i").unwrap();
    assert_eq!(zset_used(), base);
    assert_eq!(one::<i64>("SELECT kv.zcard('tp:a')"), Some(0));
    // del
    Spi::run("SELECT kv.zadd('tp:b', 'm' || i, i) FROM generate_series(1, 30) i").unwrap();
    yes("SELECT kv.del('tp:b')");
    assert_eq!(zset_used(), base);
    // set over a sorted set
    Spi::run("SELECT kv.zadd('tp:c', 'm' || i, i) FROM generate_series(1, 30) i").unwrap();
    Spi::run("SELECT kv.set('tp:c', 'plain')").unwrap();
    assert_eq!(zset_used(), base);
    yes("SELECT kv.del('tp:c')");
    // expiry, reclaimed when the key is next written
    Spi::run("SELECT kv.zadd('tp:d', 'm' || i, i) FROM generate_series(1, 30) i").unwrap();
    yes("SELECT kv.expire('tp:d', interval '1 millisecond')");
    Spi::run("SELECT pg_sleep(0.01)").unwrap();
    assert_eq!(one::<i64>("SELECT kv.zcard('tp:d')"), Some(0));
    yes("SELECT kv.zadd('tp:d', 'x', 1)");
    assert_eq!(zset_used(), base + 1);
    yes("SELECT kv.zrem('tp:d', 'x')");
    assert_eq!(zset_used(), base);
    verify();
}

/// A full pool refuses new members with 54000 and leaves existing data and
/// the accounting intact; freeing a member makes room again.
#[pg_test]
fn element_pool_full_is_a_clean_error() {
    let base = zset_used();
    let free = 512 - base;
    Spi::run(&format!("SELECT kv.zadd('tq:' || (i % 7), 'm' || i, i) FROM generate_series(1, {free}) i")).unwrap();
    assert_eq!(zset_used(), 512);
    raises("kv.zadd('tq:0', 'one-more', 1)", "program_limit_exceeded");
    raises("kv.zadd('tq:new', 'one-more', 1)", "program_limit_exceeded");
    // The refused zadd on a new key did not leave an empty sorted set behind.
    assert_eq!(one::<i64>("SELECT kv.zcard('tq:new')"), Some(0));
    no("SELECT kv.del('tq:new')");
    // Updating an existing member needs no node.
    assert_eq!(one::<f64>("SELECT kv.zincrby('tq:1', 'm1', 1)"), Some(2.0));
    verify();
    yes("SELECT kv.zrem('tq:1', 'm1')");
    yes("SELECT kv.zadd('tq:new', 'one-more', 1)");
    assert_eq!(zset_used(), 512);
    for k in ["tq:0", "tq:1", "tq:2", "tq:3", "tq:4", "tq:5", "tq:6", "tq:new"] {
        Spi::run(&format!("SELECT kv.del('{k}')")).unwrap();
    }
    assert_eq!(zset_used(), base);
    verify();
}

/// Evicting a sorted-set key frees its nodes (shard lock, then pool lock).
#[pg_test]
fn element_pool_nodes_are_freed_when_a_sorted_set_is_evicted() {
    let base = zset_used();
    Spi::run("SELECT kv.zadd('te:z' || i, 'm', 1) FROM generate_series(1, 100) i").unwrap();
    assert_eq!(zset_used(), base + 100);
    // 4000 string keys into a 1024-key cache evict everything older, the
    // sorted sets included.
    Spi::run("SELECT kv.set('te:s' || i, 'v') FROM generate_series(1, 4000) i").unwrap();
    let left = one::<i64>("SELECT count(*) FROM generate_series(1, 100) i WHERE kv.zcard('te:z' || i) > 0").unwrap_or(-1);
    assert_eq!(zset_used(), base + left);
    assert!(left < 100, "no sorted set was evicted");
    verify();
    Spi::run("SELECT kv.del('te:z' || i) FROM generate_series(1, 100) i").unwrap();
    Spi::run("SELECT kv.del('te:s' || i) FROM generate_series(1, 4000) i").unwrap();
    assert_eq!(zset_used(), base);
}

// ------------------------------------------------------------------ hashes

fn hash_used() -> i64 {
    one::<i64>("SELECT hash_fields FROM kv.stats()").unwrap_or(-1)
}

#[pg_test]
fn hash_basics_and_errors() {
    yes("SELECT kv.hset('th:a', 'f', 'v1')");
    no("SELECT kv.hset('th:a', 'f', 'v2')");
    assert_eq!(text("SELECT kv.hget('th:a', 'f')").as_deref(), Some("v2"));
    assert_eq!(one::<i64>("SELECT kv.hincrby('th:a', 'n', 5)"), Some(5));
    assert_eq!(one::<i64>("SELECT kv.hlen('th:a')"), Some(2));
    yes("SELECT kv.hexists('th:a', 'n')");
    assert_eq!(text("SELECT string_agg(field, ',') FROM kv.hgetall('th:a')").as_deref(), Some("f,n"));
    raises("kv.hincrby('th:a', 'f')", "invalid_text_representation");
    raises("kv.get('th:a')", "wrong_object_type");
    Spi::run("SELECT kv.set('th:s', 'x')").unwrap();
    raises("kv.hset('th:s', 'f', 'v')", "wrong_object_type");
    raises("kv.hset('th:a', repeat('f', 65), 'v')", "program_limit_exceeded");
    raises("kv.hset('th:a', 'f', repeat('v', 257))", "program_limit_exceeded");
    yes("SELECT kv.hdel('th:a', 'f')");
    yes("SELECT kv.hdel('th:a', 'n')");
    assert_eq!(one::<i64>("SELECT kv.ttl('th:a')"), Some(-2), "an emptied hash is deleted");
    yes("SELECT kv.del('th:s')");
    verify();
}

/// Every way a hash goes away frees its fields; a full pool is a clean 54000.
#[pg_test]
fn hash_pool_reclamation_and_exhaustion() {
    let base = hash_used();
    Spi::run("SELECT kv.hset('tr:a', 'f' || i, 'v') FROM generate_series(1, 40) i").unwrap();
    assert_eq!(hash_used(), base + 40);
    yes("SELECT kv.del('tr:a')");
    Spi::run("SELECT kv.hset('tr:b', 'f' || i, 'v') FROM generate_series(1, 40) i").unwrap();
    Spi::run("SELECT kv.set('tr:b', 'plain')").unwrap();
    yes("SELECT kv.del('tr:b')");
    Spi::run("SELECT kv.hset('tr:c', 'f' || i, 'v') FROM generate_series(1, 40) i").unwrap();
    yes("SELECT kv.expire('tr:c', interval '1 millisecond')");
    Spi::run("SELECT pg_sleep(0.01)").unwrap();
    yes("SELECT kv.hset('tr:c', 'x', 'v')");
    assert_eq!(hash_used(), base + 1, "the expired hash's fields were freed");
    yes("SELECT kv.del('tr:c')");
    assert_eq!(hash_used(), base);
    // Exhaustion (the test server has 256 hash fields).
    let free = 256 - base;
    Spi::run(&format!("SELECT kv.hset('tr:full' || (i % 5), 'f' || i, 'v') FROM generate_series(1, {free}) i")).unwrap();
    raises("kv.hset('tr:full0', 'more', 'v')", "program_limit_exceeded");
    raises("kv.hset('tr:new', 'more', 'v')", "program_limit_exceeded");
    assert_eq!(one::<i64>("SELECT kv.ttl('tr:new')"), Some(-2));
    verify();
    Spi::run("SELECT kv.del('tr:full' || i) FROM generate_series(0, 4) i").unwrap();
    assert_eq!(hash_used(), base);
    // Eviction frees the fields of evicted hashes.
    Spi::run("SELECT kv.hset('tv:h' || i, 'f', 'v') FROM generate_series(1, 100) i").unwrap();
    Spi::run("SELECT kv.set('tv:s' || i, 'v') FROM generate_series(1, 4000) i").unwrap();
    let left = one::<i64>("SELECT count(*) FROM generate_series(1, 100) i WHERE kv.hlen('tv:h' || i) > 0").unwrap_or(-1);
    assert!(left < 100, "no hash was evicted");
    assert_eq!(hash_used(), base + left);
    verify();
    Spi::run("SELECT kv.del('tv:h' || i) FROM generate_series(1, 100) i").unwrap();
    Spi::run("SELECT kv.del('tv:s' || i) FROM generate_series(1, 4000) i").unwrap();
    assert_eq!(hash_used(), base);
}

// -------------------------------------------------------------------- sets

fn set_used() -> i64 {
    one::<i64>("SELECT set_members FROM kv.stats()").unwrap_or(-1)
}

#[pg_test]
fn set_basics_and_errors() {
    yes("SELECT kv.sadd('ts:a', 'x')");
    no("SELECT kv.sadd('ts:a', 'x')");
    yes("SELECT kv.sadd('ts:a', 'y')");
    assert_eq!(one::<i64>("SELECT kv.scard('ts:a')"), Some(2));
    yes("SELECT kv.sismember('ts:a', 'y')");
    no("SELECT kv.sismember('ts:a', 'z')");
    assert_eq!(text("SELECT string_agg(m, ',') FROM kv.smembers('ts:a') m").as_deref(), Some("x,y"));
    raises("kv.get('ts:a')", "wrong_object_type");
    raises("kv.hset('ts:a', 'f', 'v')", "wrong_object_type");
    raises("kv.sadd('ts:a', repeat('m', 65))", "program_limit_exceeded");
    yes("SELECT kv.srem('ts:a', 'x')");
    yes("SELECT kv.srem('ts:a', 'y')");
    assert_eq!(one::<i64>("SELECT kv.ttl('ts:a')"), Some(-2), "an emptied set is deleted");
    verify();
}

/// Every way a set goes away frees its members; a full pool is a clean 54000.
#[pg_test]
fn set_pool_reclamation_and_exhaustion() {
    let base = set_used();
    Spi::run("SELECT kv.sadd('tt:a', 'm' || i) FROM generate_series(1, 40) i").unwrap();
    assert_eq!(set_used(), base + 40);
    yes("SELECT kv.del('tt:a')");
    Spi::run("SELECT kv.sadd('tt:b', 'm' || i) FROM generate_series(1, 40) i").unwrap();
    Spi::run("SELECT kv.set('tt:b', 'plain')").unwrap();
    yes("SELECT kv.del('tt:b')");
    Spi::run("SELECT kv.sadd('tt:c', 'm' || i) FROM generate_series(1, 40) i").unwrap();
    yes("SELECT kv.expire('tt:c', interval '1 millisecond')");
    Spi::run("SELECT pg_sleep(0.01)").unwrap();
    yes("SELECT kv.sadd('tt:c', 'x')");
    assert_eq!(set_used(), base + 1, "the expired set's members were freed");
    yes("SELECT kv.del('tt:c')");
    assert_eq!(set_used(), base);
    let free = 256 - base;
    Spi::run(&format!("SELECT kv.sadd('tt:full' || (i % 5), 'm' || i) FROM generate_series(1, {free}) i")).unwrap();
    raises("kv.sadd('tt:full0', 'more')", "program_limit_exceeded");
    raises("kv.sadd('tt:new', 'more')", "program_limit_exceeded");
    assert_eq!(one::<i64>("SELECT kv.ttl('tt:new')"), Some(-2));
    verify();
    Spi::run("SELECT kv.del('tt:full' || i) FROM generate_series(0, 4) i").unwrap();
    assert_eq!(set_used(), base);
    Spi::run("SELECT kv.sadd('tw:s' || i, 'm') FROM generate_series(1, 100) i").unwrap();
    Spi::run("SELECT kv.set('tw:k' || i, 'v') FROM generate_series(1, 4000) i").unwrap();
    let left = one::<i64>("SELECT count(*) FROM generate_series(1, 100) i WHERE kv.scard('tw:s' || i) > 0").unwrap_or(-1);
    assert!(left < 100, "no set was evicted");
    assert_eq!(set_used(), base + left);
    verify();
    Spi::run("SELECT kv.del('tw:s' || i) FROM generate_series(1, 100) i").unwrap();
    Spi::run("SELECT kv.del('tw:k' || i) FROM generate_series(1, 4000) i").unwrap();
    assert_eq!(set_used(), base);
}

// ---------------------------------------------------------- bytea, jsonb

#[pg_test]
fn bytea_is_binary_safe_and_kinds_are_strict() {
    Spi::run("SELECT kv.set_bytea('tb:a', '\\x00ff0001'::bytea)").unwrap();
    assert_eq!(one::<Vec<u8>>("SELECT kv.get_bytea('tb:a')"), Some(vec![0, 255, 0, 1]));
    raises("kv.get('tb:a')", "wrong_object_type");
    Spi::run("SELECT kv.set('tb:s', 'x')").unwrap();
    raises("kv.get_bytea('tb:s')", "wrong_object_type");
    yes("SELECT kv.del('tb:a')");
    yes("SELECT kv.del('tb:s')");
    verify();
}

#[pg_test]
fn jsonb_keeps_jsonb_semantics() {
    Spi::run("SELECT kv.set_jsonb('tj:a', '{\"b\": 1, \"a\": 1.10, \"a\": 2.000}')").unwrap();
    yes("SELECT kv.get_jsonb('tj:a') = '{\"a\": 2.000, \"b\": 1}'::jsonb");
    assert_eq!(text("SELECT kv.get_jsonb('tj:a')::text").as_deref(), Some("{\"a\": 2.000, \"b\": 1}"));
    raises("kv._set_jsonb_text('tj:bad', '{')", "invalid_text_representation");
    raises("kv.get('tj:a')", "wrong_object_type");
    yes("SELECT kv.del('tj:a')");
    verify();
}

// ---------------------------------------------------------- observability

#[pg_test]
fn stats_by_type_matches_stats() {
    Spi::run("SELECT kv.hset('to:h', 'f' || i, 'v') FROM generate_series(1, 4) i").unwrap();
    Spi::run("SELECT kv.sadd('to:s', 'm')").unwrap();
    yes("SELECT (SELECT sum(keys) FROM kv.stats_by_type()) = (SELECT entries FROM kv.stats())");
    yes("SELECT (SELECT sum(memory_bytes) FROM kv.stats_by_type()) = (SELECT memory_used FROM kv.stats())");
    yes("SELECT (SELECT sum(elements) FROM kv.stats_by_type()) = \
         (SELECT zset_members + hash_fields + set_members FROM kv.stats())");
    Spi::run("SELECT kv.pfadd('to:p', 'x')").unwrap();
    yes("SELECT (SELECT sum(memory_bytes) FROM kv.stats_by_type()) = (SELECT memory_used FROM kv.stats())");
    yes("SELECT keys = 1 FROM kv.stats_by_type() WHERE kind = 'hyperloglog'");
    yes("SELECT elements >= 4 FROM kv.stats_by_type() WHERE kind = 'hash'");
    Spi::run("SELECT kv.stats_reset()").unwrap();
    yes("SELECT hits = 0 AND sets = 0 AND stats_reset IS NOT NULL FROM kv.stats()");
    yes("SELECT kv.del('to:h')");
    yes("SELECT kv.del('to:s')");
    yes("SELECT kv.del('to:p')");
}

fn hll_used() -> i64 {
    one::<i64>("SELECT hyperloglogs FROM kv.stats()").unwrap_or(-1)
}

#[pg_test]
fn hll_basics_and_accuracy() {
    let base = hll_used();
    yes("SELECT kv.pfadd('th:a', 'x', 'y', 'z')");
    no("SELECT kv.pfadd('th:a', 'x', 'y')");
    assert_eq!(one::<i64>("SELECT kv.pfcount('th:a')"), Some(3));
    assert_eq!(one::<i64>("SELECT kv.pfcount('th:missing')"), Some(0));
    yes("SELECT kv.pfadd('th:empty', VARIADIC ARRAY[]::text[])");
    assert_eq!(one::<i64>("SELECT kv.pfcount('th:empty')"), Some(0));
    assert_eq!(hll_used(), base + 2);

    // 20 000 distinct elements in two overlapping halves: each estimate and the
    // union within 3.25 % (four standard errors of p = 14).
    Spi::run("SELECT kv.pfadd('th:b', VARIADIC array_agg('e' || i)) FROM generate_series(1, 12000) i").unwrap();
    Spi::run("SELECT kv.pfadd('th:c', VARIADIC array_agg('e' || i)) FROM generate_series(8001, 20000) i").unwrap();
    yes("SELECT abs(kv.pfcount('th:b') - 12000) <= 390");
    yes("SELECT abs(kv.pfcount('th:b', 'th:c') - 20000) <= 650");
    yes("SELECT abs(kv.pfcount('th:b', 'th:c', 'th:missing') - 20000) <= 650");
    Spi::run("SELECT kv.pfmerge('th:u', 'th:b', 'th:c')").unwrap();
    yes("SELECT kv.pfcount('th:u') = kv.pfcount('th:b', 'th:c')");
    // pfmerge includes the destination's own registers.
    Spi::run("SELECT kv.pfmerge('th:a', 'th:b')").unwrap();
    yes("SELECT kv.pfcount('th:a') = kv.pfcount('th:a', 'th:b')");

    raises("kv.pfadd('th:a', NULL)", "null_value_not_allowed");
    raises("kv.pfcount('th:a', NULL)", "null_value_not_allowed");
    Spi::run("SELECT kv.set('th:str', 'v')").unwrap();
    raises("kv.pfadd('th:str', 'x')", "wrong_object_type");
    raises("kv.pfcount('th:str')", "wrong_object_type");
    raises("kv.pfmerge('th:str', 'th:a')", "wrong_object_type");
    raises("kv.pfmerge('th:a', 'th:str')", "wrong_object_type");
    raises("kv.get('th:a')", "wrong_object_type");
    verify();

    // Every way a key goes away frees its block.
    let before = hll_used();
    Spi::run("SELECT kv.set('th:u', 'plain')").unwrap();
    assert_eq!(hll_used(), before - 1, "set over a HyperLogLog frees its block");
    yes("SELECT kv.expire('th:c', interval '1 millisecond')");
    Spi::run("SELECT pg_sleep(0.01)").unwrap();
    assert_eq!(one::<i64>("SELECT kv.pfcount('th:c')"), Some(0));
    yes("SELECT kv.pfadd('th:c', 'fresh')");
    assert_eq!(one::<i64>("SELECT kv.pfcount('th:c')"), Some(1), "an expired HyperLogLog starts empty");
    assert_eq!(hll_used(), before - 1);
    for k in ["th:a", "th:b", "th:c", "th:empty", "th:str", "th:u"] {
        yes(&format!("SELECT kv.del('{k}')"));
    }
    assert_eq!(hll_used(), base);
    verify();
}

#[pg_test]
fn hll_region_exhaustion_and_eviction() {
    let base = hll_used();
    let free = 8 - base;
    Spi::run(&format!("SELECT kv.pfadd('tf:' || i, 'x') FROM generate_series(1, {free}) i")).unwrap();
    assert_eq!(hll_used(), 8);
    raises("kv.pfadd('tf:new', 'x')", "program_limit_exceeded");
    raises("kv.pfmerge('tf:new2', 'tf:1')", "program_limit_exceeded");
    assert_eq!(one::<i64>("SELECT kv.ttl('tf:new')"), Some(-2), "nothing is created when the region is full");
    assert_eq!(one::<i64>("SELECT kv.ttl('tf:new2')"), Some(-2));
    // Existing structures keep working and nothing was evicted for room.
    yes("SELECT kv.pfadd('tf:1', 'y')");
    assert_eq!(one::<i64>("SELECT kv.pfcount('tf:1')"), Some(2));
    assert_eq!(one::<i64>(&format!("SELECT count(*) FROM generate_series(1, {free}) i WHERE kv.pfcount('tf:' || i) > 0")), Some(free));
    // An expired HyperLogLog's block is reused by the next one created in its key.
    yes("SELECT kv.expire('tf:1', interval '1 millisecond')");
    Spi::run("SELECT pg_sleep(0.01)").unwrap();
    yes("SELECT kv.pfadd('tf:1', 'z')");
    assert_eq!(hll_used(), 8);
    verify();
    Spi::run(&format!("SELECT kv.del('tf:' || i) FROM generate_series(1, {free}) i")).unwrap();
    assert_eq!(hll_used(), base);

    // Keyspace eviction (the ordinary LRU on a full shard) releases blocks.
    Spi::run(&format!("SELECT kv.pfadd('tg:' || i, 'x') FROM generate_series(1, {free}) i")).unwrap();
    Spi::run("SELECT kv.set('tg:k' || i, 'v') FROM generate_series(1, 4000) i").unwrap();
    let left = one::<i64>(&format!("SELECT count(*) FROM generate_series(1, {free}) i WHERE kv.pfcount('tg:' || i) > 0"))
        .unwrap_or(-1);
    assert_eq!(hll_used(), base + left);
    verify();
    Spi::run(&format!("SELECT kv.del('tg:' || i) FROM generate_series(1, {free}) i")).unwrap();
    Spi::run("SELECT kv.del('tg:k' || i) FROM generate_series(1, 4000) i").unwrap();
    assert_eq!(hll_used(), base);
}

fn bloom_used() -> i64 {
    one::<i64>("SELECT bloom_filters FROM kv.stats()").unwrap_or(-1)
}

#[pg_test]
fn bloom_basics_and_errors() {
    let base = bloom_used();
    // 4096-byte blocks here: 1 000 items at 1 % fit (1 199 bytes), 10 000 do not.
    Spi::run("SELECT kv.bf_reserve('tb:a', 0.01, 1000)").unwrap();
    raises("kv.bf_reserve('tb:a', 0.01, 10)", "duplicate_object");
    raises("kv.bf_reserve('tb:big', 0.01, 10000)", "program_limit_exceeded");
    raises("kv.bf_reserve('tb:bad', 0, 10)", "invalid_parameter_value");
    raises("kv.bf_reserve('tb:bad', 1, 10)", "invalid_parameter_value");
    raises("kv.bf_reserve('tb:bad', 0.01, 0)", "invalid_parameter_value");
    assert_eq!(one::<i64>("SELECT kv.ttl('tb:big')"), Some(-2));
    yes("SELECT kv.bf_add('tb:a', 'x')");
    no("SELECT kv.bf_add('tb:a', 'x')");
    yes("SELECT kv.bf_exists('tb:a', 'x')");
    no("SELECT kv.bf_exists('tb:missing', 'x')");
    yes("SELECT kv.bf_madd('tb:a', 'y', 'x', 'z') = ARRAY[true, false, true]");
    yes("SELECT kv.bf_mexists('tb:a', 'x', 'y', 'nope') = ARRAY[true, true, false]");
    yes("SELECT kv.bf_mexists('tb:missing', 'x', 'y') = ARRAY[false, false]");
    assert_eq!(one::<i64>("SELECT kv.bf_card('tb:a')"), Some(3));
    yes("SELECT capacity = 1000 AND items = 3 AND error_rate = 0.01 AND hashes = 7 AND size_bytes = 4096 \
         FROM kv.bf_info('tb:a')");
    assert_eq!(one::<i64>("SELECT count(*) FROM kv.bf_info('tb:missing')"), Some(0));
    raises("kv.bf_madd('tb:a', 'q', NULL)", "null_value_not_allowed");
    // Default filter on first add: 1 % error, as many items as a block holds.
    yes("SELECT kv.bf_add('tb:auto', 'x')");
    yes("SELECT capacity > 3000 AND error_rate = 0.01 FROM kv.bf_info('tb:auto')");
    Spi::run("SELECT kv.set('tb:str', 'v')").unwrap();
    raises("kv.bf_add('tb:str', 'x')", "wrong_object_type");
    raises("kv.bf_exists('tb:str', 'x')", "wrong_object_type");
    raises("kv.bf_reserve('tb:str', 0.01, 10)", "duplicate_object");
    raises("kv.pfcount('tb:a')", "wrong_object_type");
    raises("kv.get('tb:a')", "wrong_object_type");
    assert_eq!(bloom_used(), base + 2);
    verify();

    // At capacity: a new item is refused, known items still answer, nothing changes.
    Spi::run("SELECT kv.bf_reserve('tb:small', 0.01, 50)").unwrap();
    Spi::run("SELECT kv.bf_add('tb:small', 'i' || i) FROM generate_series(1, 200) i WHERE kv.bf_card('tb:small') < 50")
        .unwrap();
    assert_eq!(one::<i64>("SELECT kv.bf_card('tb:small')"), Some(50));
    let fresh = one::<String>(
        "SELECT 'n' || i FROM generate_series(1, 100000) i WHERE NOT kv.bf_exists('tb:small', 'n' || i) LIMIT 1",
    )
    .unwrap_or_default();
    raises(&format!("kv.bf_add('tb:small', '{fresh}')"), "program_limit_exceeded");
    no(&format!("SELECT kv.bf_exists('tb:small', '{fresh}')"));
    no("SELECT kv.bf_add('tb:small', 'i1')");
    // A madd that creates a filter and fails removes it again.
    assert_eq!(one::<i64>("SELECT kv.bf_card('tb:small')"), Some(50));
    verify();

    for k in ["tb:a", "tb:auto", "tb:str", "tb:small"] {
        yes(&format!("SELECT kv.del('{k}')"));
    }
    assert_eq!(bloom_used(), base);
    verify();
}

#[pg_test]
fn bloom_region_exhaustion_and_reclamation() {
    let base = bloom_used();
    let free = 4 - base;
    Spi::run(&format!("SELECT kv.bf_add('tc:' || i, 'x') FROM generate_series(1, {free}) i")).unwrap();
    raises("kv.bf_add('tc:new', 'x')", "program_limit_exceeded");
    raises("kv.bf_reserve('tc:new', 0.01, 10)", "program_limit_exceeded");
    assert_eq!(one::<i64>("SELECT kv.ttl('tc:new')"), Some(-2));
    assert_eq!(
        one::<i64>(&format!("SELECT count(*) FROM generate_series(1, {free}) i WHERE kv.bf_exists('tc:' || i, 'x')")),
        Some(free),
        "no live filter was evicted or overwritten"
    );
    // set over, expiry and del all return the block.
    Spi::run("SELECT kv.set('tc:1', 'plain')").unwrap();
    yes("SELECT kv.bf_add('tc:new', 'x')");
    yes("SELECT kv.expire('tc:new', interval '1 millisecond')");
    Spi::run("SELECT pg_sleep(0.01)").unwrap();
    no("SELECT kv.bf_exists('tc:new', 'x')");
    Spi::run("SELECT kv.bf_reserve('tc:new', 0.001, 100)").unwrap();
    yes("SELECT error_rate = 0.001 AND items = 0 FROM kv.bf_info('tc:new')");
    assert_eq!(bloom_used(), 4);
    verify();
    Spi::run(&format!("SELECT kv.del('tc:' || i) FROM generate_series(1, {free}) i")).unwrap();
    yes("SELECT kv.del('tc:new')");
    assert_eq!(bloom_used(), base);
}

fn cuckoo_used() -> i64 {
    one::<i64>("SELECT cuckoo_filters FROM kv.stats()").unwrap_or(-1)
}

#[pg_test]
fn cuckoo_basics_and_errors() {
    let base = cuckoo_used();
    // 4096-byte blocks here: 256 buckets of 4 slots, 972 items at most.
    Spi::run("SELECT kv.cf_reserve('tk:a', 500)").unwrap();
    raises("kv.cf_reserve('tk:a', 10)", "duplicate_object");
    raises("kv.cf_reserve('tk:big', 973)", "program_limit_exceeded");
    raises("kv.cf_reserve('tk:bad', 0)", "invalid_parameter_value");
    assert_eq!(one::<i64>("SELECT kv.ttl('tk:big')"), Some(-2));
    Spi::run("SELECT kv.cf_reserve('tk:max', 972)").unwrap();
    yes("SELECT kv.cf_add('tk:a', 'x')");
    yes("SELECT kv.cf_exists('tk:a', 'x')");
    no("SELECT kv.cf_exists('tk:missing', 'x')");
    no("SELECT kv.cf_addnx('tk:a', 'x')");
    yes("SELECT kv.cf_addnx('tk:a', 'y')");
    yes("SELECT kv.cf_add('tk:a', 'x')");
    assert_eq!(one::<i64>("SELECT kv.cf_count('tk:a', 'x')"), Some(2));
    assert_eq!(one::<i64>("SELECT kv.cf_count('tk:missing', 'x')"), Some(0));
    yes("SELECT capacity = 500 AND items = 3 AND deletes = 0 AND buckets = 256 AND bucket_size = 4 \
         AND fingerprint_bits = 16 AND size_bytes = 4096 FROM kv.cf_info('tk:a')");
    assert_eq!(one::<i64>("SELECT count(*) FROM kv.cf_info('tk:missing')"), Some(0));
    yes("SELECT kv.cf_del('tk:a', 'x')");
    yes("SELECT kv.cf_exists('tk:a', 'x')");
    yes("SELECT kv.cf_del('tk:a', 'x')");
    no("SELECT kv.cf_exists('tk:a', 'x')");
    no("SELECT kv.cf_del('tk:a', 'x')");
    no("SELECT kv.cf_del('tk:missing', 'x')");
    yes("SELECT items = 1 AND deletes = 2 FROM kv.cf_info('tk:a')");
    // Default filter on first add: as many items as a block holds.
    yes("SELECT kv.cf_add('tk:auto', 'x')");
    yes("SELECT capacity = 972 AND items = 1 FROM kv.cf_info('tk:auto')");
    Spi::run("SELECT kv.set('tk:str', 'v')").unwrap();
    raises("kv.cf_add('tk:str', 'x')", "wrong_object_type");
    raises("kv.cf_exists('tk:str', 'x')", "wrong_object_type");
    raises("kv.cf_del('tk:str', 'x')", "wrong_object_type");
    raises("kv.cf_reserve('tk:str', 10)", "duplicate_object");
    raises("kv.bf_exists('tk:a', 'x')", "wrong_object_type");
    raises("kv.get('tk:a')", "wrong_object_type");
    assert_eq!(cuckoo_used(), base + 3);
    verify();

    // At capacity: an add is refused and changes nothing.
    Spi::run("SELECT kv.cf_reserve('tk:small', 20)").unwrap();
    Spi::run("SELECT kv.cf_add('tk:small', 'i' || i) FROM generate_series(1, 20) i").unwrap();
    raises("kv.cf_add('tk:small', 'one-more')", "program_limit_exceeded");
    raises("kv.cf_add('tk:small', 'i1')", "program_limit_exceeded");
    no("SELECT kv.cf_addnx('tk:small', 'i1')");
    yes("SELECT items = 20 FROM kv.cf_info('tk:small')");
    yes("SELECT bool_and(kv.cf_exists('tk:small', 'i' || i)) FROM generate_series(1, 20) i");
    // A delete makes room again.
    yes("SELECT kv.cf_del('tk:small', 'i1')");
    yes("SELECT kv.cf_add('tk:small', 'one-more')");
    verify();

    for k in ["tk:a", "tk:max", "tk:auto", "tk:str", "tk:small"] {
        yes(&format!("SELECT kv.del('{k}')"));
    }
    assert_eq!(cuckoo_used(), base);
    verify();
}

#[pg_test]
fn cuckoo_fill_delete_and_region_exhaustion() {
    let base = cuckoo_used();
    // Fill a filter to its capacity (95 % load): no item is lost, then delete all.
    Spi::run("SELECT kv.cf_reserve('tl:f', 972)").unwrap();
    Spi::run("SELECT kv.cf_add('tl:f', 'e' || i) FROM generate_series(1, 972) i").unwrap();
    yes("SELECT bool_and(kv.cf_exists('tl:f', 'e' || i)) FROM generate_series(1, 972) i");
    yes("SELECT items = 972 FROM kv.cf_info('tl:f')");
    verify();
    yes("SELECT bool_and(kv.cf_del('tl:f', 'e' || i)) FROM generate_series(1, 972) i");
    yes("SELECT items = 0 FROM kv.cf_info('tl:f')");
    verify();

    let free = 4 - cuckoo_used();
    Spi::run(&format!("SELECT kv.cf_add('tl:' || i, 'x') FROM generate_series(1, {free}) i")).unwrap();
    raises("kv.cf_add('tl:new', 'x')", "program_limit_exceeded");
    raises("kv.cf_reserve('tl:new', 10)", "program_limit_exceeded");
    assert_eq!(one::<i64>("SELECT kv.ttl('tl:new')"), Some(-2));
    assert_eq!(
        one::<i64>(&format!("SELECT count(*) FROM generate_series(1, {free}) i WHERE kv.cf_exists('tl:' || i, 'x')")),
        Some(free),
        "no live filter was evicted or overwritten"
    );
    // set over, expiry and del all return the block.
    Spi::run("SELECT kv.set('tl:1', 'plain')").unwrap();
    yes("SELECT kv.cf_add('tl:new', 'x')");
    yes("SELECT kv.expire('tl:new', interval '1 millisecond')");
    Spi::run("SELECT pg_sleep(0.01)").unwrap();
    no("SELECT kv.cf_exists('tl:new', 'x')");
    Spi::run("SELECT kv.cf_reserve('tl:new', 100)").unwrap();
    yes("SELECT capacity = 100 AND items = 0 FROM kv.cf_info('tl:new')");
    assert_eq!(cuckoo_used(), 4);
    verify();
    Spi::run(&format!("SELECT kv.del('tl:' || i) FROM generate_series(1, {free}) i")).unwrap();
    yes("SELECT kv.del('tl:new')");
    yes("SELECT kv.del('tl:f')");
    assert_eq!(cuckoo_used(), base);
}

fn cms_used() -> i64 {
    one::<i64>("SELECT count_min_sketches FROM kv.stats()").unwrap_or(-1)
}

#[pg_test]
fn cms_basics_and_errors() {
    let base = cms_used();
    // 4096-byte blocks here: (4096 - 24) / 4 = 1018 counters.
    Spi::run("SELECT kv.cms_initbydim('tm:a', 200, 5)").unwrap();
    raises("kv.cms_initbydim('tm:a', 10, 2)", "duplicate_object");
    raises("kv.cms_initbydim('tm:big', 1019, 1)", "program_limit_exceeded");
    Spi::run("SELECT kv.cms_initbydim('tm:max', 1018, 1)").unwrap();
    raises("kv.cms_initbydim('tm:bad', 0, 5)", "invalid_parameter_value");
    raises("kv.cms_initbydim('tm:bad', 10, -1)", "invalid_parameter_value");
    raises("kv.cms_initbyprob('tm:bad', 0, 0.01)", "invalid_parameter_value");
    raises("kv.cms_initbyprob('tm:bad', 0.01, 1)", "invalid_parameter_value");
    raises("kv.cms_initbyprob('tm:bad', 'NaN', 0.01)", "invalid_parameter_value");
    // 0.001 needs width 2000: more than a 4096-byte block holds.
    raises("kv.cms_initbyprob('tm:big', 0.001, 0.01)", "program_limit_exceeded");
    assert_eq!(one::<i64>("SELECT kv.ttl('tm:big')"), Some(-2));
    assert_eq!(one::<i64>("SELECT kv.ttl('tm:bad')"), Some(-2));
    Spi::run("SELECT kv.cms_initbyprob('tm:p', 0.02, 0.01)").unwrap();
    yes("SELECT width = 100 AND depth = 7 AND count = 0 AND size_bytes = 4096 FROM kv.cms_info('tm:p')");

    assert_eq!(one::<i64>("SELECT kv.cms_incrby('tm:a', 'x', 3)"), Some(3));
    assert_eq!(one::<i64>("SELECT kv.cms_incrby('tm:a', 'x', 4)"), Some(7));
    assert_eq!(one::<i64>("SELECT kv.cms_incrby('tm:a', 'x', 0)"), Some(7));
    assert_eq!(one::<i64>("SELECT kv.cms_query('tm:a', 'x')"), Some(7));
    assert_eq!(one::<i64>("SELECT kv.cms_query('tm:a', 'never')"), Some(0));
    assert_eq!(one::<i64>("SELECT kv.cms_query('tm:missing', 'x')"), Some(0));
    assert_eq!(one::<i64>("SELECT count(*) FROM kv.cms_info('tm:missing')"), Some(0));
    raises("kv.cms_incrby('tm:missing', 'x', 1)", "undefined_object");
    assert_eq!(one::<i64>("SELECT kv.ttl('tm:missing')"), Some(-2));
    raises("kv.cms_incrby('tm:a', 'x', -1)", "invalid_parameter_value");
    yes("SELECT width = 200 AND depth = 5 AND count = 7 FROM kv.cms_info('tm:a')");

    // Counters do not wrap: 22003 and no change (on an empty sketch).
    assert_eq!(one::<i64>("SELECT kv.cms_incrby('tm:max', 'y', 4294967290)"), Some(4294967290));
    raises("kv.cms_incrby('tm:max', 'y', 6)", "numeric_value_out_of_range");
    raises("kv.cms_incrby('tm:max', 'z', 4294967296)", "numeric_value_out_of_range");
    assert_eq!(one::<i64>("SELECT kv.cms_query('tm:max', 'y')"), Some(4294967290));
    yes("SELECT count = 4294967290 FROM kv.cms_info('tm:max')");
    assert_eq!(one::<i64>("SELECT kv.cms_incrby('tm:max', 'y', 5)"), Some(4294967295));
    yes("SELECT count = 4294967295 FROM kv.cms_info('tm:max')");
    verify();

    Spi::run("SELECT kv.set('tm:str', 'v')").unwrap();
    raises("kv.cms_incrby('tm:str', 'x', 1)", "wrong_object_type");
    raises("kv.cms_query('tm:str', 'x')", "wrong_object_type");
    raises("kv.cms_initbydim('tm:str', 10, 2)", "duplicate_object");
    raises("kv.bf_exists('tm:a', 'x')", "wrong_object_type");
    raises("kv.get('tm:a')", "wrong_object_type");
    assert_eq!(cms_used(), base + 3);
    for k in ["tm:a", "tm:max", "tm:p", "tm:str"] {
        yes(&format!("SELECT kv.del('{k}')"));
    }
    assert_eq!(cms_used(), base);
    verify();
}

#[pg_test]
fn cms_region_exhaustion_and_reclamation() {
    let base = cms_used();
    let free = 4 - base;
    Spi::run(&format!("SELECT kv.cms_initbydim('tn:' || i, 10, 3) FROM generate_series(1, {free}) i")).unwrap();
    Spi::run(&format!("SELECT kv.cms_incrby('tn:' || i, 'x', i) FROM generate_series(1, {free}) i")).unwrap();
    raises("kv.cms_initbydim('tn:new', 10, 3)", "program_limit_exceeded");
    raises("kv.cms_initbyprob('tn:new', 0.1, 0.1)", "program_limit_exceeded");
    assert_eq!(one::<i64>("SELECT kv.ttl('tn:new')"), Some(-2));
    assert_eq!(
        one::<i64>(&format!("SELECT count(*) FROM generate_series(1, {free}) i WHERE kv.cms_query('tn:' || i, 'x') = i")),
        Some(free),
        "no live sketch was evicted or overwritten"
    );
    Spi::run("SELECT kv.set('tn:1', 'plain')").unwrap();
    Spi::run("SELECT kv.cms_initbydim('tn:new', 10, 3)").unwrap();
    yes("SELECT kv.expire('tn:new', interval '1 millisecond')");
    Spi::run("SELECT pg_sleep(0.01)").unwrap();
    raises("kv.cms_incrby('tn:new', 'x', 1)", "undefined_object");
    Spi::run("SELECT kv.cms_initbydim('tn:new', 20, 2)").unwrap();
    yes("SELECT width = 20 AND depth = 2 AND count = 0 FROM kv.cms_info('tn:new')");
    assert_eq!(cms_used(), 4);
    verify();
    Spi::run(&format!("SELECT kv.del('tn:' || i) FROM generate_series(1, {free}) i")).unwrap();
    yes("SELECT kv.del('tn:new')");
    assert_eq!(cms_used(), base);
}

fn topk_used() -> i64 {
    one::<i64>("SELECT topks FROM kv.stats()").unwrap_or(-1)
}

#[pg_test]
fn topk_basics_and_errors() {
    let base = topk_used();
    // 8192-byte blocks, 16-byte items here: 40 + 8 x width x depth + k x 32 bytes.
    Spi::run("SELECT kv.topk_reserve('tt:a', 3, 50, 4, 0.9)").unwrap();
    yes("SELECT k = 3 AND width = 50 AND depth = 4 AND decay = 0.9 AND items = 0 AND item_bytes = 16 \
         AND size_bytes = 8192 FROM kv.topk_info('tt:a')");
    Spi::run("SELECT kv.topk_reserve('tt:d', 5)").unwrap();
    yes("SELECT k = 5 AND width = 8 AND depth = 7 AND decay = 0.9 FROM kv.topk_info('tt:d')");
    raises("kv.topk_reserve('tt:a', 3)", "duplicate_object");
    raises("kv.topk_reserve('tt:big', 10, 1000, 2)", "program_limit_exceeded");
    raises("kv.topk_reserve('tt:big', 300, 8, 7)", "program_limit_exceeded");
    raises("kv.topk_reserve('tt:bad', 0)", "invalid_parameter_value");
    raises("kv.topk_reserve('tt:bad', 3, 0, 4)", "invalid_parameter_value");
    raises("kv.topk_reserve('tt:bad', 3, 8, -1)", "invalid_parameter_value");
    raises("kv.topk_reserve('tt:bad', 3, 8, 7, 0)", "invalid_parameter_value");
    raises("kv.topk_reserve('tt:bad', 3, 8, 7, 1.5)", "invalid_parameter_value");
    raises("kv.topk_reserve('tt:bad', 3, 8, 7, 'NaN')", "invalid_parameter_value");
    assert_eq!(one::<i64>("SELECT kv.ttl('tt:big')"), Some(-2));
    assert_eq!(one::<i64>("SELECT kv.ttl('tt:bad')"), Some(-2));

    yes("SELECT kv.topk_add('tt:a', 'x', 'y', 'x') = ARRAY[NULL, NULL, NULL]::text[]");
    yes("SELECT kv.topk_incrby('tt:a', 'z', 5) IS NULL");
    yes("SELECT kv.topk_query('tt:a', 'x') AND kv.topk_query('tt:a', 'z') AND NOT kv.topk_query('tt:a', 'nope')");
    yes("SELECT array_agg(item || '=' || count ORDER BY count DESC, item) = ARRAY['z=5', 'x=2', 'y=1'] \
         FROM kv.topk_list('tt:a')");
    // w (3) beats y (1), the minimum of a full heap: y is expelled.
    yes("SELECT kv.topk_incrby('tt:a', 'w', 3) = 'y'");
    no("SELECT kv.topk_query('tt:a', 'y')");
    yes("SELECT items = 3 FROM kv.topk_info('tt:a')");
    raises("kv.topk_add('tt:a', 'an-item-of-17-byt')", "program_limit_exceeded");
    raises("kv.topk_add('tt:a', 'ok', NULL)", "null_value_not_allowed");
    raises("kv.topk_incrby('tt:a', 'x', 0)", "invalid_parameter_value");
    raises("kv.topk_incrby('tt:a', 'x', 100001)", "invalid_parameter_value");
    raises("kv.topk_add('tt:missing', 'x')", "undefined_object");
    raises("kv.topk_incrby('tt:missing', 'x', 1)", "undefined_object");
    no("SELECT kv.topk_query('tt:missing', 'x')");
    assert_eq!(one::<i64>("SELECT count(*) FROM kv.topk_list('tt:missing')"), Some(0));
    assert_eq!(one::<i64>("SELECT count(*) FROM kv.topk_info('tt:missing')"), Some(0));
    assert_eq!(one::<i64>("SELECT kv.ttl('tt:missing')"), Some(-2));
    verify();

    Spi::run("SELECT kv.set('tt:str', 'v')").unwrap();
    raises("kv.topk_add('tt:str', 'x')", "wrong_object_type");
    raises("kv.topk_query('tt:str', 'x')", "wrong_object_type");
    raises("kv.topk_reserve('tt:str', 3)", "duplicate_object");
    raises("kv.cms_query('tt:a', 'x')", "wrong_object_type");
    raises("kv.get('tt:a')", "wrong_object_type");
    assert_eq!(topk_used(), base + 2);
    for k in ["tt:a", "tt:d", "tt:str"] {
        yes(&format!("SELECT kv.del('{k}')"));
    }
    assert_eq!(topk_used(), base);
    verify();
}

#[pg_test]
fn topk_heavy_hitters_and_region_exhaustion() {
    let base = topk_used();
    // h1..h4 with weights 400..100 among 2000 items seen once.
    Spi::run("SELECT kv.topk_reserve('tu:h', 4, 100, 5)").unwrap();
    Spi::run(
        "SELECT kv.topk_add('tu:h', VARIADIC ARRAY(SELECT 'h' || j FROM generate_series(1, 4) j WHERE r < 500 - 100 * j) \
                || ARRAY['l' || (2 * r), 'l' || (2 * r + 1)]) \
         FROM generate_series(0, 999) r",
    )
    .unwrap();
    yes("SELECT array_agg(item ORDER BY count DESC, item) = ARRAY['h1', 'h2', 'h3', 'h4'] FROM kv.topk_list('tu:h')");
    yes("SELECT bool_and(count <= 500 - 100 * substr(item, 2)::int AND count * 10 >= (500 - 100 * substr(item, 2)::int) * 9) \
         FROM kv.topk_list('tu:h')");
    verify();

    let free = 4 - topk_used();
    Spi::run(&format!("SELECT kv.topk_reserve('tu:' || i, 2) FROM generate_series(1, {free}) i")).unwrap();
    Spi::run(&format!("SELECT kv.topk_add('tu:' || i, 'x') FROM generate_series(1, {free}) i")).unwrap();
    raises("kv.topk_reserve('tu:new', 2)", "program_limit_exceeded");
    assert_eq!(one::<i64>("SELECT kv.ttl('tu:new')"), Some(-2));
    assert_eq!(
        one::<i64>(&format!("SELECT count(*) FROM generate_series(1, {free}) i WHERE kv.topk_query('tu:' || i, 'x')")),
        Some(free),
        "no live Top-K was evicted or overwritten"
    );
    Spi::run("SELECT kv.set('tu:1', 'plain')").unwrap();
    Spi::run("SELECT kv.topk_reserve('tu:new', 2)").unwrap();
    yes("SELECT kv.expire('tu:new', interval '1 millisecond')");
    Spi::run("SELECT pg_sleep(0.01)").unwrap();
    raises("kv.topk_add('tu:new', 'x')", "undefined_object");
    Spi::run("SELECT kv.topk_reserve('tu:new', 3, 10, 2)").unwrap();
    yes("SELECT k = 3 AND items = 0 FROM kv.topk_info('tu:new')");
    assert_eq!(topk_used(), 4);
    verify();
    Spi::run(&format!("SELECT kv.del('tu:' || i) FROM generate_series(1, {free}) i")).unwrap();
    yes("SELECT kv.del('tu:new')");
    yes("SELECT kv.del('tu:h')");
    assert_eq!(topk_used(), base);
}

fn bitmaps_used() -> i64 {
    one::<i64>("SELECT bitmaps FROM kv.stats()").unwrap_or(-1)
}

#[pg_test]
fn bitmap_basics_and_errors() {
    let base = bitmaps_used();
    // 100-byte bitmaps here: offsets 0..799.
    assert_eq!(one::<i32>("SELECT kv.setbit('tbm:a', 7, 1)"), Some(0));
    assert_eq!(one::<i32>("SELECT kv.setbit('tbm:a', 7, 1)"), Some(1));
    assert_eq!(one::<i32>("SELECT kv.getbit('tbm:a', 7)"), Some(1));
    assert_eq!(one::<i32>("SELECT kv.getbit('tbm:a', 6)"), Some(0));
    assert_eq!(one::<i32>("SELECT kv.setbit('tbm:a', 799, 1)"), Some(0));
    raises("kv.setbit('tbm:a', 800, 1)", "program_limit_exceeded");
    raises("kv.setbit('tbm:new', 800, 0)", "program_limit_exceeded");
    assert_eq!(one::<i64>("SELECT kv.ttl('tbm:new')"), Some(-2));
    assert_eq!(one::<i32>("SELECT kv.getbit('tbm:a', 800)"), Some(0));
    assert_eq!(one::<i32>("SELECT kv.getbit('tbm:a', 1000000000)"), Some(0));
    raises("kv.setbit('tbm:a', -1, 1)", "invalid_parameter_value");
    raises("kv.getbit('tbm:a', -1)", "invalid_parameter_value");
    raises("kv.setbit('tbm:a', 1, 2)", "invalid_parameter_value");
    assert_eq!(one::<i64>("SELECT kv.bitcount('tbm:a')"), Some(2));
    assert_eq!(one::<i64>("SELECT kv.bitcount('tbm:a', 0, 0)"), Some(1));
    assert_eq!(one::<i64>("SELECT kv.bitcount('tbm:a', -1)"), Some(1));
    assert_eq!(one::<i64>("SELECT kv.bitcount('tbm:a', 0, 6, 'bit')"), Some(0));
    assert_eq!(one::<i64>("SELECT kv.bitcount('tbm:a', 0, 7, 'BIT')"), Some(1));
    raises("kv.bitcount('tbm:a', 0, 7, 'word')", "invalid_parameter_value");
    assert_eq!(one::<i64>("SELECT kv.bitpos('tbm:a', 1)"), Some(7));
    assert_eq!(one::<i64>("SELECT kv.bitpos('tbm:a', 1, 1)"), Some(799));
    assert_eq!(one::<i64>("SELECT kv.bitpos('tbm:a', 0)"), Some(0));
    assert_eq!(one::<i64>("SELECT kv.bitpos('tbm:a', 1, 8, 798, 'bit')"), Some(-1));
    raises("kv.bitpos('tbm:a', 2)", "invalid_parameter_value");
    // Missing keys: 0 bits; BITPOS answers 0 for a 0 and -1 for a 1, as Redis does.
    assert_eq!(one::<i32>("SELECT kv.getbit('tbm:missing', 3)"), Some(0));
    assert_eq!(one::<i64>("SELECT kv.bitcount('tbm:missing')"), Some(0));
    assert_eq!(one::<i64>("SELECT kv.bitpos('tbm:missing', 0)"), Some(0));
    assert_eq!(one::<i64>("SELECT kv.bitpos('tbm:missing', 1)"), Some(-1));
    assert_eq!(one::<i64>("SELECT kv.ttl('tbm:missing')"), Some(-2));
    // All ones: a 0 is found just past the end, but not within an explicit end.
    Spi::run("SELECT kv.setbit('tbm:ones', i, 1) FROM generate_series(0, 15) i").unwrap();
    assert_eq!(one::<i64>("SELECT kv.bitpos('tbm:ones', 0)"), Some(16));
    assert_eq!(one::<i64>("SELECT kv.bitpos('tbm:ones', 0, 0, -1)"), Some(-1));
    verify();

    Spi::run("SELECT kv.set('tbm:str', 'v')").unwrap();
    raises("kv.setbit('tbm:str', 1, 1)", "wrong_object_type");
    raises("kv.getbit('tbm:str', 1)", "wrong_object_type");
    raises("kv.bitcount('tbm:str')", "wrong_object_type");
    raises("kv.get('tbm:a')", "wrong_object_type");
    raises("kv.topk_query('tbm:a', 'x')", "wrong_object_type");
    assert_eq!(bitmaps_used(), base + 2);
    for k in ["tbm:a", "tbm:ones", "tbm:str"] {
        yes(&format!("SELECT kv.del('{k}')"));
    }
    assert_eq!(bitmaps_used(), base);
    verify();
}

#[pg_test]
fn bitmap_region_exhaustion_and_reclamation() {
    let base = bitmaps_used();
    let free = 4 - base;
    Spi::run(&format!("SELECT kv.setbit('tbn:' || i, i, 1) FROM generate_series(1, {free}) i")).unwrap();
    raises("kv.setbit('tbn:new', 1, 1)", "program_limit_exceeded");
    assert_eq!(one::<i64>("SELECT kv.ttl('tbn:new')"), Some(-2));
    assert_eq!(
        one::<i64>(&format!("SELECT count(*) FROM generate_series(1, {free}) i WHERE kv.getbit('tbn:' || i, i) = 1")),
        Some(free),
        "no live bitmap was evicted or overwritten"
    );
    Spi::run("SELECT kv.set('tbn:1', 'plain')").unwrap();
    assert_eq!(one::<i32>("SELECT kv.setbit('tbn:new', 5, 1)"), Some(0));
    yes("SELECT kv.expire('tbn:new', interval '1 millisecond')");
    Spi::run("SELECT pg_sleep(0.01)").unwrap();
    assert_eq!(one::<i32>("SELECT kv.getbit('tbn:new', 5)"), Some(0));
    assert_eq!(one::<i32>("SELECT kv.setbit('tbn:new', 6, 1)"), Some(0));
    assert_eq!(one::<i64>("SELECT kv.bitcount('tbn:new')"), Some(1), "a reused block starts zeroed");
    assert_eq!(bitmaps_used(), 4);
    verify();
    Spi::run(&format!("SELECT kv.del('tbn:' || i) FROM generate_series(1, {free}) i")).unwrap();
    yes("SELECT kv.del('tbn:new')");
    assert_eq!(bitmaps_used(), base);
}
