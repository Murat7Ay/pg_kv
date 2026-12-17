-- Run on the 0.1.0 server before the upgrade (test/upgrade.sh).
\set ON_ERROR_STOP on
CREATE EXTENSION pg_kv;
DO $$ BEGIN
  ASSERT (SELECT extversion FROM pg_extension WHERE extname = 'pg_kv') = '0.1.0';
END $$;
-- An application role with the documented access: USAGE on schema kv.
CREATE ROLE kv_app LOGIN;
GRANT USAGE ON SCHEMA kv TO kv_app;
-- A wrapper over an unchanged function survives the update.
CREATE FUNCTION public.app_get(k text) RETURNS text LANGUAGE sql AS 'SELECT kv.get(k)';
SELECT kv.set('before-upgrade', 'gone after the restart');
SELECT kv.zadd('lb', 'a', 1);
CREATE DATABASE kv_withview;
CREATE DATABASE kv_plain;
\c kv_withview
CREATE EXTENSION pg_kv;
-- A view over kv.stats() blocks the update until it is dropped.
CREATE VIEW kv_entries AS SELECT entries, capacity FROM kv.stats();
\c kv_plain
CREATE EXTENSION pg_kv;
SELECT 'upgrade_before OK' AS result;
