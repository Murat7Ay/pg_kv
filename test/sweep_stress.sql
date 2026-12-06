-- Only entries with a TTL, written and removed concurrently, so that once the
-- run ends and the TTLs pass, the sweeper must reclaim every one of them while
-- its chunked scan raced with these mutations.
--   pgbench -n -c 16 -j 4 -T 5 -f /test/sweep_stress.sql postgres
\set k random(1, 50000)
\set op random(1, 6)
\if :op <= 2
SELECT kv.set('sw:' || :k, 'v', interval '80 milliseconds');
\elif :op = 3
SELECT kv.set_nx('sw:' || :k, 'nx', interval '40 milliseconds');
\elif :op = 4
SELECT kv.get('sw:' || :k);
\elif :op = 5
SELECT kv.lock('swl:' || :k, 't' || :client_id, interval '60 milliseconds');
\else
SELECT kv.del('sw:' || :k);
\endif
