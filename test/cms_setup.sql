-- Helper for cms_stress.sql: kv.cms_incrby that first creates a missing
-- sketch (50 x 4, which fits a 1024-byte block), since the stress run deletes and expires sketches under
-- load. Returns NULL when the sketch vanished again in between.
CREATE OR REPLACE FUNCTION public.kv_test_cms_incrby(k text, item text, n bigint) RETURNS bigint
LANGUAGE plpgsql AS $$
BEGIN
  RETURN kv.cms_incrby(k, item, n);
EXCEPTION WHEN undefined_object THEN
  BEGIN
    PERFORM kv.cms_initbydim(k, 50, 4);
  EXCEPTION WHEN duplicate_object THEN NULL;
  END;
  BEGIN
    RETURN kv.cms_incrby(k, item, n);
  EXCEPTION WHEN undefined_object THEN RETURN NULL;
  END;
END $$;
