-- Cuckoo filters: kv.cf_* (needs pg_kv.max_cuckoo_filters > 0).
\set ON_ERROR_STOP 1
DO $$
DECLARE
  base bigint;
  block int := current_setting('pg_kv.cuckoo_filter_bytes')::int;
  -- buckets are a power of two: the largest that fits the block after the 48-byte header
  maxbuckets bigint := 2 ^ floor(log(2, ((block - 48) / 8)::numeric));
  maxcap bigint := floor(maxbuckets * 4 * 0.95);
  fp int;
  r record;
BEGIN
  PERFORM kv.del(k) FROM unnest(ARRAY['c:a','c:auto','c:full','c:ttl','c:str','c:max','c:big']) k;
  base := (SELECT cuckoo_filters FROM kv.stats());
  ASSERT (SELECT cuckoo_filter_capacity FROM kv.stats()) = current_setting('pg_kv.max_cuckoo_filters')::bigint;

  -- reserve: parameters, sizing and refusals
  PERFORM kv.cf_reserve('c:a', 1000);
  SELECT * INTO r FROM kv.cf_info('c:a');
  ASSERT r.capacity = 1000 AND r.items = 0 AND r.deletes = 0 AND r.buckets = 512 AND r.bucket_size = 4
         AND r.fingerprint_bits = 16 AND r.max_iterations = 500 AND r.size_bytes = block, format('cf_info %s', r);
  BEGIN PERFORM kv.cf_reserve('c:a', 10); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN duplicate_object THEN NULL; END;
  PERFORM kv.set('c:str', 'v');
  BEGIN PERFORM kv.cf_reserve('c:str', 10); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN duplicate_object THEN NULL; END;
  ASSERT kv.get('c:str') = 'v', 'a refused reserve leaves the key alone';
  PERFORM kv.cf_reserve('c:max', maxcap);
  ASSERT (SELECT buckets = maxbuckets FROM kv.cf_info('c:max'));
  BEGIN PERFORM kv.cf_reserve('c:big', maxcap + 1); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  ASSERT kv.ttl('c:big') = -2;
  BEGIN PERFORM kv.cf_reserve('c:x', 0); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;
  BEGIN PERFORM kv.cf_reserve('c:x', -5); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN invalid_parameter_value THEN NULL; END;
  ASSERT kv.ttl('c:x') = -2;

  -- add / addnx / count / del; no false negatives; false positives near 2 * 4 / 2^16
  ASSERT kv.cf_add('c:a', 'i1') AND NOT kv.cf_addnx('c:a', 'i1') AND kv.cf_add('c:a', 'i1');
  ASSERT kv.cf_count('c:a', 'i1') = 2;
  ASSERT kv.cf_del('c:a', 'i1') AND kv.cf_count('c:a', 'i1') = 1;
  PERFORM kv.cf_addnx('c:a', 'i' || i) FROM generate_series(2, 1000) i;
  ASSERT (SELECT bool_and(kv.cf_exists('c:a', 'i' || i)) FROM generate_series(1, 1000) i), 'no false negatives';
  fp := (SELECT count(*) FROM generate_series(1, 50000) i WHERE kv.cf_exists('c:a', 'o' || i));
  ASSERT fp < 50000 * 0.001, format('%s false positives in 50000', fp);
  SELECT * INTO r FROM kv.cf_info('c:a');
  ASSERT r.items BETWEEN 995 AND 1000 AND r.deletes = 1, format('cf_info after adds %s', r);
  -- delete everything that was added: the filter empties, the key stays
  ASSERT (SELECT bool_and(kv.cf_del('c:a', 'i' || i)) FROM generate_series(1, 1000) i
          WHERE kv.cf_count('c:a', 'i' || i) > 0);
  ASSERT (SELECT items FROM kv.cf_info('c:a')) = 0;
  ASSERT (SELECT count(*) FROM generate_series(1, 1000) i WHERE kv.cf_exists('c:a', 'i' || i)) = 0;
  ASSERT NOT kv.cf_del('c:a', 'i1');
  ASSERT kv.ttl('c:a') = -1, 'an empty filter keeps its key';
  -- missing keys
  ASSERT NOT kv.cf_exists('c:missing', 'x') AND NOT kv.cf_del('c:missing', 'x') AND kv.cf_count('c:missing', 'x') = 0;
  ASSERT (SELECT count(*) FROM kv.cf_info('c:missing')) = 0;
  ASSERT kv.ttl('c:missing') = -2, 'reads and deletes create nothing';

  -- at capacity: an add is refused and changes nothing; a delete makes room
  PERFORM kv.cf_reserve('c:full', 20);
  PERFORM kv.cf_add('c:full', 'f' || i) FROM generate_series(1, 20) i;
  BEGIN PERFORM kv.cf_add('c:full', 'new'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  BEGIN PERFORM kv.cf_add('c:full', 'f1'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN program_limit_exceeded THEN NULL; END;
  ASSERT NOT kv.cf_addnx('c:full', 'f1'), 'a present item still answers';
  ASSERT (SELECT items FROM kv.cf_info('c:full')) = 20;
  ASSERT (SELECT bool_and(kv.cf_exists('c:full', 'f' || i)) FROM generate_series(1, 20) i);
  ASSERT kv.cf_del('c:full', 'f1') AND kv.cf_add('c:full', 'new');

  -- fill a block-sized filter to its 95 % load: every item fits, none is lost
  PERFORM kv.cf_add('c:max', 'm' || i) FROM generate_series(1, maxcap) i;
  ASSERT (SELECT items FROM kv.cf_info('c:max')) = maxcap;
  ASSERT (SELECT bool_and(kv.cf_exists('c:max', 'm' || i)) FROM generate_series(1, maxcap) i);
  PERFORM kv.verify();

  -- default filter on first add
  ASSERT kv.cf_addnx('c:auto', 'x');
  SELECT * INTO r FROM kv.cf_info('c:auto');
  ASSERT r.capacity = maxcap AND r.items = 1, format('default filter %s', r);

  -- TTL: kept by adds; an expired filter is gone and its key free again
  PERFORM kv.cf_reserve('c:ttl', 100);
  ASSERT kv.expire('c:ttl', interval '1 hour');
  PERFORM kv.cf_add('c:ttl', 'x');
  PERFORM kv.cf_del('c:ttl', 'x');
  ASSERT kv.ttl('c:ttl') > 3500;
  ASSERT kv.expire('c:ttl', interval '1 millisecond');
  PERFORM pg_sleep(0.01);
  ASSERT NOT kv.cf_exists('c:ttl', 'x') AND NOT kv.cf_del('c:ttl', 'x');
  PERFORM kv.cf_reserve('c:ttl', 10);
  ASSERT (SELECT capacity = 10 AND items = 0 FROM kv.cf_info('c:ttl'));

  -- kinds are strict
  BEGIN PERFORM kv.cf_add('c:str', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.cf_exists('c:str', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.cf_del('c:str', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.cf_count('c:str', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.get('c:a'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.bf_exists('c:a', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  BEGIN PERFORM kv.pfadd('c:a', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN wrong_object_type THEN NULL; END;
  ASSERT (SELECT keys FROM kv.stats_by_type() WHERE kind = 'cuckoo') = base + 5;

  PERFORM kv.set('c:a', 'plain');
  ASSERT (SELECT cuckoo_filters FROM kv.stats()) = base + 4, 'set over a filter frees its block';
  PERFORM kv.del(k) FROM unnest(ARRAY['c:a','c:auto','c:full','c:ttl','c:str','c:max']) k;
  ASSERT (SELECT cuckoo_filters FROM kv.stats()) = base, 'every block was freed';
  PERFORM kv.verify();
END $$;

SELECT 'cuckoo OK' AS result;
