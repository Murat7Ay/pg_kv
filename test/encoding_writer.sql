-- Run in a SQL_ASCII database: its text may hold any bytes. pg_kv's cache is
-- shared with the UTF-8 databases, so text that is not valid UTF-8 must be
-- refused on the way in (pgrx rejects it while decoding the argument, before
-- any pg_kv code runs, with SQLSTATE XX000) and nothing may be stored.
\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_kv;
DO $$
DECLARE bad text := convert_from('\xff41'::bytea, 'SQL_ASCII');
BEGIN
  BEGIN PERFORM kv.set('enc:bad', bad);           RAISE EXCEPTION 'kv.set stored non-UTF-8 text';
  EXCEPTION WHEN internal_error THEN NULL; END;
  BEGIN PERFORM kv.set_nx('enc:bad', bad);        RAISE EXCEPTION 'kv.set_nx stored non-UTF-8 text';
  EXCEPTION WHEN internal_error THEN NULL; END;
  BEGIN PERFORM kv.set(bad, 'v');                 RAISE EXCEPTION 'kv.set accepted a non-UTF-8 key';
  EXCEPTION WHEN internal_error THEN NULL; END;
  BEGIN PERFORM kv.zadd('enc:z', bad, 1);         RAISE EXCEPTION 'kv.zadd stored a non-UTF-8 member';
  EXCEPTION WHEN internal_error THEN NULL; END;
  BEGIN PERFORM kv.lock('enc:l', bad, '1 minute'); RAISE EXCEPTION 'kv.lock stored a non-UTF-8 token';
  EXCEPTION WHEN internal_error THEN NULL; END;
END $$;
-- Valid UTF-8 bytes are stored as they are.
SELECT kv.set('enc:good', convert_from('\xc3a9'::bytea, 'SQL_ASCII'));
