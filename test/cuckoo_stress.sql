-- Concurrent Cuckoo filter workload over a few shared filters: adds, deletes
-- of added items, lookups, and deletes and expiry of whole filters so blocks
-- are freed and reused under load. Filters come from -D cuckoos=N: keep N
-- within pg_kv.max_cuckoo_filters. At most 232 distinct items per filter
-- (e1..e100, n1..n100, one d<client> per client), so a filter created by an
-- add (as many items as a block holds) never fills with blocks of 2048 bytes
-- or more.
--   pgbench -n -c 32 -j 8 -T 15 -D cuckoos=4 -f /test/cuckoo_stress.sql postgres
\set f random(1, :cuckoos)
\set e random(1, 100)
\set op random(1, 40)
\if :op <= 12
SELECT kv.cf_addnx('cf-' || :f, 'e' || :e);
\elif :op <= 16
SELECT kv.cf_addnx('cf-' || :f, 'n' || :e);
\elif :op <= 20
-- a duplicate-capable add and its delete: only this client uses d<client_id>
SELECT kv.cf_add('cf-' || :f, 'd' || :client_id);
SELECT kv.cf_del('cf-' || :f, 'd' || :client_id);
\elif :op <= 22
SELECT kv.cf_del('cf-' || :f, 'n' || :e);
\elif :op <= 34
SELECT kv.cf_exists('cf-' || :f, 'e' || :e);
\elif :op <= 36
SELECT kv.cf_count('cf-' || :f, 'e' || :e);
\elif :op = 37
SELECT count(*) FROM kv.cf_info('cf-' || :f);
\elif :op = 38
SELECT kv.expire('cf-' || :f, interval '30 milliseconds');
\else
SELECT kv.del('cf-' || :f);
\endif
