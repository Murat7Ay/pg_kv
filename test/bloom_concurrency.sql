-- 32 clients add random items of 1..5000 to one filter. Every item is drawn
-- many times over, so afterwards every one of them must test present: a lost
-- bit update would be a false negative.
\set a random(1, 5000)
SELECT kv.bf_add('bc-f', 'c' || :a);
