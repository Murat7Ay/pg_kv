-- 32 clients add random items of 1..3000 to one Cuckoo filter (add-if-absent),
-- and each client adds and deletes its own item d<client_id> in between.
-- Every c-item is drawn many times over, so afterwards every one must test
-- present (a lost slot write would be a false negative), the item count must
-- match (a lost header update), and no d-item may be left (a lost delete).
\set a random(1, 3000)
\set b random(1, 3000)
SELECT kv.cf_addnx('cc-f', 'c' || :a);
SELECT kv.cf_add('cc-f', 'd' || :client_id);
SELECT kv.cf_addnx('cc-f', 'c' || :b);
SELECT kv.cf_del('cc-f', 'd' || :client_id);
