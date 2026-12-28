# A write whose hash table is built from a hash right semi join: the join's rows carry the columns of both sides, the write's key among them.
# A row another transaction changed meanwhile is checked again with both of the join's rows.

setup
{
 CREATE TABLE rsb_t (id int, g int, x text);
 INSERT INTO rsb_t SELECT i, i % 4, 'x' || i FROM generate_series(1, 12) i;
 CREATE TABLE rsb_o (id int, g int);
 INSERT INTO rsb_o SELECT i, i % 3 FROM generate_series(1, 4) i;
 CREATE TABLE rsb_z (id int, g int) PARTITION BY LIST (g);
 CREATE TABLE rsb_z1 PARTITION OF rsb_z FOR VALUES IN (0, 1);
 CREATE TABLE rsb_z2 PARTITION OF rsb_z DEFAULT;
 INSERT INTO rsb_z SELECT i, i % 4 FROM generate_series(1, 16) i;
 CREATE TABLE rsb_l (id int);
 ANALYZE rsb_t, rsb_o, rsb_z;
}
teardown	{ DROP TABLE rsb_t, rsb_o, rsb_z, rsb_l; }

session s1
setup		{ SET enable_nestloop = off; SET enable_mergejoin = off; }
step plan	{ EXPLAIN (COSTS OFF) DELETE FROM rsb_t t WHERE t.id IN (SELECT id FROM rsb_o o WHERE EXISTS (SELECT FROM rsb_z z WHERE z.id = o.id)); }
step b1		{ BEGIN; }
step del	{ DELETE FROM rsb_t t WHERE t.id IN (SELECT id FROM rsb_o o WHERE EXISTS (SELECT FROM rsb_z z WHERE z.id = o.id)); }
step upd	{ UPDATE rsb_t t SET x = 'new' WHERE t.id IN (SELECT id FROM rsb_o o WHERE EXISTS (SELECT FROM rsb_z z WHERE z.id = o.id)); }
step cte	{ WITH d AS (DELETE FROM rsb_t t WHERE t.id IN (SELECT id FROM rsb_o o WHERE EXISTS (SELECT FROM rsb_z z WHERE z.id = o.id)) RETURNING t.id) SELECT count(*) FROM d; }
step ins	{ INSERT INTO rsb_l SELECT t.id FROM rsb_t t WHERE t.id IN (SELECT id FROM rsb_o o WHERE EXISTS (SELECT FROM rsb_z z WHERE z.id = o.id)); }
step beside	{ WITH l AS (INSERT INTO rsb_l VALUES (0)) SELECT id FROM rsb_t t WHERE t.id IN (SELECT id FROM rsb_o o WHERE EXISTS (SELECT FROM rsb_z z WHERE z.id = o.id)) ORDER BY id; }
step rows	{ SELECT id, x FROM rsb_t ORDER BY id; }
step log	{ SELECT id FROM rsb_l ORDER BY id; }
step r1		{ ROLLBACK; }

session s2
step b2		{ BEGIN; }
step x		{ UPDATE rsb_t SET x = x || '+' WHERE id = 2; }
step key	{ UPDATE rsb_t SET id = 3 WHERE id = 2; }
step away	{ UPDATE rsb_t SET id = 12 WHERE id = 2; }
step c2		{ COMMIT; }

permutation plan b1 del rows r1
permutation b1 upd rows r1
permutation b1 cte rows r1
permutation b1 ins log r1
permutation b1 beside log r1
permutation b2 x b1 del c2 rows r1
permutation b2 x b1 upd c2 rows r1
permutation b2 key b1 del c2 rows r1
permutation b2 away b1 del c2 rows r1
