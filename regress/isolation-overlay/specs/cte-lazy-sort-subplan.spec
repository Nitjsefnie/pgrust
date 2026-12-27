# A CTE over an outer join that sorts its inner side at the first outer row, a UNION ALL one part of which reads a correlated subquery that
# sorts too: the subquery runs for each row of that part, never before the first one.

setup
{
 CREATE TABLE cl_t (id int, x text);
 INSERT INTO cl_t SELECT i, 'x' || i % 5 FROM generate_series(1, 20) i;
 CREATE TABLE cl_e (id int, x text);
 INSERT INTO cl_e VALUES (50, 'x1');
}
setup		{ ANALYZE cl_t; ANALYZE cl_e; }

teardown	{ DROP TABLE cl_t, cl_e; }

session s1
setup		{ SET enable_material = off; SET enable_hashjoin = off; SET enable_nestloop = on; SET statement_timeout = '20s'; }
step cte	{ WITH w AS MATERIALIZED (SELECT a.id AS aid, b.id AS bid, b.x FROM cl_t a LEFT JOIN (SELECT r.id, r.x FROM cl_t r WHERE r.id IN (SELECT s.id FROM cl_t s WHERE s.x = r.x ORDER BY 1) UNION ALL SELECT id, x FROM cl_e) b ON b.x = a.x AND b.id <> a.id) SELECT count(*), count(bid), sum(bid), max(x) FROM w; }
step twice	{ WITH w AS MATERIALIZED (SELECT a.id AS aid, b.id AS bid, b.x FROM cl_t a LEFT JOIN (SELECT r.id, r.x FROM cl_t r WHERE r.id IN (SELECT s.id FROM cl_t s WHERE s.x = r.x ORDER BY 1) UNION ALL SELECT id, x FROM cl_e) b ON b.x = a.x AND b.id <> a.id) SELECT (SELECT count(*) FROM w), (SELECT max(bid) FROM w WHERE aid = 1); }
step rows	{ SELECT e.id, (WITH w AS MATERIALIZED (SELECT a.id AS aid, b.id AS bid FROM cl_t a LEFT JOIN (SELECT r.id, r.x FROM cl_t r WHERE r.id IN (SELECT s.id FROM cl_t s WHERE s.x = r.x ORDER BY 1) UNION ALL SELECT id, x FROM cl_e) b ON b.x = a.x AND b.id <> a.id) SELECT count(bid) || ':' || sum(bid) FROM w WHERE aid <> e.id) AS v FROM cl_t e WHERE e.id < 4 ORDER BY 1; }
step again	{ SELECT e.id, (SELECT count(bid) || ':' || sum(bid) || ':' || max(n) FROM (SELECT b.id AS bid, row_number() OVER () AS n FROM cl_t a LEFT JOIN (SELECT r.id, r.x FROM cl_t r WHERE r.id IN (SELECT s.id FROM cl_t s WHERE s.x = r.x ORDER BY 1) UNION ALL SELECT id, x FROM cl_e) b ON b.x = a.x AND b.id <> a.id + e.id OFFSET 0) q) AS v FROM cl_t e WHERE e.id < 4 ORDER BY 1; }
step window	{ SELECT count(*), max(n), sum(bid) FROM (SELECT b.id AS bid, row_number() OVER () AS n FROM cl_t a LEFT JOIN (SELECT r.id, r.x FROM cl_t r WHERE r.id IN (SELECT s.id FROM cl_t s WHERE s.x = r.x ORDER BY 1) UNION ALL SELECT id, x FROM cl_e) b ON b.x = a.x AND b.id <> a.id OFFSET 0) q; }

permutation cte
permutation twice
permutation rows
permutation again
permutation window
