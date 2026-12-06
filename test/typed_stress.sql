-- Concurrent bytea/jsonb workload sharing keys with each other, so readers
-- race with writers that change the key's kind (WRONGTYPE is caught).
--   pgbench -n -c 32 -j 8 -T 15 -f /test/typed_stress.sql postgres
\set k random(1, 500)
\set op random(1, 10)
\if :op <= 3
SELECT kv.set_bytea('ty:' || :k, decode(md5(:k::text), 'hex'), interval '2 seconds');
\elif :op <= 6
SELECT kv.set_jsonb('ty:' || :k, jsonb_build_object('k', :k::int, 'n', :op::int), interval '2 seconds');
\elif :op <= 8
DO $$ BEGIN PERFORM kv.get_bytea('ty:' || (random() * 500)::int); EXCEPTION WHEN wrong_object_type THEN NULL; END $$;
\else
DO $$ BEGIN PERFORM kv.get_jsonb('ty:' || (random() * 500)::int) ->> 'k'; EXCEPTION WHEN wrong_object_type THEN NULL; END $$;
\endif
