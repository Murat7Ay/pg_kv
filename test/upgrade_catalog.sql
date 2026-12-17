-- The extension's SQL objects as one sorted listing: every function's full
-- definition, privileges and comment, and the extension's member count.
-- test/upgrade.sh compares it between an updated and a fresh database.
\pset format unaligned
\pset tuples_only on
SELECT 'extension ' || extversion || ', ' ||
       (SELECT count(*) FROM pg_depend d WHERE d.refobjid = e.oid AND d.deptype = 'e') || ' members'
FROM pg_extension e WHERE extname = 'pg_kv';
SELECT p.oid::regprocedure::text
       || E'\n  acl: ' || coalesce(p.proacl::text, 'default')
       || E'\n  comment: ' || coalesce(obj_description(p.oid, 'pg_proc'), '-')
       || E'\n' || pg_get_functiondef(p.oid)
FROM pg_proc p
WHERE p.pronamespace = 'kv'::regnamespace
ORDER BY p.oid::regprocedure::text;
SELECT 'schema kv acl: ' || coalesce(nspacl::text, 'default') FROM pg_namespace WHERE nspname = 'kv';
