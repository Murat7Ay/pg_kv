-- Hashes. Run after smoke.sql (which installs the extension).
\set ON_ERROR_STOP on
\pset footer off

-- basic semantics
DO $$
BEGIN
  PERFORM kv.del('h');
  ASSERT kv.hset('h', 'name', 'alice'), 'new field returns true';
  ASSERT kv.hset('h', 'city', 'paris');
  ASSERT NOT kv.hset('h', 'name', 'bob'), 'update returns false';
  ASSERT kv.hget('h', 'name') = 'bob', 'hget after update';
  ASSERT kv.hget('h', 'nobody') IS NULL, 'hget of missing field';
  ASSERT kv.hget('missing', 'f') IS NULL, 'hget of missing key';
  ASSERT kv.hlen('h') = 2 AND kv.hlen('missing') = 0, 'hlen';
  ASSERT kv.hexists('h', 'city') AND NOT kv.hexists('h', 'zip') AND NOT kv.hexists('missing', 'f'), 'hexists';
  ASSERT (SELECT array_agg(field || '=' || value) FROM kv.hgetall('h')) = ARRAY['name=bob', 'city=paris'],
         'hgetall in insertion order';
  ASSERT (SELECT count(*) FROM kv.hgetall('missing')) = 0, 'hgetall of missing key is empty';
  ASSERT kv.hset('h', '', ''), 'empty field and value are allowed';
  ASSERT kv.hget('h', '') = '';
  ASSERT kv.hdel('h', '') AND NOT kv.hdel('h', ''), 'hdel';
  ASSERT NOT kv.hdel('missing', 'f'), 'hdel on a missing key';
  -- hincrby
  ASSERT kv.hincrby('h', 'n') = 1, 'hincrby creates the field at 0 + 1';
  ASSERT kv.hincrby('h', 'n', 41) = 42;
  ASSERT kv.hincrby('h', 'n', -50) = -8;
  ASSERT kv.hget('h', 'n') = '-8', 'hincrby stores text';
  ASSERT kv.hincrby('hn', 'f', 5) = 5, 'hincrby creates the hash';
  PERFORM kv.hset('h', 'big', '9223372036854775807');
  -- an emptied hash is deleted
  ASSERT kv.hdel('hn', 'f');
  ASSERT kv.get('hn') IS NULL AND kv.hlen('hn') = 0, 'empty hash is deleted';
  ASSERT kv.set_nx('hn', 'free'), 'its key is free again';
  PERFORM kv.del('hn');
  -- TTL, del and set work on hashes like on any key
  ASSERT kv.expire('h', interval '1 hour') AND kv.ttl('h') > 0, 'expire';
  ASSERT NOT kv.hset('h', 'name', 'carol') AND kv.ttl('h') > 0, 'hset keeps the TTL';
  PERFORM kv.set('h2', 'plain');
  ASSERT kv.del('h'), 'del';
  ASSERT kv.hlen('h') = 0;
  PERFORM kv.verify();
END $$;

-- error paths, each with its SQLSTATE
DO $$
DECLARE big text := repeat('x', current_setting('pg_kv.max_hash_value_bytes')::int + 1);
BEGIN
  PERFORM kv.hset('he', 'n', 'not a number');
  PERFORM kv.hset('he', 'big', '9223372036854775807');
  BEGIN PERFORM kv.hincrby('he', 'n'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_text_representation THEN NULL; END;
  BEGIN PERFORM kv.hincrby('he', 'big'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN numeric_value_out_of_range THEN NULL; END;
  ASSERT kv.hget('he', 'big') = '9223372036854775807', 'a failed hincrby leaves the value';
  BEGIN PERFORM kv.hset('he', repeat('f', current_setting('pg_kv.max_hash_field_bytes')::int + 1), 'v');
    RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  BEGIN PERFORM kv.hset('he', 'f', big); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  BEGIN PERFORM kv.hset(repeat('k', current_setting('pg_kv.max_key_bytes')::int + 1), 'f', 'v');
    RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  ASSERT kv.hset('he', repeat('f', current_setting('pg_kv.max_hash_field_bytes')::int),
                 repeat('v', current_setting('pg_kv.max_hash_value_bytes')::int)), 'exactly at the limits fits';
  -- WRONGTYPE both ways
  PERFORM kv.set('hs', 'plain');
  PERFORM kv.zadd('hz', 'm', 1);
  BEGIN PERFORM kv.hset('hs', 'f', 'v'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.hget('hz', 'f'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.hgetall('hs'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.get('he'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.incr('he'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.zadd('he', 'm', 1); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  -- a live lock is not a hash, and a hash is not a lock
  PERFORM kv.lock('hl', 'tok', interval '1 minute');
  BEGIN PERFORM kv.hset('hl', 'f', 'v'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.unlock('he', 'tok'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  ASSERT kv.unlock('hl', 'tok');
  -- kv.set replaces a hash and frees its fields
  ASSERT (SELECT hash_fields FROM kv.stats()) >= 3;
  PERFORM kv.set('he', 'now a string');
  ASSERT kv.get('he') = 'now a string';
  PERFORM kv.del('he'); PERFORM kv.del('hs'); PERFORM kv.del('hz');
  ASSERT (SELECT hash_fields FROM kv.stats()) = 0, 'every field was freed';
  PERFORM kv.verify();
END $$;

-- an expired hash is a missing key, and writing to it starts a new hash
DO $$
BEGIN
  PERFORM kv.hset('hx', 'a', '1');
  PERFORM kv.hset('hx', 'b', '2');
  PERFORM kv.expire('hx', interval '1 millisecond');
  PERFORM pg_sleep(0.01);
  ASSERT kv.hget('hx', 'a') IS NULL AND kv.hlen('hx') = 0 AND NOT kv.hexists('hx', 'a'), 'expired reads as missing';
  ASSERT NOT kv.hdel('hx', 'a'), 'hdel on an expired hash';
  ASSERT kv.hset('hx', 'c', '3'), 'hset on an expired hash creates a new one';
  ASSERT kv.hlen('hx') = 1 AND kv.hget('hx', 'a') IS NULL AND kv.ttl('hx') = -1, 'old fields and TTL are gone';
  PERFORM kv.del('hx');
  ASSERT (SELECT hash_fields FROM kv.stats()) = 0, 'the expired fields were freed';
END $$;

-- random operations against a SQL table as ground truth
CREATE TEMP TABLE truth (k text, f text, v text, PRIMARY KEY (k, f));
DO $$
DECLARE
  hk text; hf text; hv text; op int; n bigint; added boolean; existed boolean;
BEGIN
  FOR i IN 1..20000 LOOP
    hk := 'hr:' || (random() * 8)::int;
    hf := 'f' || (random() * 60)::int;
    op := (random() * 9)::int;
    IF op <= 4 THEN
      hv := md5(random()::text);
      added := kv.hset(hk, hf, hv);
      ASSERT added = NOT EXISTS (SELECT 1 FROM truth WHERE truth.k = hk AND truth.f = hf), 'hset return value';
      INSERT INTO truth VALUES (hk, hf, hv) ON CONFLICT (k, f) DO UPDATE SET v = excluded.v;
    ELSIF op <= 6 THEN
      existed := kv.hdel(hk, hf);
      ASSERT existed = EXISTS (SELECT 1 FROM truth WHERE truth.k = hk AND truth.f = hf), 'hdel return value';
      DELETE FROM truth WHERE truth.k = hk AND truth.f = hf;
    ELSIF op = 7 THEN
      n := (random() * 100)::int - 50;
      IF EXISTS (SELECT 1 FROM truth WHERE truth.k = hk AND truth.f = hf AND truth.v !~ '^-?[0-9]{1,15}$') THEN
        CONTINUE;
      END IF;
      n := kv.hincrby(hk, hf, n);
      INSERT INTO truth VALUES (hk, hf, n::text) ON CONFLICT (k, f) DO UPDATE SET v = excluded.v;
    ELSE
      ASSERT kv.hget(hk, hf) IS NOT DISTINCT FROM (SELECT v FROM truth WHERE truth.k = hk AND truth.f = hf), 'hget';
    END IF;
  END LOOP;
  FOR hk IN SELECT DISTINCT 'hr:' || g FROM generate_series(0, 8) g LOOP
    ASSERT kv.hlen(hk) = (SELECT count(*) FROM truth WHERE truth.k = hk), 'hlen matches';
    ASSERT (SELECT coalesce(array_agg(field || '=' || value ORDER BY field), '{}') FROM kv.hgetall(hk))
         = (SELECT coalesce(array_agg(f || '=' || v ORDER BY f), '{}') FROM truth WHERE truth.k = hk), 'hgetall matches';
  END LOOP;
  PERFORM kv.verify();
  RAISE NOTICE 'fields of % hashes match the SQL ground truth', (SELECT count(DISTINCT k) FROM truth);
  PERFORM kv.del('hr:' || g) FROM generate_series(0, 8) g;
  ASSERT (SELECT hash_fields FROM kv.stats()) = 0;
END $$;

SELECT 'hash OK' AS result;
