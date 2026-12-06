-- Conditional sets and locks mixed into the string stress workload (same 's:'
-- keyspace as stress.sql, so they race with set, get, del, expire and expiry).
-- Lock TTLs stay short so pinned entries cannot fill a shard on the tiny server.
--   pgbench -n -c 32 -j 8 -T 20 -f /test/stress.sql@1 -f /test/lock_stress.sql@1 postgres
\set k random(1, 5000)
\set op random(1, 5)
\if :op = 1
SELECT kv.lock('s:' || :k, 't' || :client_id, interval '30 milliseconds');
\elif :op = 2
SELECT kv.unlock('s:' || :k, 't' || :client_id);
\elif :op = 3
SELECT kv.extend('s:' || :k, 't' || :client_id, interval '40 milliseconds');
\elif :op = 4
SELECT kv.set_nx('s:' || :k, 'nx', interval '50 milliseconds');
\else
SELECT kv.set_xx('s:' || :k, 'xx');
\endif
