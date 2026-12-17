-- A server with every setting at its default: the probabilistic structures are
-- off (decision D8) and say how to enable them; Hash and Set are on.
DO $$
BEGIN
  ASSERT current_setting('pg_kv.max_hyperloglogs') = '0';
  ASSERT (SELECT hyperloglog_capacity = 0 FROM kv.stats());
  BEGIN PERFORM kv.pfadd('d:h', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN object_not_in_prerequisite_state THEN NULL; END;
  BEGIN PERFORM kv.pfcount('d:h'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN object_not_in_prerequisite_state THEN NULL; END;
  BEGIN PERFORM kv.pfmerge('d:h', 'd:g'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN object_not_in_prerequisite_state THEN NULL; END;
  ASSERT kv.ttl('d:h') = -2;
  ASSERT current_setting('pg_kv.max_bloom_filters') = '0' AND (SELECT bloom_filter_capacity = 0 FROM kv.stats());
  BEGIN PERFORM kv.bf_add('d:b', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN object_not_in_prerequisite_state THEN NULL; END;
  BEGIN PERFORM kv.bf_reserve('d:b', 0.01, 10); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN object_not_in_prerequisite_state THEN NULL; END;
  BEGIN PERFORM kv.bf_exists('d:b', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN object_not_in_prerequisite_state THEN NULL; END;
  ASSERT kv.ttl('d:b') = -2;
  ASSERT current_setting('pg_kv.max_cuckoo_filters') = '0' AND (SELECT cuckoo_filter_capacity = 0 FROM kv.stats());
  BEGIN PERFORM kv.cf_add('d:c', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN object_not_in_prerequisite_state THEN NULL; END;
  BEGIN PERFORM kv.cf_reserve('d:c', 10); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN object_not_in_prerequisite_state THEN NULL; END;
  BEGIN PERFORM kv.cf_exists('d:c', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN object_not_in_prerequisite_state THEN NULL; END;
  BEGIN PERFORM kv.cf_del('d:c', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN object_not_in_prerequisite_state THEN NULL; END;
  ASSERT kv.ttl('d:c') = -2;
  ASSERT current_setting('pg_kv.max_count_min_sketches') = '0' AND (SELECT count_min_sketch_capacity = 0 FROM kv.stats());
  BEGIN PERFORM kv.cms_initbydim('d:m', 10, 2); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN object_not_in_prerequisite_state THEN NULL; END;
  BEGIN PERFORM kv.cms_initbyprob('d:m', 0.01, 0.01); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN object_not_in_prerequisite_state THEN NULL; END;
  BEGIN PERFORM kv.cms_incrby('d:m', 'x', 1); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN object_not_in_prerequisite_state THEN NULL; END;
  BEGIN PERFORM kv.cms_query('d:m', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN object_not_in_prerequisite_state THEN NULL; END;
  ASSERT kv.ttl('d:m') = -2;
  ASSERT current_setting('pg_kv.max_topk') = '0' AND (SELECT topk_capacity = 0 FROM kv.stats());
  BEGIN PERFORM kv.topk_reserve('d:t', 3); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN object_not_in_prerequisite_state THEN NULL; END;
  BEGIN PERFORM kv.topk_add('d:t', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN object_not_in_prerequisite_state THEN NULL; END;
  BEGIN PERFORM kv.topk_query('d:t', 'x'); RAISE EXCEPTION 'no error';
  EXCEPTION WHEN object_not_in_prerequisite_state THEN NULL; END;
  ASSERT kv.ttl('d:t') = -2;
  ASSERT current_setting('pg_kv.max_hash_fields') = '50000' AND current_setting('pg_kv.max_set_members') = '100000';
  ASSERT kv.hset('d:hash', 'f', 'v') AND kv.sadd('d:set', 'm');
  PERFORM kv.del('d:hash'), kv.del('d:set');
  PERFORM kv.verify();
END $$;

SELECT 'defaults OK' AS result;
