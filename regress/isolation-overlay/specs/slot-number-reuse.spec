# A correlated subquery with an InitPlan of its own over a WITH query that sorts: what the WITH query's sort held is over before the subquery's
# pipelines take its place, and none of them reads or adds to it.

setup
{
 CREATE TABLE sr_o (id int, x text, n numeric(10,2), g int);
 INSERT INTO sr_o SELECT i, 'x' || i, i * 1.5, i % 3 FROM generate_series(1, 4) i;
 CREATE TABLE sr_t (id int, x text, n numeric(10,2), g int);
 INSERT INTO sr_t SELECT i, 'x' || i % 9, i * 1.5, i % 5 FROM generate_series(1, 20) i;
 CREATE TABLE sr_b (id int PRIMARY KEY, x text, n numeric(10,2), g int);
 INSERT INTO sr_b SELECT i, 'x' || i % 7, i * 2.5, i % 4 FROM generate_series(1, 300) i;
}
setup		{ ANALYZE sr_o; ANALYZE sr_t; ANALYZE sr_b; }

teardown	{ DROP TABLE sr_o, sr_t, sr_b; }

session s1
step nohash	{ SET enable_hashjoin = off; }
step join	{ WITH a AS MATERIALIZED (SELECT * FROM sr_t), b AS MATERIALIZED (SELECT id, g FROM sr_b WHERE EXISTS (SELECT FROM a WHERE a.id = sr_b.id)) SELECT id, (SELECT count(*) FROM (SELECT sr_o.id, sr_o.g WHERE EXISTS (SELECT) UNION SELECT q.id, b.g FROM sr_b q JOIN b ON b.id = q.id) s) AS c FROM sr_o ORDER BY 1; }
step arms	{ WITH a AS (SELECT t.id, b.x, b.n, t.g FROM sr_b t JOIN sr_t b ON t.id = b.id UNION SELECT 1, 'x5', o.n, t.g FROM sr_o o JOIN sr_t t ON o.g = t.g), b AS (SELECT FROM a) SELECT id, (SELECT count(*) FROM (SELECT id, x, n, (SELECT count(*)) FROM sr_t UNION (SELECT id, x, n, g FROM a ORDER BY 1, 2, 3, 4 LIMIT 3)) s WHERE s.id < sr_o.id) AS c FROM sr_o ORDER BY 1; }
step armsall	{ WITH a AS (SELECT t.id, b.x, b.n, t.g FROM sr_b t JOIN sr_t b ON t.id = b.id UNION SELECT 1, 'x5', o.n, t.g FROM sr_o o JOIN sr_t t ON o.g = t.g), b AS (SELECT FROM a) SELECT id, (SELECT count(*) FROM (SELECT id, x, n, (SELECT count(*)) FROM sr_t UNION SELECT id, x, n, g FROM a LIMIT 300) s WHERE s.id < sr_o.id) AS c FROM sr_o ORDER BY 1; }

permutation join arms armsall
permutation nohash join arms armsall
