-- Edge cases that need tiny limits. Run against a server started with
--   pg_kv.max_entries=1024 pg_kv.shards=4 pg_kv.max_zset_members=200 pg_kv.max_member_bytes=16
--   pg_kv.max_hash_fields=100 pg_kv.max_set_members=100
\set ON_ERROR_STOP on
\pset footer off
CREATE EXTENSION IF NOT EXISTS pg_kv;

-- node pool exhaustion
DO $$
BEGIN
  PERFORM kv.flush();
  FOR i IN 1..200 LOOP PERFORM kv.zadd('full', 'm' || i, i); END LOOP;
  BEGIN
    PERFORM kv.zadd('full', 'one-more', 1);
    RAISE EXCEPTION 'pool overflow accepted';
  EXCEPTION WHEN program_limit_exceeded THEN
    IF SQLERRM NOT LIKE '%member pool is full%' THEN RAISE; END IF;
  END;
  ASSERT kv.zcard('full') = 200, 'a failed zadd leaves the set intact';
  BEGIN
    PERFORM kv.zadd('other', 'x', 1);
    RAISE EXCEPTION 'pool overflow accepted for a new set';
  EXCEPTION WHEN program_limit_exceeded THEN
    IF SQLERRM NOT LIKE '%member pool is full%' THEN RAISE; END IF;
  END;
  ASSERT kv.ttl('other') = -2, 'a failed zadd does not leave an empty set behind';
  ASSERT kv.zrem('full', 'm1');
  ASSERT kv.zadd('other', 'x', 1), 'a freed node is reused';
  ASSERT kv.verify() = 2, 'invariants after pool exhaustion';
END $$;

-- hash field pool exhaustion: a clear error, nothing evicted, nothing left behind
DO $$
BEGIN
  PERFORM kv.flush();
  FOR i IN 1..100 LOOP PERFORM kv.hset('hfull:' || (i % 3), 'f' || i, 'v'); END LOOP;
  ASSERT (SELECT hash_fields = hash_capacity FROM kv.stats()), 'the pool is full';
  BEGIN
    PERFORM kv.hset('hfull:0', 'one-more', 'v');
    RAISE EXCEPTION 'hash pool overflow accepted';
  EXCEPTION WHEN program_limit_exceeded THEN
    IF SQLERRM NOT LIKE '%hash field pool is full%' THEN RAISE; END IF;
  END;
  BEGIN
    PERFORM kv.hincrby('hnew', 'f');
    RAISE EXCEPTION 'hash pool overflow accepted for a new hash';
  EXCEPTION WHEN program_limit_exceeded THEN NULL;
  END;
  ASSERT kv.ttl('hnew') = -2, 'a failed hset does not leave an empty hash behind';
  ASSERT kv.hlen('hfull:0') + kv.hlen('hfull:1') + kv.hlen('hfull:2') = 100, 'no field was lost or evicted';
  ASSERT NOT kv.hset('hfull:1', 'f1', 'updated'), 'updating a field needs no node';
  ASSERT kv.hget('hfull:1', 'f1') = 'updated';
  ASSERT kv.hdel('hfull:1', 'f1');
  ASSERT kv.hset('hnew', 'f', 'v'), 'a freed node is reused';
  ASSERT kv.verify() = 4, 'invariants after hash pool exhaustion';
  PERFORM kv.flush();
  ASSERT (SELECT hash_fields FROM kv.stats()) = 0, 'flush frees every field';
END $$;

-- set member pool exhaustion: a clear error, nothing evicted, nothing left behind
DO $$
BEGIN
  PERFORM kv.flush();
  FOR i IN 1..100 LOOP PERFORM kv.sadd('sfull:' || (i % 3), 'm' || i); END LOOP;
  ASSERT (SELECT set_members = set_capacity FROM kv.stats()), 'the pool is full';
  BEGIN
    PERFORM kv.sadd('sfull:0', 'one-more');
    RAISE EXCEPTION 'set pool overflow accepted';
  EXCEPTION WHEN program_limit_exceeded THEN
    IF SQLERRM NOT LIKE '%set member pool is full%' THEN RAISE; END IF;
  END;
  BEGIN
    PERFORM kv.sadd('snew', 'm');
    RAISE EXCEPTION 'set pool overflow accepted for a new set';
  EXCEPTION WHEN program_limit_exceeded THEN NULL;
  END;
  ASSERT kv.ttl('snew') = -2, 'a failed sadd does not leave an empty set behind';
  ASSERT kv.scard('sfull:0') + kv.scard('sfull:1') + kv.scard('sfull:2') = 100, 'no member was lost or evicted';
  ASSERT NOT kv.sadd('sfull:1', 'm1'), 'an existing member needs no node';
  ASSERT kv.srem('sfull:1', 'm1');
  ASSERT kv.sadd('snew', 'm'), 'a freed node is reused';
  ASSERT kv.verify() = 4, 'invariants after set pool exhaustion';
  PERFORM kv.flush();
  ASSERT (SELECT set_members FROM kv.stats()) = 0, 'flush frees every member';
END $$;

-- flush and eviction free sorted-set members
DO $$
DECLARE
  live_sets int;
BEGIN
  PERFORM kv.flush();
  ASSERT (SELECT zset_members FROM kv.stats()) = 0, 'flush frees all members';
  FOR i IN 1..50 LOOP
    PERFORM kv.zadd('ev' || i, 'a', 1);
    PERFORM kv.zadd('ev' || i, 'b', 2);
  END LOOP;
  -- capacity is 1024 keys, so these evict (least recently used first)
  FOR i IN 1..5000 LOOP PERFORM kv.set('filler:' || i, 'v'); END LOOP;
  SELECT count(*) INTO live_sets FROM generate_series(1, 50) i WHERE kv.zcard('ev' || i) > 0;
  ASSERT (SELECT zset_members FROM kv.stats()) = 2 * live_sets,
         format('evicted sets must free their members (%s live sets, %s members)',
                live_sets, (SELECT zset_members FROM kv.stats()));
  ASSERT live_sets < 50, 'some sorted sets were evicted';
  PERFORM kv.verify();
END $$;

-- locks are never evicted, and each shard holds at most
-- pg_kv.lock_shard_percent (default 50 %) of its capacity in locks: kv.lock then
-- fails with 54000, while ordinary keys still fit (by evicting non-locks)
DO $$
DECLARE
  acquired int := 0;
  refused boolean := false;
  ev0 bigint;
  rej0 bigint;
  quota bigint;
BEGIN
  PERFORM kv.flush();
  SELECT evictions, lock_rejections, lock_capacity_per_shard INTO ev0, rej0, quota FROM kv.stats();
  ASSERT quota = 128, format('lock quota per shard %s, expected 50%% of 256', quota);
  FOR i IN 1..2000 LOOP
    BEGIN
      ASSERT kv.lock('L' || i, 'tok' || i, interval '1 hour'), 'fresh lock not acquired';
      acquired := i;
    EXCEPTION WHEN program_limit_exceeded THEN
      IF SQLERRM NOT LIKE '%too many live locks%' THEN RAISE; END IF;
      refused := true;
      EXIT;
    END;
  END LOOP;
  ASSERT refused, 'the lock quota must be enforced';
  ASSERT acquired BETWEEN 128 AND 512, format('%s locks before the first full quota', acquired);
  ASSERT (SELECT locks_fullest_shard FROM kv.stats()) = quota, 'one shard is at its quota';
  ASSERT (SELECT lock_rejections FROM kv.stats()) = rej0 + 1, 'the refusal is counted';
  -- ordinary keys still fit everywhere, evicting only non-locks
  FOR i IN 1..5000 LOOP PERFORM kv.set('F' || i, 'v'); END LOOP;
  PERFORM kv.set('L' || acquired + 1, 'v');
  ASSERT kv.get('L' || acquired + 1) = 'v', 'kv.set in a shard at its lock quota';
  ASSERT (SELECT evictions FROM kv.stats()) > ev0, 'non-locks were evicted';
  FOR i IN 1..acquired LOOP
    ASSERT kv.get('L' || i) = 'tok' || i, 'lock L' || i || ' was lost';
  END LOOP;
  ASSERT (SELECT locks FROM kv.stats()) = acquired, 'lock count';
  PERFORM kv.verify();
  FOR i IN 1..acquired LOOP
    ASSERT kv.unlock('L' || i, 'tok' || i), 'unlock L' || i;
  END LOOP;
  ASSERT (SELECT locks FROM kv.stats()) = 0, 'no locks left';
  PERFORM kv.del('L' || acquired + 1);
  ASSERT kv.lock('L' || acquired + 1, 'tok', interval '1 hour'), 'room again after unlocking';
  ASSERT kv.unlock('L' || acquired + 1, 'tok');
  PERFORM kv.verify();
END $$;

-- expired locks never keep holding the quota: the sweeper or, failing that,
-- kv.lock itself reclaims them
DO $$
DECLARE
  n int := 0;
BEGIN
  PERFORM kv.flush();
  FOR i IN 1..2000 LOOP
    BEGIN
      PERFORM kv.lock('E' || i, 't', interval '1 hour');
      n := i;
    EXCEPTION WHEN program_limit_exceeded THEN EXIT;
    END;
  END LOOP;
  -- shorten every lock through its owner, then wait for them to expire
  FOR i IN 1..n LOOP ASSERT kv.extend('E' || i, 't', interval '1 millisecond'); END LOOP;
  PERFORM kv.set('test:E-count', n::text);
END $$;
SELECT pg_sleep(0.05);
DO $$
DECLARE
  n int := kv.get('test:E-count')::int;
BEGIN
  -- the same keys again, so the full shards are full again
  FOR i IN 1..n LOOP
    ASSERT kv.lock('E' || i, 'u', interval '1 hour'), 'expired locks must make room for E' || i;
  END LOOP;
  ASSERT (SELECT locks_fullest_shard FROM kv.stats()) = 128, 'a shard is back at its quota';
  FOR i IN 1..n LOOP ASSERT kv.unlock('E' || i, 'u'); END LOOP;
  PERFORM kv.del('test:E-count');
  ASSERT (SELECT locks FROM kv.stats()) = 0, 'every expired lock was reclaimed';
  PERFORM kv.verify();
END $$;

-- HyperLogLog region (pg_kv.max_hyperloglogs = 4): a full region refuses new
-- structures with 54000, creates nothing, and never evicts a live one.
DO $$
BEGIN
  PERFORM kv.flush();
  FOR i IN 1..4 LOOP ASSERT kv.pfadd('F' || i, 'x'); END LOOP;
  ASSERT (SELECT hyperloglogs = 4 AND hyperloglog_capacity = 4 FROM kv.stats());
  BEGIN PERFORM kv.pfadd('F5', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  BEGIN PERFORM kv.pfmerge('F6', 'F1'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  ASSERT kv.ttl('F5') = -2 AND kv.ttl('F6') = -2, 'nothing was created';
  FOR i IN 1..4 LOOP ASSERT kv.pfcount('F' || i) = 1, 'no live HyperLogLog was evicted'; END LOOP;
  ASSERT kv.pfadd('F1', 'y') AND kv.pfcount('F1') = 2, 'existing ones still work';
  PERFORM kv.del('F4');
  ASSERT kv.pfadd('F5', 'x'), 'a freed block is reused';
  PERFORM kv.verify();
  PERFORM kv.flush();
  ASSERT (SELECT hyperloglogs FROM kv.stats()) = 0, 'flush frees every block';
END $$;

-- Bloom region (pg_kv.max_bloom_filters = 3, 1024-byte blocks): a full region
-- refuses new filters, an oversized reservation is refused, nothing is evicted.
DO $$
BEGIN
  PERFORM kv.flush();
  BEGIN PERFORM kv.bf_reserve('G0', 0.01, 1000); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  FOR i IN 1..3 LOOP PERFORM kv.bf_reserve('G' || i, 0.01, 100); PERFORM kv.bf_add('G' || i, 'x'); END LOOP;
  ASSERT (SELECT bloom_filters = 3 AND bloom_filter_capacity = 3 FROM kv.stats());
  BEGIN PERFORM kv.bf_add('G4', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  BEGIN PERFORM kv.bf_reserve('G4', 0.01, 10); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  ASSERT kv.ttl('G4') = -2 AND kv.ttl('G0') = -2, 'nothing was created';
  FOR i IN 1..3 LOOP ASSERT kv.bf_exists('G' || i, 'x'), 'no live filter was evicted'; END LOOP;
  PERFORM kv.del('G3');
  ASSERT kv.bf_add('G4', 'x'), 'a freed block is reused';
  PERFORM kv.verify();
  PERFORM kv.flush();
  ASSERT (SELECT bloom_filters FROM kv.stats()) = 0, 'flush frees every block';
END $$;

-- Cuckoo region (pg_kv.max_cuckoo_filters = 3, 2048-byte blocks: 128 buckets,
-- 486 items at most): a full region refuses new filters, an oversized
-- reservation is refused, a full filter refuses adds, nothing is evicted.
DO $$
BEGIN
  PERFORM kv.flush();
  BEGIN PERFORM kv.cf_reserve('K0', 487); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  PERFORM kv.cf_reserve('K1', 486);
  PERFORM kv.cf_add('K1', 'i' || i) FROM generate_series(1, 486) i;
  BEGIN PERFORM kv.cf_add('K1', 'one-more'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  ASSERT (SELECT items FROM kv.cf_info('K1')) = 486;
  FOR i IN 2..3 LOOP PERFORM kv.cf_reserve('K' || i, 100); PERFORM kv.cf_add('K' || i, 'x'); END LOOP;
  ASSERT (SELECT cuckoo_filters = 3 AND cuckoo_filter_capacity = 3 FROM kv.stats());
  BEGIN PERFORM kv.cf_add('K4', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  BEGIN PERFORM kv.cf_reserve('K4', 10); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  ASSERT kv.ttl('K4') = -2 AND kv.ttl('K0') = -2, 'nothing was created';
  ASSERT (SELECT bool_and(kv.cf_exists('K1', 'i' || i)) FROM generate_series(1, 486) i);
  FOR i IN 2..3 LOOP ASSERT kv.cf_exists('K' || i, 'x'), 'no live filter was evicted'; END LOOP;
  PERFORM kv.del('K3');
  ASSERT kv.cf_add('K4', 'x'), 'a freed block is reused';
  PERFORM kv.verify();
  PERFORM kv.flush();
  ASSERT (SELECT cuckoo_filters FROM kv.stats()) = 0, 'flush frees every block';
END $$;

-- Count-Min region (pg_kv.max_count_min_sketches = 3, 1024-byte blocks: 250
-- counters): a full region refuses new sketches, an oversized one is refused,
-- nothing is evicted.
DO $$
BEGIN
  PERFORM kv.flush();
  BEGIN PERFORM kv.cms_initbydim('M0', 251, 1); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  BEGIN PERFORM kv.cms_initbyprob('M0', 0.001, 0.5); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  PERFORM kv.cms_initbydim('M1', 250, 1);
  FOR i IN 2..3 LOOP PERFORM kv.cms_initbydim('M' || i, 50, 5); END LOOP;
  FOR i IN 1..3 LOOP PERFORM kv.cms_incrby('M' || i, 'x', i); END LOOP;
  ASSERT (SELECT count_min_sketches = 3 AND count_min_sketch_capacity = 3 FROM kv.stats());
  BEGIN PERFORM kv.cms_initbydim('M4', 10, 2); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  BEGIN PERFORM kv.cms_initbyprob('M4', 0.5, 0.5); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  ASSERT kv.ttl('M4') = -2 AND kv.ttl('M0') = -2, 'nothing was created';
  FOR i IN 1..3 LOOP ASSERT kv.cms_query('M' || i, 'x') = i, 'no live sketch was evicted'; END LOOP;
  PERFORM kv.del('M3');
  PERFORM kv.cms_initbydim('M4', 10, 2);
  ASSERT kv.cms_incrby('M4', 'x', 1) = 1, 'a freed block is reused';
  PERFORM kv.verify();
  PERFORM kv.flush();
  ASSERT (SELECT count_min_sketches FROM kv.stats()) = 0, 'flush frees every block';
END $$;

-- Top-K region (pg_kv.max_topk = 3, 2048-byte blocks): a full region refuses
-- new structures, an oversized one is refused, nothing is evicted.
DO $$
BEGIN
  PERFORM kv.flush();
  BEGIN PERFORM kv.topk_reserve('T0', 10, 200, 1); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  FOR i IN 1..3 LOOP PERFORM kv.topk_reserve('T' || i, 3, 20, 3); PERFORM kv.topk_incrby('T' || i, 'x', i); END LOOP;
  ASSERT (SELECT topks = 3 AND topk_capacity = 3 FROM kv.stats());
  BEGIN PERFORM kv.topk_reserve('T4', 2); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  ASSERT kv.ttl('T4') = -2 AND kv.ttl('T0') = -2, 'nothing was created';
  FOR i IN 1..3 LOOP
    ASSERT (SELECT count = i FROM kv.topk_list('T' || i) WHERE item = 'x'), 'no live Top-K was evicted';
  END LOOP;
  PERFORM kv.del('T3');
  PERFORM kv.topk_reserve('T4', 2);
  ASSERT kv.topk_add('T4', 'x') = ARRAY[NULL]::text[] AND kv.topk_query('T4', 'x'), 'a freed block is reused';
  PERFORM kv.verify();
  PERFORM kv.flush();
  ASSERT (SELECT topks FROM kv.stats()) = 0, 'flush frees every block';
END $$;

-- Bitmap region (pg_kv.max_bitmaps = 3, 1000-byte bitmaps: offsets 0..7999):
-- a full region refuses new bitmaps, nothing is evicted, an offset past the
-- end is 54000 on set and 0 on get.
DO $$
BEGIN
  PERFORM kv.flush();
  BEGIN PERFORM kv.setbit('B0', 8000, 1); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  FOR i IN 1..3 LOOP PERFORM kv.setbit('B' || i, 7999 - i, 1); END LOOP;
  ASSERT (SELECT bitmaps = 3 AND bitmap_capacity = 3 FROM kv.stats());
  BEGIN PERFORM kv.setbit('B4', 0, 1); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  ASSERT kv.ttl('B4') = -2 AND kv.ttl('B0') = -2, 'nothing was created';
  FOR i IN 1..3 LOOP ASSERT kv.getbit('B' || i, 7999 - i) = 1, 'no live bitmap was evicted'; END LOOP;
  ASSERT kv.getbit('B1', 8000) = 0;
  PERFORM kv.del('B3');
  ASSERT kv.setbit('B4', 0, 1) = 0 AND kv.bitcount('B4') = 1, 'a freed block is reused, zeroed';
  PERFORM kv.verify();
  PERFORM kv.flush();
  ASSERT (SELECT bitmaps FROM kv.stats()) = 0, 'flush frees every block';
END $$;

SELECT 'limits OK' AS result;
