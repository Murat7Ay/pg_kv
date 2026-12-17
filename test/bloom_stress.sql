-- Concurrent Bloom filter workload over a few shared filters, with deletes and
-- expiry so blocks are freed and reused under load. Filters come from
-- -D blooms=N: keep N within pg_kv.max_bloom_filters.
--   pgbench -n -c 32 -j 8 -T 15 -D blooms=4 -f /test/bloom_stress.sql postgres
\set f random(1, :blooms)
\set e random(1, 200)
\set op random(1, 40)
\if :op <= 16
SELECT kv.bf_add('bf-' || :f, 'e' || :e);
\elif :op <= 20
SELECT kv.bf_madd('bf-' || :f, 'm' || :e, 'n' || :e);
\elif :op <= 34
SELECT kv.bf_exists('bf-' || :f, 'e' || :e);
\elif :op <= 36
SELECT kv.bf_card('bf-' || :f);
\elif :op = 37
SELECT count(*) FROM kv.bf_info('bf-' || :f);
\elif :op = 38
SELECT kv.expire('bf-' || :f, interval '30 milliseconds');
\else
SELECT kv.del('bf-' || :f);
\endif
