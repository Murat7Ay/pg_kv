-- Bloom filters: kv.bf_* (needs pg_kv.max_bloom_filters > 0).
\set ON_ERROR_STOP 1
DO $$
DECLARE
  base bigint := (SELECT bloom_filters FROM kv.stats());
  block int := current_setting('pg_kv.bloom_filter_bytes')::int;
  fp int;
  r record;
BEGIN
  PERFORM kv.del(k) FROM unnest(ARRAY['b:a','b:auto','b:full','b:ttl','b:str']) k;
  ASSERT (SELECT bloom_filter_capacity FROM kv.stats()) = current_setting('pg_kv.max_bloom_filters')::bigint;

  -- reserve: parameters, sizing and refusals
  PERFORM kv.bf_reserve('b:a', 0.01, 1000);
  SELECT * INTO r FROM kv.bf_info('b:a');
  ASSERT r.capacity = 1000 AND r.items = 0 AND r.error_rate = 0.01 AND r.hashes = 7
         AND r.bits = 9586 AND r.size_bytes = block, format('bf_info %s', r);
  BEGIN PERFORM kv.bf_reserve('b:a', 0.01, 10); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN duplicate_object THEN NULL; END;
  PERFORM kv.set('b:str', 'v');
  BEGIN PERFORM kv.bf_reserve('b:str', 0.01, 10); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN duplicate_object THEN NULL; END;
  ASSERT kv.get('b:str') = 'v', 'a refused reserve leaves the key alone';
  BEGIN PERFORM kv.bf_reserve('b:big', 0.01, 1000000); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  ASSERT kv.ttl('b:big') = -2;
  BEGIN PERFORM kv.bf_reserve('b:x', 0, 10); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;
  BEGIN PERFORM kv.bf_reserve('b:x', 1.5, 10); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;
  BEGIN PERFORM kv.bf_reserve('b:x', 'NaN', 10); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;
  BEGIN PERFORM kv.bf_reserve('b:x', 0.01, -1); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;

  -- no false negatives; false positives near the configured rate
  ASSERT kv.bf_add('b:a', 'i1') AND NOT kv.bf_add('b:a', 'i1');
  PERFORM kv.bf_madd('b:a', VARIADIC array_agg('i' || i)) FROM generate_series(2, 1000) i;
  ASSERT (SELECT bool_and(kv.bf_exists('b:a', 'i' || i)) FROM generate_series(1, 1000) i), 'no false negatives';
  ASSERT (SELECT bool_and(e) FROM unnest(kv.bf_mexists('b:a', VARIADIC (SELECT array_agg('i' || i) FROM generate_series(1, 1000) i))) e);
  fp := (SELECT count(*) FROM generate_series(1, 20000) i WHERE kv.bf_exists('b:a', 'o' || i));
  ASSERT fp < 20000 * 0.02, format('%s false positives in 20000 at 1 %%', fp);
  ASSERT kv.bf_card('b:a') BETWEEN 980 AND 1000, 'items counted once (minus insert-time false positives)';
  ASSERT kv.bf_card('b:missing') = 0 AND NOT kv.bf_exists('b:missing', 'x');
  ASSERT (SELECT count(*) FROM kv.bf_info('b:missing')) = 0;
  ASSERT kv.bf_mexists('b:missing', 'x', 'y') = ARRAY[false, false];

  -- at capacity: a new item is refused, the filter is unchanged
  PERFORM kv.bf_reserve('b:full', 0.01, 20);
  PERFORM kv.bf_add('b:full', 'f' || i) FROM generate_series(1, 200) i WHERE kv.bf_card('b:full') < 20;
  ASSERT kv.bf_card('b:full') = 20;
  BEGIN
    PERFORM kv.bf_add('b:full', 'n' || i) FROM generate_series(1, 1000) i WHERE NOT kv.bf_exists('b:full', 'n' || i);
    RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  ASSERT kv.bf_card('b:full') = 20;
  ASSERT NOT kv.bf_add('b:full', 'f1'), 'known items still answer';

  -- default filter on first add
  ASSERT kv.bf_add('b:auto', 'x');
  SELECT * INTO r FROM kv.bf_info('b:auto');
  ASSERT r.error_rate = 0.01 AND r.capacity > 0 AND r.items = 1, format('default filter %s', r);

  -- TTL: kept by adds; an expired filter is gone and its key free again
  PERFORM kv.bf_reserve('b:ttl', 0.001, 100);
  ASSERT kv.expire('b:ttl', interval '1 hour');
  PERFORM kv.bf_add('b:ttl', 'x');
  ASSERT kv.ttl('b:ttl') > 3500;
  ASSERT kv.expire('b:ttl', interval '1 millisecond');
  PERFORM pg_sleep(0.01);
  ASSERT NOT kv.bf_exists('b:ttl', 'x');
  PERFORM kv.bf_reserve('b:ttl', 0.1, 10);
  ASSERT (SELECT error_rate = 0.1 AND items = 0 FROM kv.bf_info('b:ttl'));

  -- kinds are strict
  BEGIN PERFORM kv.bf_add('b:str', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.bf_exists('b:str', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.get('b:a'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.pfadd('b:a', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.bf_madd('b:a', 'x', NULL); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN null_value_not_allowed THEN NULL; END;
  ASSERT (SELECT keys FROM kv.stats_by_type() WHERE kind = 'bloom') = base + 4;

  PERFORM kv.set('b:a', 'plain');
  ASSERT (SELECT bloom_filters FROM kv.stats()) = base + 3, 'set over a filter frees its block';
  PERFORM kv.del(k) FROM unnest(ARRAY['b:a','b:auto','b:full','b:ttl','b:str']) k;
  ASSERT (SELECT bloom_filters FROM kv.stats()) = base, 'every block was freed';
  PERFORM kv.verify();
END $$;

SELECT 'bloom OK' AS result;
