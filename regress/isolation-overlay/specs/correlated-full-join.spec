# A FULL or RIGHT join that no outer row changes, under a join, a filter or a set operation that one does: each run of the correlated subquery
# reads its joined rows and its unmatched ones.

setup
{
 CREATE TABLE fj_a (id int, x text, g int);
 INSERT INTO fj_a SELECT i, 'x' || i % 5, i % 3 FROM generate_series(1, 24, 2) i;
 CREATE TABLE fj_b (id int, x text, g int);
 INSERT INTO fj_b SELECT i, 'x' || i % 4, i % 4 FROM generate_series(1, 30, 3) i;
 CREATE TABLE fj_c (id int, g int);
 INSERT INTO fj_c SELECT i, i % 5 FROM generate_series(1, 26) i;
 CREATE TABLE fj_o (n int, k int);
 INSERT INTO fj_o VALUES (1, 25), (2, 24), (3, 0), (4, 23), (5, 5);
}
setup		{ ANALYZE fj_a; ANALYZE fj_b; ANALYZE fj_c; ANALYZE fj_o; }

teardown	{ DROP TABLE fj_a, fj_b, fj_c, fj_o; }

session s1
step nomerge	{ SET enable_mergejoin = off; SET enable_nestloop = off; }
step join	{ SELECT n, (SELECT count(*) FROM fj_c c JOIN (SELECT coalesce(a.id, b.id) AS i FROM fj_a a FULL JOIN fj_b b ON a.id = b.id) y ON y.i = c.id WHERE c.id <= k) AS c FROM fj_o ORDER BY 1; }
step right	{ SELECT n, (SELECT count(y.x) FROM fj_c c JOIN (SELECT b.id AS i, a.x FROM fj_a a RIGHT JOIN fj_b b ON a.id = b.id OFFSET 0) y ON y.i = c.id WHERE c.id <= k) AS c FROM fj_o ORDER BY 1; }
step filter	{ SELECT n, (SELECT count(*) FROM fj_a a FULL JOIN fj_b b ON a.id = b.id WHERE coalesce(a.id, b.id) < k) AS c, (SELECT count(*) FROM fj_a a RIGHT JOIN fj_b b ON a.id = b.id WHERE b.id < k) AS r FROM fj_o ORDER BY 1; }
step grouped	{ SELECT n, (SELECT string_agg(q.g || ':' || q.c, ',' ORDER BY q.g) FROM (SELECT c.g, count(*) AS c FROM fj_c c JOIN (SELECT coalesce(a.id, b.id) AS i FROM fj_a a FULL JOIN fj_b b ON a.id = b.id) y ON y.i = c.id WHERE c.id <= k GROUP BY 1) q) AS s FROM fj_o ORDER BY 1; }
step sorted	{ SELECT n, (SELECT y.i FROM fj_c c JOIN (SELECT coalesce(a.id, b.id) AS i FROM fj_a a FULL JOIN fj_b b ON a.id = b.id) y ON y.i = c.id WHERE c.id <= k ORDER BY 1 DESC LIMIT 1) AS top FROM fj_o ORDER BY 1; }
step setop	{ SELECT n, (SELECT count(*) FROM (SELECT id FROM fj_c WHERE id <= k EXCEPT SELECT coalesce(a.id, b.id) FROM fj_a a FULL JOIN fj_b b ON a.id = b.id) q) AS c FROM fj_o ORDER BY 1; }
step init	{ SELECT (SELECT sum(c) FROM (SELECT (SELECT count(*) FROM fj_c c JOIN (SELECT coalesce(a.id, b.id) AS i FROM fj_a a FULL JOIN fj_b b ON a.id = b.id) y ON y.i = c.id WHERE c.id <= k) AS c FROM fj_o) s) AS c; }

permutation join right filter grouped sorted setop init
permutation nomerge join right filter grouped sorted setop init
