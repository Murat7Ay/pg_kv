-- Concurrent Count-Min workload over a few shared sketches, with deletes and
-- expiry so blocks are freed and reused under load. Sketches come from
-- -D sketches=N: keep N within pg_kv.max_count_min_sketches. Needs
-- test/cms_setup.sql (kv_test_cms_incrby creates a missing sketch).
--   pgbench -n -c 32 -j 8 -T 15 -D sketches=4 -f /test/cms_stress.sql postgres
\set s random(1, :sketches)
\set e random(1, 500)
\set n random(1, 10)
\set op random(1, 40)
\if :op <= 20
SELECT public.kv_test_cms_incrby('cm-' || :s, 'e' || :e, :n);
\elif :op <= 34
SELECT kv.cms_query('cm-' || :s, 'e' || :e);
\elif :op <= 37
SELECT count(*) FROM kv.cms_info('cm-' || :s);
\elif :op = 38
SELECT kv.expire('cm-' || :s, interval '30 milliseconds');
\else
SELECT kv.del('cm-' || :s);
\endif
