-- Bitmaps: kv.setbit / getbit / bitcount / bitpos (needs pg_kv.max_bitmaps > 0).
\set ON_ERROR_STOP 1
DO $$
DECLARE
  base bigint;
  bits bigint := current_setting('pg_kv.bitmap_bytes')::bigint * 8;
  truth bool[];
  len int;       -- Redis' string length in bytes: highest byte written + 1
  step int; s int; e int; b int; want bigint; got bigint;
  mismatches int := 0;
BEGIN
  PERFORM kv.del(k) FROM unnest(ARRAY['bm:a','bm:r','bm:ttl','bm:str','bm:edge']) k;
  base := (SELECT bitmaps FROM kv.stats());
  ASSERT (SELECT bitmap_capacity FROM kv.stats()) = current_setting('pg_kv.max_bitmaps')::bigint;

  -- Redis' documented examples: "foobar" has 26 set bits
  PERFORM kv.setbit('bm:a', i * 8 + j, (get_byte('foobar'::bytea, i) >> (7 - j)) & 1)
    FROM generate_series(0, 5) i, generate_series(0, 7) j;
  ASSERT kv.bitcount('bm:a') = 26 AND kv.bitcount('bm:a', 0, 0) = 4 AND kv.bitcount('bm:a', 1, 1) = 6;
  ASSERT kv.bitcount('bm:a', 1, 1, 'byte') = 6 AND kv.bitcount('bm:a', 5, 30, 'bit') = 17;
  ASSERT kv.bitcount('bm:a', -2, -1) = 7 AND kv.bitcount('bm:a', 4, 2) = 0 AND kv.bitcount('bm:a', 6, 100) = 0;
  ASSERT kv.setbit('bm:a', 7, 1) = 0 AND kv.setbit('bm:a', 7, 0) = 1 AND kv.getbit('bm:a', 7) = 0;

  -- random setbits against a SQL array, then bitcount / bitpos over random ranges
  PERFORM setseed(0.31);
  truth := array_fill(false, ARRAY[2048]);
  len := 0;
  FOR step IN 1..3000 LOOP
    s := floor(random() * 2048)::int;
    b := (random() < 0.6)::int;
    ASSERT kv.setbit('bm:r', s, b) = truth[s + 1]::int, format('old bit at %s', s);
    truth[s + 1] := b = 1;
    len := greatest(len, s / 8 + 1);
  END LOOP;
  ASSERT (SELECT bool_and(kv.getbit('bm:r', i) = truth[i + 1]::int) FROM generate_series(0, 2047) i);
  FOR step IN 1..400 LOOP
    s := floor(random() * 600)::int - 300;
    e := floor(random() * 600)::int - 300;
    b := (random() < 0.5)::int;
    FOR u IN 0..1 LOOP  -- 0: byte ranges, 1: bit ranges
      DECLARE
        n int := CASE WHEN u = 0 THEN len ELSE len * 8 END;
        unit int := CASE WHEN u = 0 THEN 8 ELSE 1 END;
        rs int := CASE WHEN s < 0 THEN s + n ELSE s END;
        re int := CASE WHEN e < 0 THEN e + n ELSE e END;
      BEGIN
        rs := greatest(rs, 0); re := least(greatest(re, 0), n - 1);
        want := CASE WHEN rs > re THEN 0 ELSE
          (SELECT count(*) FROM generate_series(rs * unit, re * unit + unit - 1) i WHERE truth[i + 1]) END;
        got := kv.bitcount('bm:r', s, e, CASE WHEN u = 0 THEN 'byte' ELSE 'bit' END);
        IF got <> want THEN mismatches := mismatches + 1; RAISE NOTICE 'bitcount % % %: % <> %', s, e, u, got, want; END IF;
        want := CASE WHEN rs > re THEN -1 ELSE coalesce(
          (SELECT min(i) FROM generate_series(rs * unit, re * unit + unit - 1) i WHERE truth[i + 1] = (b = 1)), -1) END;
        got := kv.bitpos('bm:r', b, s, e, CASE WHEN u = 0 THEN 'byte' ELSE 'bit' END);
        IF got <> want THEN mismatches := mismatches + 1; RAISE NOTICE 'bitpos % % % %: % <> %', b, s, e, u, got, want; END IF;
      END;
    END LOOP;
  END LOOP;
  ASSERT mismatches = 0, format('%s mismatches', mismatches);
  ASSERT kv.bitcount('bm:r') = (SELECT count(*) FROM unnest(truth) t WHERE t);
  ASSERT kv.bitpos('bm:r', 1) = coalesce((SELECT min(i) FROM generate_series(0, 2047) i WHERE truth[i + 1]), -1);
  RAISE NOTICE 'bitcount and bitpos over 800 random ranges match the SQL ground truth';

  -- the edge of the bitmap: an offset past it is 54000 on set and 0 on get
  ASSERT kv.setbit('bm:edge', bits - 1, 1) = 0 AND kv.getbit('bm:edge', bits - 1) = 1;
  BEGIN PERFORM kv.setbit('bm:edge', bits, 1); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  BEGIN PERFORM kv.setbit('bm:x', bits, 0); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  ASSERT kv.ttl('bm:x') = -2, 'a refused setbit creates nothing';
  ASSERT kv.getbit('bm:edge', bits) = 0 AND kv.getbit('bm:edge', 9223372036854775807) = 0;
  ASSERT kv.bitcount('bm:edge') = 1 AND kv.bitpos('bm:edge', 1) = bits - 1;
  ASSERT kv.bitpos('bm:edge', 0, -1) = bits - 8;
  BEGIN PERFORM kv.setbit('bm:edge', -1, 1); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;
  BEGIN PERFORM kv.getbit('bm:edge', -1); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;
  BEGIN PERFORM kv.setbit('bm:edge', 0, 2); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;
  BEGIN PERFORM kv.bitpos('bm:edge', -1); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;
  BEGIN PERFORM kv.bitcount('bm:edge', 0, -1, 'nibble'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;

  -- missing keys
  ASSERT kv.getbit('bm:missing', 0) = 0 AND kv.bitcount('bm:missing') = 0;
  ASSERT kv.bitpos('bm:missing', 0) = 0 AND kv.bitpos('bm:missing', 1) = -1;
  ASSERT kv.ttl('bm:missing') = -2, 'reads create nothing';

  -- TTL: kept by setbit; an expired bitmap is gone and its block comes back zeroed
  PERFORM kv.setbit('bm:ttl', 3, 1);
  ASSERT kv.expire('bm:ttl', interval '1 hour');
  PERFORM kv.setbit('bm:ttl', 4, 1);
  ASSERT kv.ttl('bm:ttl') > 3500;
  ASSERT kv.expire('bm:ttl', interval '1 millisecond');
  PERFORM pg_sleep(0.01);
  ASSERT kv.getbit('bm:ttl', 3) = 0 AND kv.bitcount('bm:ttl') = 0;
  ASSERT kv.setbit('bm:ttl', 9, 1) = 0 AND kv.bitcount('bm:ttl') = 1 AND kv.ttl('bm:ttl') = -1;

  -- kinds are strict
  PERFORM kv.set('bm:str', 'v');
  BEGIN PERFORM kv.setbit('bm:str', 0, 1); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.getbit('bm:str', 0); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.bitpos('bm:str', 1); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.get('bm:a'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.bf_exists('bm:a', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  ASSERT (SELECT keys FROM kv.stats_by_type() WHERE kind = 'bitmap') = base + 4;
  PERFORM kv.verify();

  PERFORM kv.set('bm:a', 'plain');
  ASSERT (SELECT bitmaps FROM kv.stats()) = base + 3, 'set over a bitmap frees its block';
  PERFORM kv.del(k) FROM unnest(ARRAY['bm:a','bm:r','bm:ttl','bm:str','bm:edge']) k;
  ASSERT (SELECT bitmaps FROM kv.stats()) = base, 'every block was freed';
  PERFORM kv.verify();
END $$;

SELECT 'bitmap OK' AS result;
