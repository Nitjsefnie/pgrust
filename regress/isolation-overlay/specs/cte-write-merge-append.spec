# A WITH query that writes the rows of a partitioned table read in order writes all of them, however few its reader takes.

setup
{
 CREATE TABLE wma_p (id int, g int) PARTITION BY RANGE (id);
 CREATE TABLE wma_p1 PARTITION OF wma_p FOR VALUES FROM (MINVALUE) TO (5);
 CREATE TABLE wma_p2 PARTITION OF wma_p FOR VALUES FROM (5) TO (9);
 CREATE TABLE wma_p3 PARTITION OF wma_p DEFAULT;
 INSERT INTO wma_p SELECT i, i % 3 FROM generate_series(1, 14) i;
 CREATE INDEX ON wma_p (g, id);
 CREATE TABLE wma_l (id int);
}
teardown	{ DROP TABLE wma_p, wma_l; }

session s1
setup		{ SET enable_seqscan = off; BEGIN; }
step none	{ WITH d AS (INSERT INTO wma_l SELECT id FROM (SELECT id FROM wma_p ORDER BY g, id) a RETURNING id) SELECT id FROM d LIMIT 0; }
step one	{ WITH d AS (INSERT INTO wma_l SELECT id FROM (SELECT id FROM wma_p ORDER BY g, id) a RETURNING id) SELECT id FROM d LIMIT 1; }
step false	{ WITH d AS (INSERT INTO wma_l SELECT id FROM (SELECT id FROM wma_p ORDER BY g, id) a RETURNING id) SELECT id FROM d WHERE (SELECT false); }
step distinct	{ WITH d AS (INSERT INTO wma_l SELECT DISTINCT g FROM wma_p RETURNING id) SELECT id FROM d LIMIT 0; }
step nest	{ SET LOCAL enable_material = off; WITH d AS (INSERT INTO wma_l SELECT a.id FROM (SELECT g FROM wma_p WHERE id < 3 LIMIT 1) t, (SELECT id FROM wma_p ORDER BY g, id) a RETURNING id) SELECT id FROM d LIMIT 0; }
step anti	{ SET LOCAL enable_material = off; SET LOCAL enable_hashjoin = off; SET LOCAL enable_mergejoin = off; WITH d AS (INSERT INTO wma_l SELECT t.i FROM generate_series(1, 14) t(i) WHERE NOT EXISTS (SELECT FROM (SELECT g, id FROM wma_p ORDER BY g, id OFFSET 0) s WHERE s.id = t.i) RETURNING id) SELECT id FROM d LIMIT 0; }
step rows	{ SELECT count(*), sum(id) FROM wma_l; }
teardown	{ ROLLBACK; }

permutation none rows
permutation one rows
permutation false rows
permutation distinct rows
permutation nest rows
permutation anti rows
