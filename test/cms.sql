-- Count-Min sketches: kv.cms_* (needs pg_kv.max_count_min_sketches > 0).
\set ON_ERROR_STOP 1
DO $$
DECLARE
  base bigint;
  block int := current_setting('pg_kv.count_min_sketch_bytes')::int;
  counters int := (block - 24) / 4;
  total bigint;
  bound bigint;
  under int;
  over int;
  inc int;
  it text;
  r record;
BEGIN
  PERFORM kv.del(k) FROM unnest(ARRAY['m:a','m:p','m:max','m:big','m:str','m:ttl','m:o']) k;
  base := (SELECT count_min_sketches FROM kv.stats());
  ASSERT (SELECT count_min_sketch_capacity FROM kv.stats()) = current_setting('pg_kv.max_count_min_sketches')::bigint;

  -- creation: dimensions, sizing and refusals
  PERFORM kv.cms_initbydim('m:a', 1000, 5);
  SELECT * INTO r FROM kv.cms_info('m:a');
  ASSERT r.width = 1000 AND r.depth = 5 AND r.count = 0 AND r.size_bytes = block, format('cms_info %s', r);
  PERFORM kv.cms_initbyprob('m:p', 0.001, 0.01);
  ASSERT (SELECT width = 2000 AND depth = 7 FROM kv.cms_info('m:p')), 'Redis sizing: ceil(2/e) x ceil(log2(1/p))';
  PERFORM kv.cms_initbydim('m:max', counters, 1);
  BEGIN PERFORM kv.cms_initbydim('m:big', counters + 1, 1); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  BEGIN PERFORM kv.cms_initbyprob('m:big', 0.00001, 0.01); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  ASSERT kv.ttl('m:big') = -2;
  BEGIN PERFORM kv.cms_initbydim('m:a', 10, 2); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN duplicate_object THEN NULL; END;
  PERFORM kv.set('m:str', 'v');
  BEGIN PERFORM kv.cms_initbyprob('m:str', 0.01, 0.01); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN duplicate_object THEN NULL; END;
  ASSERT kv.get('m:str') = 'v', 'a refused create leaves the key alone';
  BEGIN PERFORM kv.cms_initbydim('m:x', 0, 5); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;
  BEGIN PERFORM kv.cms_initbydim('m:x', 5, 0); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;
  BEGIN PERFORM kv.cms_initbyprob('m:x', 1, 0.5); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;
  BEGIN PERFORM kv.cms_initbyprob('m:x', 0.1, 0); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;
  BEGIN PERFORM kv.cms_initbyprob('m:x', 'NaN', 0.5); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;
  ASSERT kv.ttl('m:x') = -2;

  -- a skewed stream against SQL ground truth: never below the true count,
  -- and at most 1 % of the items past the e x total bound (for p = 0.01)
  PERFORM setseed(0.42);
  CREATE TEMP TABLE cms_truth (item text PRIMARY KEY, n bigint NOT NULL) ON COMMIT DROP;
  FOR i IN 1..20000 LOOP
    inc := 1 + floor(random() * 3)::int;
    INSERT INTO cms_truth VALUES ('k' || floor(1000 * random() ^ 3)::int, inc)
      ON CONFLICT (item) DO UPDATE SET n = cms_truth.n + excluded.n RETURNING item INTO it;
    PERFORM kv.cms_incrby('m:p', it, inc);
  END LOOP;
  total := (SELECT sum(n) FROM cms_truth);
  ASSERT (SELECT count FROM kv.cms_info('m:p')) = total, 'count is the sum of the increments';
  bound := ceil(0.001 * total);
  SELECT count(*) FILTER (WHERE kv.cms_query('m:p', item) < n),
         count(*) FILTER (WHERE kv.cms_query('m:p', item) - n > bound)
    INTO under, over FROM cms_truth;
  ASSERT under = 0, format('%s items underestimated', under);
  ASSERT over * 100 <= (SELECT count(*) FROM cms_truth), format('%s items past the bound %s', over, bound);
  RAISE NOTICE 'estimates of % items match the SQL ground truth within % (% past it)',
    (SELECT count(*) FROM cms_truth), bound, over;
  ASSERT kv.cms_query('m:p', 'never-added') <= bound;

  -- incrby returns the new estimate; zero is a no-op; a missing key is 42704
  ASSERT kv.cms_incrby('m:a', 'x', 3) = 3 AND kv.cms_incrby('m:a', 'x', 4) = 7 AND kv.cms_incrby('m:a', 'x', 0) = 7;
  ASSERT kv.cms_query('m:a', 'x') = 7 AND kv.cms_query('m:a', 'nope') = 0;
  BEGIN PERFORM kv.cms_incrby('m:a', 'x', -1); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;
  BEGIN PERFORM kv.cms_incrby('m:missing', 'x', 1); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN undefined_object THEN NULL; END;
  ASSERT kv.ttl('m:missing') = -2 AND kv.cms_query('m:missing', 'x') = 0;
  ASSERT (SELECT count(*) FROM kv.cms_info('m:missing')) = 0;

  -- u32 counters: an increment past 4 294 967 295 is 22003 and changes nothing
  PERFORM kv.cms_initbydim('m:o', 10, 3);
  ASSERT kv.cms_incrby('m:o', 'y', 4294967290) = 4294967290;
  BEGIN PERFORM kv.cms_incrby('m:o', 'y', 6); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN numeric_value_out_of_range THEN NULL; END;
  BEGIN PERFORM kv.cms_incrby('m:o', 'z', 4294967296); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN numeric_value_out_of_range THEN NULL; END;
  ASSERT kv.cms_query('m:o', 'y') = 4294967290 AND (SELECT count FROM kv.cms_info('m:o')) = 4294967290;
  ASSERT kv.cms_incrby('m:o', 'y', 5) = 4294967295;
  PERFORM kv.verify();

  -- TTL: kept by increments; an expired sketch is gone and its key free again
  PERFORM kv.cms_initbydim('m:ttl', 10, 2);
  ASSERT kv.expire('m:ttl', interval '1 hour');
  PERFORM kv.cms_incrby('m:ttl', 'x', 1);
  ASSERT kv.ttl('m:ttl') > 3500;
  ASSERT kv.expire('m:ttl', interval '1 millisecond');
  PERFORM pg_sleep(0.01);
  ASSERT kv.cms_query('m:ttl', 'x') = 0;
  PERFORM kv.cms_initbydim('m:ttl', 20, 3);
  ASSERT (SELECT width = 20 AND count = 0 FROM kv.cms_info('m:ttl'));

  -- kinds are strict
  BEGIN PERFORM kv.cms_incrby('m:str', 'x', 1); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.cms_query('m:str', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.get('m:a'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.cf_exists('m:a', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  ASSERT (SELECT keys FROM kv.stats_by_type() WHERE kind = 'count_min') = base + 5;

  PERFORM kv.set('m:a', 'plain');
  ASSERT (SELECT count_min_sketches FROM kv.stats()) = base + 4, 'set over a sketch frees its block';
  PERFORM kv.del(k) FROM unnest(ARRAY['m:a','m:p','m:max','m:str','m:ttl','m:o']) k;
  ASSERT (SELECT count_min_sketches FROM kv.stats()) = base, 'every block was freed';
  PERFORM kv.verify();
END $$;

SELECT 'cms OK' AS result;
