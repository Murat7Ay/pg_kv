-- Concurrent Top-K workload over a few shared structures, with deletes and
-- expiry so blocks are freed and reused under load. Structures come from
-- -D topks=N: keep N within pg_kv.max_topk. Needs test/topk_setup.sql
-- (kv_test_topk_add creates a missing structure).
--   pgbench -n -c 32 -j 8 -T 15 -D topks=4 -f /test/topk_stress.sql postgres
\set t random(1, :topks)
\set e random_exponential(1, 200, 5)
\set op random(1, 40)
\if :op <= 20
SELECT public.kv_test_topk_add('tk-' || :t, 'e' || :e);
\elif :op <= 30
SELECT kv.topk_query('tk-' || :t, 'e' || :e);
\elif :op <= 35
SELECT count(*) FROM kv.topk_list('tk-' || :t);
\elif :op <= 37
SELECT count(*) FROM kv.topk_info('tk-' || :t);
\elif :op = 38
SELECT kv.expire('tk-' || :t, interval '30 milliseconds');
\else
SELECT kv.del('tk-' || :t);
\endif
