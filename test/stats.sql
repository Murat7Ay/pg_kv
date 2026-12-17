-- Observability: kv.stats(), kv.stats_by_type(), kv.stats_reset().
-- Run after the functional tests, on the main test server.
\set ON_ERROR_STOP on
\pset footer off
DO $$
DECLARE st record; runs bigint; reset_at timestamptz;
BEGIN
  PERFORM kv.flush();
  PERFORM kv.set('st:s' || i, 'v') FROM generate_series(1, 10) i;
  PERFORM kv.set_bytea('st:b', '\x00'::bytea);
  PERFORM kv.set_jsonb('st:j', '{}');
  PERFORM kv.zadd('st:z', 'm' || i, i) FROM generate_series(1, 7) i;
  PERFORM kv.hset('st:h', 'f' || i, 'v') FROM generate_series(1, 5) i;
  PERFORM kv.sadd('st:t', 'm' || i) FROM generate_series(1, 3) i;
  PERFORM kv.lock('st:l', 'tok', interval '1 minute');
  PERFORM kv.rate_limit('st:r', 10, interval '1 minute');
  SELECT * INTO st FROM kv.stats();
  ASSERT st.entries = 17, format('entries %s', st.entries);
  ASSERT (SELECT sum(keys) FROM kv.stats_by_type()) = st.entries, 'keys by type add up to entries';
  ASSERT (SELECT keys || '/' || elements FROM kv.stats_by_type() WHERE kind = 'string') = '10/0';
  ASSERT (SELECT keys || '/' || elements FROM kv.stats_by_type() WHERE kind = 'sorted_set') = '1/7';
  ASSERT (SELECT keys || '/' || elements FROM kv.stats_by_type() WHERE kind = 'hash') = '1/5';
  ASSERT (SELECT keys || '/' || elements FROM kv.stats_by_type() WHERE kind = 'set') = '1/3';
  ASSERT (SELECT string_agg(kind || '=' || keys, ',' ORDER BY kind) FROM kv.stats_by_type()
          WHERE kind IN ('bytea', 'jsonb', 'lock', 'rate_limit')) = 'bytea=1,jsonb=1,lock=1,rate_limit=1';
  ASSERT (SELECT count(*) FROM kv.stats_by_type()) = 14, 'every kind is listed';
  ASSERT (SELECT sum(elements) FROM kv.stats_by_type()) = st.zset_members + st.hash_fields + st.set_members,
         'elements by type add up to pool usage';
  ASSERT (SELECT sum(memory_bytes) FROM kv.stats_by_type()) = st.memory_used, 'memory by type adds up to memory_used';
  ASSERT st.memory_total = st.shmem_bytes AND st.memory_used < st.memory_total;
  ASSERT st.expired_reclaimed = st.expired;
  ASSERT st.stats_reset IS NOT NULL AND st.stats_reset <= now();
  -- the queries in docs/monitoring/postgres_exporter-queries.yaml run as written
  PERFORM entries, capacity, hits, misses, sets, evictions, expired_reclaimed,
          sweeper_runs, lock_rejections, locks, locks_fullest_shard,
          lock_capacity_per_shard, zset_members, zset_capacity, hash_fields,
          hash_capacity, set_members, set_capacity, memory_used, memory_total,
          hyperloglogs, hyperloglog_capacity, bloom_filters, bloom_filter_capacity,
          cuckoo_filters, cuckoo_filter_capacity, count_min_sketches, count_min_sketch_capacity,
          topks, topk_capacity, bitmaps, bitmap_capacity
  FROM kv.stats();
  PERFORM kind, keys, elements, memory_bytes FROM kv.stats_by_type();
  -- counters move
  PERFORM kv.get('st:s1'); PERFORM kv.get('st:nope');
  ASSERT (SELECT hits >= 1 AND misses >= 1 FROM kv.stats());
  -- the sweeper counts its passes (pg_kv.sweep_interval_ms = 1000 here)
  runs := (SELECT sweeper_runs FROM kv.stats());
  PERFORM pg_sleep(current_setting('pg_kv.sweep_interval_ms')::int / 1000.0 * 2.5);
  ASSERT (SELECT sweeper_runs FROM kv.stats()) > runs, 'sweeper_runs increases';
  -- reset zeroes counters, not gauges
  reset_at := clock_timestamp();
  PERFORM kv.stats_reset();
  SELECT * INTO st FROM kv.stats();
  ASSERT st.hits = 0 AND st.misses = 0 AND st.sets = 0 AND st.evictions = 0 AND st.expired = 0
     AND st.lock_rejections = 0 AND st.sweeper_runs = 0, 'counters reset';
  ASSERT st.entries = 17 AND st.hash_fields = 5, 'gauges untouched';
  ASSERT st.stats_reset >= reset_at, 'stats_reset moved';
  PERFORM kv.flush();
END $$;

-- stats_reset is owner-only; stats and stats_by_type are public
DO $$
BEGIN
  DROP ROLE IF EXISTS kv_stats_reader;
  CREATE ROLE kv_stats_reader;
  GRANT USAGE ON SCHEMA kv TO kv_stats_reader;
  SET ROLE kv_stats_reader;
  PERFORM * FROM kv.stats();
  PERFORM * FROM kv.stats_by_type();
  BEGIN PERFORM kv.stats_reset(); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN insufficient_privilege THEN NULL; END;
  RESET ROLE;
  REVOKE USAGE ON SCHEMA kv FROM kv_stats_reader;
  DROP ROLE kv_stats_reader;
END $$;
SELECT 'stats OK' AS result;
