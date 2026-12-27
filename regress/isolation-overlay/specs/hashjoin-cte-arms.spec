# A hash join whose build reads a CTE that is a union, the CTE read again by the other arm of the statement: the join's
# build waits for its first outer row, and the union's arms run at the CTE's first reader, once.

setup
{
 CREATE TABLE ca_r (a int);
 INSERT INTO ca_r SELECT generate_series(1, 100);
 CREATE TABLE ca_t (a int, b int);
 INSERT INTO ca_t SELECT i % 5, i % 3 FROM generate_series(1, 20) i;
}
setup		{ ANALYZE ca_r; ANALYZE ca_t; }

teardown	{ DROP TABLE ca_r, ca_t; }

session s1
step distinct	{ WITH c AS (SELECT 1 a UNION SELECT 2) SELECT * FROM (SELECT c.a FROM c JOIN ca_r r ON r.a = c.a UNION ALL SELECT a FROM c) x ORDER BY 1; }
step last	{ WITH c AS (SELECT 1 a UNION SELECT 2) SELECT * FROM (SELECT a FROM c UNION ALL SELECT c.a FROM c JOIN ca_r r ON r.a = c.a) x ORDER BY 1; }
step three	{ WITH c AS (SELECT a FROM ca_t WHERE a < 2 UNION SELECT b FROM ca_t UNION SELECT 7) SELECT * FROM (SELECT c.a FROM c JOIN ca_r r ON r.a = c.a UNION ALL SELECT a FROM c) x ORDER BY 1; }
step fed	{ WITH c AS (SELECT a FROM (SELECT a, count(*) FROM ca_t GROUP BY a) g UNION SELECT b FROM ca_t) SELECT * FROM (SELECT c.a FROM c JOIN ca_r r ON r.a = c.a UNION ALL SELECT a FROM c) x ORDER BY 1; }
# without an ORDER BY the first arm hands its rows on before the join's build has read the CTE's table
step streamed	{ WITH c AS (SELECT 1 a UNION SELECT 2) SELECT a FROM c UNION ALL SELECT c.a FROM c JOIN ca_r r ON r.a = c.a; }

permutation distinct last three fed streamed
