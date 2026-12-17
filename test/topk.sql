-- Top-K: kv.topk_* (needs pg_kv.max_topk > 0).
\set ON_ERROR_STOP 1
DO $$
DECLARE
  base bigint;
  block int := current_setting('pg_kv.topk_bytes')::int;
  ib int := current_setting('pg_kv.max_topk_item_bytes')::int;
  entry int := ceil((12 + ib) / 8.0) * 8;
  r record;
BEGIN
  PERFORM kv.del(k) FROM unnest(ARRAY['t:a','t:d','t:h','t:max','t:big','t:str','t:ttl']) k;
  base := (SELECT topks FROM kv.stats());
  ASSERT (SELECT topk_capacity FROM kv.stats()) = current_setting('pg_kv.max_topk')::bigint;

  -- reserve: parameters, Redis' defaults, sizing and refusals
  PERFORM kv.topk_reserve('t:a', 3, 100, 4, 0.8);
  SELECT * INTO r FROM kv.topk_info('t:a');
  ASSERT r.k = 3 AND r.width = 100 AND r.depth = 4 AND r.decay = 0.8 AND r.items = 0 AND r.item_bytes = ib
         AND r.size_bytes = block, format('topk_info %s', r);
  PERFORM kv.topk_reserve('t:d', 10);
  ASSERT (SELECT width = 8 AND depth = 7 AND decay = 0.9 FROM kv.topk_info('t:d')), 'TOPK.RESERVE defaults';
  -- the largest k that fits next to 8 x 7 buckets, and one more
  PERFORM kv.topk_reserve('t:max', (block - 40 - 8 * 8 * 7) / entry);
  BEGIN PERFORM kv.topk_reserve('t:big', (block - 40 - 8 * 8 * 7) / entry + 1); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  BEGIN PERFORM kv.topk_reserve('t:big', 1, block / 8, 1); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  ASSERT kv.ttl('t:big') = -2;
  BEGIN PERFORM kv.topk_reserve('t:a', 3); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN duplicate_object THEN NULL; END;
  PERFORM kv.set('t:str', 'v');
  BEGIN PERFORM kv.topk_reserve('t:str', 3); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN duplicate_object THEN NULL; END;
  ASSERT kv.get('t:str') = 'v', 'a refused reserve leaves the key alone';
  BEGIN PERFORM kv.topk_reserve('t:x', 0); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;
  BEGIN PERFORM kv.topk_reserve('t:x', 3, 0); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;
  BEGIN PERFORM kv.topk_reserve('t:x', 3, 8, 0); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;
  BEGIN PERFORM kv.topk_reserve('t:x', 3, 8, 7, 0); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;
  BEGIN PERFORM kv.topk_reserve('t:x', 3, 8, 7, 1.01); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;
  ASSERT kv.ttl('t:x') = -2;

  -- add / incrby / query / list, and the expelled item
  ASSERT kv.topk_add('t:a', 'x', 'y', 'x') = ARRAY[NULL, NULL, NULL]::text[];
  ASSERT kv.topk_incrby('t:a', 'z', 5) IS NULL;
  ASSERT (SELECT array_agg(item || '=' || count ORDER BY count DESC, item) FROM kv.topk_list('t:a'))
         = ARRAY['z=5', 'x=2', 'y=1'];
  ASSERT kv.topk_incrby('t:a', 'w', 3) = 'y', 'w beats y, the minimum of the full heap';
  ASSERT kv.topk_query('t:a', 'w') AND NOT kv.topk_query('t:a', 'y');
  ASSERT kv.topk_add('t:a', 'q') = ARRAY[NULL]::text[], 'q (1) does not beat x (2)';
  ASSERT (SELECT items FROM kv.topk_info('t:a')) = 3;
  BEGIN PERFORM kv.topk_add('t:a', repeat('i', ib + 1)); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  ASSERT kv.topk_add('t:a', repeat('i', ib)) IS NOT NULL, 'an item of exactly the limit fits';
  BEGIN PERFORM kv.topk_add('t:a', 'ok', NULL); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN null_value_not_allowed THEN NULL; END;
  BEGIN PERFORM kv.topk_incrby('t:a', 'x', 0); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;
  BEGIN PERFORM kv.topk_incrby('t:a', 'x', 100001); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;
  BEGIN PERFORM kv.topk_add('t:missing', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN undefined_object THEN NULL; END;
  BEGIN PERFORM kv.topk_incrby('t:missing', 'x', 1); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN undefined_object THEN NULL; END;
  ASSERT NOT kv.topk_query('t:missing', 'x') AND kv.ttl('t:missing') = -2;
  ASSERT (SELECT count(*) FROM kv.topk_list('t:missing')) = 0 AND (SELECT count(*) FROM kv.topk_info('t:missing')) = 0;

  -- heavy hitters among noise, against SQL ground truth
  PERFORM kv.topk_reserve('t:h', 5, 500, 5);
  PERFORM setseed(0.17);
  CREATE TEMP TABLE topk_truth (item text PRIMARY KEY, n bigint NOT NULL) ON COMMIT DROP;
  FOR i IN 1..30000 LOOP
    SELECT CASE WHEN x < 0.15 THEN 'h1' WHEN x < 0.27 THEN 'h2' WHEN x < 0.36 THEN 'h3'
                WHEN x < 0.42 THEN 'h4' WHEN x < 0.45 THEN 'h5' ELSE 'l' || floor(x * 100000)::int END AS item
      INTO r FROM (SELECT random() AS x) s;
    INSERT INTO topk_truth VALUES (r.item, 1) ON CONFLICT (item) DO UPDATE SET n = topk_truth.n + 1;
    PERFORM kv.topk_add('t:h', r.item);
  END LOOP;
  ASSERT (SELECT array_agg(item ORDER BY count DESC) FROM kv.topk_list('t:h')) = ARRAY['h1','h2','h3','h4','h5'],
         format('top 5 %s', (SELECT array_agg(item || '=' || count ORDER BY count DESC) FROM kv.topk_list('t:h')));
  ASSERT (SELECT bool_and(l.count <= t.n AND l.count >= 0.9 * t.n)
          FROM kv.topk_list('t:h') l JOIN topk_truth t USING (item)), 'counts within 10 % below the truth';
  RAISE NOTICE 'top 5 of % items match the SQL ground truth: %', (SELECT count(*) FROM topk_truth),
    (SELECT string_agg(l.item || ' ' || l.count || '/' || t.n, ', ' ORDER BY l.count DESC)
     FROM kv.topk_list('t:h') l JOIN topk_truth t USING (item));
  PERFORM kv.verify();

  -- TTL: kept by adds; an expired Top-K is gone and its key free again
  PERFORM kv.topk_reserve('t:ttl', 2);
  ASSERT kv.expire('t:ttl', interval '1 hour');
  PERFORM kv.topk_add('t:ttl', 'x');
  ASSERT kv.ttl('t:ttl') > 3500;
  ASSERT kv.expire('t:ttl', interval '1 millisecond');
  PERFORM pg_sleep(0.01);
  ASSERT NOT kv.topk_query('t:ttl', 'x');
  PERFORM kv.topk_reserve('t:ttl', 4);
  ASSERT (SELECT k = 4 AND items = 0 FROM kv.topk_info('t:ttl'));

  -- kinds are strict
  BEGIN PERFORM kv.topk_add('t:str', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.topk_query('t:str', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM * FROM kv.topk_list('t:str'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.get('t:a'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.cms_query('t:a', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  ASSERT (SELECT keys FROM kv.stats_by_type() WHERE kind = 'topk') = base + 5;

  PERFORM kv.set('t:a', 'plain');
  ASSERT (SELECT topks FROM kv.stats()) = base + 4, 'set over a Top-K frees its block';
  PERFORM kv.del(k) FROM unnest(ARRAY['t:a','t:d','t:h','t:max','t:str','t:ttl']) k;
  ASSERT (SELECT topks FROM kv.stats()) = base, 'every block was freed';
  PERFORM kv.verify();
END $$;

SELECT 'topk OK' AS result;
