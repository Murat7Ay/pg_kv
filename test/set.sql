-- Sets. Run after smoke.sql (which installs the extension).
\set ON_ERROR_STOP on
\pset footer off

-- basic semantics
DO $$
BEGIN
  PERFORM kv.del('s');
  ASSERT kv.sadd('s', 'a'), 'new member returns true';
  ASSERT kv.sadd('s', 'b');
  ASSERT NOT kv.sadd('s', 'a'), 'existing member returns false';
  ASSERT kv.sadd('s', ''), 'the empty string is a member like any other';
  ASSERT kv.scard('s') = 3 AND kv.scard('missing') = 0, 'scard';
  ASSERT kv.sismember('s', 'b') AND NOT kv.sismember('s', 'z') AND NOT kv.sismember('missing', 'a'), 'sismember';
  ASSERT (SELECT array_agg(m) FROM kv.smembers('s') m) = ARRAY['a', 'b', ''], 'smembers in insertion order';
  ASSERT (SELECT count(*) FROM kv.smembers('missing')) = 0, 'smembers of a missing key is empty';
  ASSERT kv.srem('s', '') AND NOT kv.srem('s', ''), 'srem';
  ASSERT NOT kv.srem('missing', 'a'), 'srem on a missing key';
  ASSERT kv.srem('s', 'a') AND kv.srem('s', 'b');
  ASSERT kv.ttl('s') = -2, 'an emptied set is deleted';
  ASSERT kv.sadd('s', 'x') AND kv.expire('s', interval '1 hour');
  ASSERT NOT kv.sadd('s', 'x') AND kv.sadd('s', 'y') AND kv.ttl('s') > 0, 'sadd keeps the TTL';
  ASSERT kv.del('s');
  PERFORM kv.verify();
END $$;

-- error paths, each with its SQLSTATE
DO $$
BEGIN
  BEGIN PERFORM kv.sadd('se', repeat('m', current_setting('pg_kv.max_set_member_bytes')::int + 1));
    RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  BEGIN PERFORM kv.sadd(repeat('k', current_setting('pg_kv.max_key_bytes')::int + 1), 'm');
    RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  ASSERT kv.sadd('se', repeat('m', current_setting('pg_kv.max_set_member_bytes')::int)), 'exactly at the limit fits';
  PERFORM kv.set('ss', 'plain');
  PERFORM kv.hset('sh', 'f', 'v');
  PERFORM kv.zadd('sz', 'm', 1);
  BEGIN PERFORM kv.sadd('ss', 'm'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.sismember('sh', 'm'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.smembers('sz'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.hget('se', 'f'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.zcard('se'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.get('se'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  PERFORM kv.lock('sl', 'tok', interval '1 minute');
  BEGIN PERFORM kv.sadd('sl', 'm'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  ASSERT kv.unlock('sl', 'tok');
  -- kv.set replaces a set and frees its members
  PERFORM kv.set('se', 'now a string');
  ASSERT kv.get('se') = 'now a string';
  PERFORM kv.del('se'); PERFORM kv.del('ss'); PERFORM kv.del('sh'); PERFORM kv.del('sz');
  ASSERT (SELECT set_members FROM kv.stats()) = 0, 'every member was freed';
  PERFORM kv.verify();
END $$;

-- an expired set is a missing key
DO $$
BEGIN
  PERFORM kv.sadd('sx', 'a');
  PERFORM kv.sadd('sx', 'b');
  PERFORM kv.expire('sx', interval '1 millisecond');
  PERFORM pg_sleep(0.01);
  ASSERT kv.scard('sx') = 0 AND NOT kv.sismember('sx', 'a') AND NOT kv.srem('sx', 'a'), 'expired reads as missing';
  ASSERT kv.sadd('sx', 'c') AND kv.scard('sx') = 1 AND kv.ttl('sx') = -1, 'sadd starts a new set';
  PERFORM kv.del('sx');
  ASSERT (SELECT set_members FROM kv.stats()) = 0, 'the expired members were freed';
END $$;

-- random operations against a SQL table as ground truth
CREATE TEMP TABLE struth (k text, m text, PRIMARY KEY (k, m));
DO $$
DECLARE
  sk text; sm text; op int; r boolean;
BEGIN
  FOR i IN 1..20000 LOOP
    sk := 'sr:' || (random() * 8)::int;
    sm := 'm' || (random() * 80)::int;
    op := (random() * 9)::int;
    IF op <= 4 THEN
      r := kv.sadd(sk, sm);
      ASSERT r = NOT EXISTS (SELECT 1 FROM struth WHERE k = sk AND m = sm), 'sadd return value';
      INSERT INTO struth VALUES (sk, sm) ON CONFLICT DO NOTHING;
    ELSIF op <= 7 THEN
      r := kv.srem(sk, sm);
      ASSERT r = EXISTS (SELECT 1 FROM struth WHERE k = sk AND m = sm), 'srem return value';
      DELETE FROM struth WHERE k = sk AND m = sm;
    ELSE
      ASSERT kv.sismember(sk, sm) = EXISTS (SELECT 1 FROM struth WHERE k = sk AND m = sm), 'sismember';
    END IF;
  END LOOP;
  FOR sk IN SELECT 'sr:' || g FROM generate_series(0, 8) g LOOP
    ASSERT kv.scard(sk) = (SELECT count(*) FROM struth WHERE k = sk), 'scard matches';
    ASSERT (SELECT coalesce(array_agg(x ORDER BY x), '{}') FROM kv.smembers(sk) x)
         = (SELECT coalesce(array_agg(m ORDER BY m), '{}') FROM struth WHERE k = sk), 'smembers matches';
  END LOOP;
  PERFORM kv.verify();
  RAISE NOTICE 'members of % sets match the SQL ground truth', (SELECT count(DISTINCT k) FROM struth);
  PERFORM kv.del('sr:' || g) FROM generate_series(0, 8) g;
  ASSERT (SELECT set_members FROM kv.stats()) = 0;
END $$;

SELECT 'set OK' AS result;
