-- Run in the UTF-8 database after encoding_writer.sql: none of the refused
-- writes from the SQL_ASCII database left anything behind, and the valid
-- UTF-8 bytes it wrote read back as the same character.
\set ON_ERROR_STOP on
DO $$
BEGIN
  ASSERT kv.get('enc:bad') IS NULL, 'a refused kv.set left a key behind';
  ASSERT kv.zcard('enc:z') = 0, 'a refused kv.zadd left a sorted set behind';
  ASSERT kv.get('enc:l') IS NULL, 'a refused kv.lock left a lock behind';
  ASSERT kv.get('enc:good') = 'é', 'valid UTF-8 written from SQL_ASCII reads back unchanged';
  ASSERT kv.del('enc:good');
  PERFORM kv.verify();
END $$;
SELECT 'encoding OK' AS result;
