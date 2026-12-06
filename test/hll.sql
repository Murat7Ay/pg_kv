-- HyperLogLog: kv.pfadd / kv.pfcount / kv.pfmerge (needs pg_kv.max_hyperloglogs > 0).
\set ON_ERROR_STOP 1
DO $$
DECLARE
  base bigint := (SELECT hyperloglogs FROM kv.stats());
  est bigint;
BEGIN
  PERFORM kv.del(k) FROM unnest(ARRAY['h:a','h:b','h:c','h:u','h:s','h:x','h:ttl']) k;
  ASSERT (SELECT hyperloglog_capacity FROM kv.stats()) = current_setting('pg_kv.max_hyperloglogs')::bigint;

  ASSERT kv.pfadd('h:a', 'x', 'y', 'z'), 'new elements change the estimate';
  ASSERT NOT kv.pfadd('h:a', 'x'), 'a known element does not';
  ASSERT kv.pfcount('h:a') = 3;
  ASSERT kv.pfcount('h:none') = 0, 'a missing key counts as empty';
  ASSERT kv.pfadd('h:x', VARIADIC ARRAY[]::text[]), 'creating an empty HyperLogLog counts as a change';
  ASSERT NOT kv.pfadd('h:x', VARIADIC ARRAY[]::text[]);
  ASSERT kv.pfcount('h:x') = 0;
  -- elements are compared as bytes: case, whitespace and the empty string differ
  PERFORM kv.pfadd('h:s', 'A', 'a', ' a', '');
  ASSERT kv.pfcount('h:s') = 4;

  -- accuracy over a range of cardinalities: within 4 standard errors (3.25 %)
  FOR n IN 1..5 LOOP
    PERFORM kv.del('h:b');
    PERFORM kv.pfadd('h:b', VARIADIC array_agg('acc' || n || ':' || i)) FROM generate_series(1, (10 ^ n)::int) i;
    est := kv.pfcount('h:b');
    ASSERT abs(est - 10 ^ n) <= greatest(1, 0.0325 * 10 ^ n), format('n=%s estimate %s', 10 ^ n, est);
  END LOOP;

  -- union: two overlapping halves
  PERFORM kv.del('h:b');
  PERFORM kv.pfadd('h:b', VARIADIC array_agg('u' || i)) FROM generate_series(1, 30000) i;
  PERFORM kv.pfadd('h:c', VARIADIC array_agg('u' || i)) FROM generate_series(20001, 50000) i;
  est := kv.pfcount('h:b', 'h:c');
  ASSERT abs(est - 50000) <= 1625, format('union estimate %s', est);
  ASSERT kv.pfcount('h:b', 'h:c', 'h:none') = est;
  ASSERT kv.pfcount('h:b', 'h:b') = kv.pfcount('h:b'), 'a key given twice counts once';
  PERFORM kv.pfmerge('h:u', 'h:b', 'h:c');
  ASSERT kv.pfcount('h:u') = est, 'pfmerge stores the union';
  PERFORM kv.pfmerge('h:u', VARIADIC ARRAY[]::text[]);
  ASSERT kv.pfcount('h:u') = est, 'merging nothing keeps the destination';
  PERFORM kv.pfmerge('h:a', 'h:b');
  ASSERT kv.pfcount('h:a') = kv.pfcount('h:a', 'h:b'), 'the destination keeps its own registers';
  PERFORM kv.pfmerge('h:new', 'h:none');
  ASSERT kv.pfcount('h:new') = 0 AND kv.ttl('h:new') = -1, 'pfmerge creates the destination';
  PERFORM kv.del('h:new');

  -- TTL: kept by pfadd and pfmerge, an expired HyperLogLog starts empty
  PERFORM kv.pfadd('h:ttl', 'a', 'b');
  ASSERT kv.expire('h:ttl', interval '1 hour');
  PERFORM kv.pfadd('h:ttl', 'c');
  PERFORM kv.pfmerge('h:ttl', 'h:a');
  ASSERT kv.ttl('h:ttl') > 3500, 'writes keep the TTL';
  ASSERT kv.expire('h:ttl', interval '1 millisecond');
  PERFORM pg_sleep(0.01);
  ASSERT kv.pfcount('h:ttl') = 0;
  ASSERT kv.pfadd('h:ttl', 'z') AND kv.pfcount('h:ttl') = 1 AND kv.ttl('h:ttl') = -1;

  -- errors
  PERFORM kv.set('h:str', 'v');
  BEGIN PERFORM kv.pfadd('h:str', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.pfcount('h:a', 'h:str'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.pfmerge('h:str', 'h:a'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.pfmerge('h:a', 'h:str'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.get('h:a'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.pfadd('h:a', NULL); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN null_value_not_allowed THEN NULL; END;
  BEGIN PERFORM kv.pfadd(repeat('k', current_setting('pg_kv.max_key_bytes')::int + 1), 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  ASSERT kv.pfcount(repeat('k', current_setting('pg_kv.max_key_bytes')::int + 1)) = 0;
  ASSERT (SELECT keys FROM kv.stats_by_type() WHERE kind = 'hyperloglog') = base + 7;

  -- kv.set over a HyperLogLog frees its block
  PERFORM kv.set('h:u', 'plain');
  ASSERT (SELECT hyperloglogs FROM kv.stats()) = base + 6;
  PERFORM kv.del(k) FROM unnest(ARRAY['h:a','h:b','h:c','h:u','h:s','h:x','h:ttl','h:str']) k;
  ASSERT (SELECT hyperloglogs FROM kv.stats()) = base, 'every block was freed';
  PERFORM kv.verify();
END $$;

SELECT 'hll OK' AS result;
