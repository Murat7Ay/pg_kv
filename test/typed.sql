-- bytea and jsonb values. Run after smoke.sql (which installs the extension).
\set ON_ERROR_STOP on
\pset footer off

-- bytea is binary-safe: every byte value, NUL included, comes back unchanged
DO $$
DECLARE
  all_bytes bytea := (SELECT string_agg(set_byte('\x00'::bytea, 0, b), '' ORDER BY b) FROM generate_series(0, 255) b);
  lim int := current_setting('pg_kv.max_value_bytes')::int;
BEGIN
  ASSERT length(all_bytes) = 256;
  PERFORM kv.set_bytea('b:all', all_bytes);
  ASSERT kv.get_bytea('b:all') = all_bytes, 'all 256 byte values round-trip';
  PERFORM kv.set_bytea('b:empty', ''::bytea);
  ASSERT kv.get_bytea('b:empty') = ''::bytea AND kv.get_bytea('b:empty') IS NOT NULL, 'empty bytea is not NULL';
  ASSERT kv.get_bytea('b:missing') IS NULL, 'missing key';
  PERFORM kv.set_bytea('b:nul', '\x0000ff00'::bytea);
  ASSERT kv.get_bytea('b:nul') = '\x0000ff00'::bytea, 'embedded and trailing NULs';
  PERFORM kv.set_bytea('b:max', decode(repeat('ab', lim), 'hex'));
  ASSERT length(kv.get_bytea('b:max')) = lim, 'exactly max_value_bytes fits';
  BEGIN PERFORM kv.set_bytea('b:big', decode(repeat('ab', lim + 1), 'hex')); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  -- kinds are strict: text and bytea readers do not mix
  BEGIN PERFORM kv.get('b:all'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.incr('b:nul'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  PERFORM kv.set('b:text', 'plain');
  BEGIN PERFORM kv.get_bytea('b:text'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  -- replacing works across kinds, like kv.set
  PERFORM kv.set_bytea('b:text', '\xdead'::bytea);
  ASSERT kv.get_bytea('b:text') = '\xdead'::bytea;
  PERFORM kv.set('b:text', 'plain again');
  ASSERT kv.get('b:text') = 'plain again';
  -- TTL
  PERFORM kv.set_bytea('b:ttl', '\x01'::bytea, interval '1 hour');
  ASSERT kv.ttl('b:ttl') > 3500000, 'ttl';
  PERFORM kv.set_bytea('b:ttl', '\x02'::bytea);
  ASSERT kv.ttl('b:ttl') = -1, 'set_bytea without ttl clears it, like kv.set';
  PERFORM kv.set_bytea('b:exp', '\x01'::bytea, interval '1 millisecond');
  PERFORM pg_sleep(0.01);
  ASSERT kv.get_bytea('b:exp') IS NULL, 'expired';
  -- a live lock is protected
  PERFORM kv.lock('b:lock', 'tok', interval '1 minute');
  BEGIN PERFORM kv.set_bytea('b:lock', '\x01'::bytea); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN object_in_use THEN NULL; END;
  ASSERT kv.unlock('b:lock', 'tok');
  PERFORM kv.del(k) FROM unnest(ARRAY['b:all','b:empty','b:nul','b:max','b:text','b:ttl']) k;
  PERFORM kv.verify();
END $$;

-- jsonb keeps PostgreSQL jsonb semantics
DO $$
DECLARE
  big numeric := 3.14159265358979323846264338327950288419716939937510;
BEGIN
  PERFORM kv.set_jsonb('j:doc', '{"b": 1, "a": [1, 2.50, "x"], "nested": {"k": null}}');
  ASSERT kv.get_jsonb('j:doc') = '{"a": [1, 2.50, "x"], "b": 1, "nested": {"k": null}}'::jsonb, 'round trip';
  ASSERT kv.get_jsonb('j:doc')::text = '{"a": [1, 2.50, "x"], "b": 1, "nested": {"k": null}}',
         'canonical jsonb text: jsonb key order, numbers as written';
  ASSERT kv.get_jsonb('j:doc') ->> 'b' = '1' AND kv.get_jsonb('j:doc') #>> '{a,2}' = 'x', 'operators work';
  ASSERT kv.get_jsonb('j:doc') @> '{"b": 1}', 'containment works';
  PERFORM kv.set_jsonb('j:num', jsonb_build_object('pi', big));
  ASSERT (kv.get_jsonb('j:num') ->> 'pi')::numeric = big, 'numeric precision beyond float8 is kept';
  PERFORM kv.set_jsonb('j:dup', '{"a": 1, "a": 2}');
  ASSERT kv.get_jsonb('j:dup') = '{"a": 2}'::jsonb, 'duplicate keys: last wins, as in jsonb';
  PERFORM kv.set_jsonb('j:null', 'null');
  ASSERT kv.get_jsonb('j:null') IS NOT NULL AND kv.get_jsonb('j:null') = 'null'::jsonb, 'JSON null is not SQL NULL';
  ASSERT kv.get_jsonb('j:missing') IS NULL, 'missing key is SQL NULL';
  PERFORM kv.set_jsonb('j:scalar', '"ü é é 😀"');
  ASSERT kv.get_jsonb('j:scalar') = '"ü é é 😀"'::jsonb, 'unicode';
  PERFORM kv.set_jsonb('j:ttl', '[]', interval '1 hour');
  ASSERT kv.ttl('j:ttl') > 3500000;
  -- kinds are strict
  BEGIN PERFORM kv.get('j:doc'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.get_bytea('j:doc'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  PERFORM kv.set('j:text', '{"looks": "like json"}');
  BEGIN PERFORM kv.get_jsonb('j:text'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  -- the internal entry point cannot store invalid JSON
  BEGIN PERFORM kv._set_jsonb_text('j:bad', '{not json'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_text_representation THEN NULL; END;
  ASSERT kv.get_jsonb('j:bad') IS NULL, 'nothing was stored';
  PERFORM kv._set_jsonb_text('j:canon', '{ "z" :1,"a":   2 }');
  ASSERT kv._get_jsonb_text('j:canon') = '{"a": 2, "z": 1}', 'stored in canonical form';
  -- size limit applies to the canonical text
  BEGIN PERFORM kv.set_jsonb('j:big', to_jsonb(repeat('x', current_setting('pg_kv.max_value_bytes')::int)));
    RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  PERFORM kv.del(k) FROM unnest(ARRAY['j:doc','j:num','j:dup','j:null','j:scalar','j:ttl','j:text','j:canon']) k;
  PERFORM kv.verify();
END $$;

SELECT 'typed OK' AS result;
