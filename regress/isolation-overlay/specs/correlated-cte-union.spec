# A CTE inside a correlated subquery, the union of a table and a grouping whose sums can overflow: both arms fill one table, which is made
# once and read for every outer row that needs it. The first outer row's side of the set operation is empty, so the CTE waits for the second.

setup
{
 CREATE TABLE cu_t (id int, x text, n numeric, g int);
 INSERT INTO cu_t SELECT i, 'x' || i % 5, i * 1.5, i % 4 FROM generate_series(1, 20) i;
 CREATE TABLE cu_r (id int, x text, n numeric, g int);
 INSERT INTO cu_r SELECT i, 'x' || i % 3, i, i % 7 FROM generate_series(4, 20) i;
}
setup		{ ANALYZE cu_t; ANALYZE cu_r; }

teardown	{ DROP TABLE cu_t, cu_r; }

session s1
step except	{ SELECT k, (SELECT count(*) FROM (SELECT id, x, n, g FROM cu_t WHERE id < o.k EXCEPT ALL (WITH w AS MATERIALIZED (SELECT id, x, n, g FROM cu_r UNION SELECT g, max(x), sum(n), count(*)::int FROM cu_t GROUP BY g) SELECT id, x, n, g FROM w WHERE id <= o.k + 3)) s) AS n FROM (VALUES (0), (12), (0), (25)) o(k); }
step exists	{ SELECT k, EXISTS (SELECT id, x, n, g FROM cu_t WHERE id < o.k EXCEPT ALL (WITH w AS MATERIALIZED (SELECT id, x, n, g FROM cu_r UNION SELECT g, max(x), sum(n), count(*)::int FROM cu_t GROUP BY g) SELECT id, x, n, g FROM w WHERE id <= o.k + 3)) AS e FROM (VALUES (0), (12)) o(k); }
step distinct	{ SELECT k FROM (VALUES (0), (12)) o(k) WHERE EXISTS (SELECT id, x, n, g FROM cu_t WHERE id < o.k EXCEPT ALL (WITH w AS MATERIALIZED ((SELECT DISTINCT id, x, n, g FROM cu_r WHERE id > 15) UNION (SELECT abs(g) % 30 + 1, max(x), sum(n), count(*)::int FROM cu_t WHERE g = 3 AND 100 / id > 8 GROUP BY g)) SELECT id, x, n, g FROM w WHERE id <= o.k + 3)); }
step sum	{ SELECT k, (WITH w AS MATERIALIZED (SELECT id, x, n, g FROM cu_r UNION SELECT g, max(x), sum(n), count(*)::int FROM cu_t GROUP BY g) SELECT sum(id) FROM w WHERE id <= o.k + 3) AS n FROM (VALUES (0), (12), (0)) o(k); }

permutation except exists distinct sum
