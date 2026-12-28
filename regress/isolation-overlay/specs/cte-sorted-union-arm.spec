# A WITH query that ends in a sort or a DISTINCT keeps its rows for an arm of a union that is read again for each outer row.

setup
{
 CREATE TABLE cu_t (id int, g int);
 INSERT INTO cu_t SELECT i, i % 3 FROM generate_series(1, 5) i;
}
setup		{ ANALYZE cu_t; }

teardown	{ DROP TABLE cu_t; }

session s1
setup		{ SET statement_timeout = '20s'; }
step distinct	{ SELECT o.k, q.* FROM (VALUES (1), (2)) o(k), LATERAL (WITH w AS MATERIALIZED (SELECT DISTINCT id FROM cu_t) SELECT * FROM w UNION ALL SELECT o.k + 10) q ORDER BY 1, 2; }
step sorted	{ SELECT o.k, q.* FROM (VALUES (1), (2)) o(k), LATERAL (WITH w AS MATERIALIZED (SELECT id FROM cu_t ORDER BY g, id) SELECT * FROM w UNION ALL SELECT o.k + 10) q ORDER BY 1, 2; }
step twice	{ SELECT o.k, q.* FROM (VALUES (1), (2)) o(k), LATERAL (WITH w AS (SELECT DISTINCT id FROM cu_t) SELECT * FROM w UNION ALL SELECT id + 10 FROM w WHERE id > o.k) q ORDER BY 1, 2; }
step above	{ WITH w AS MATERIALIZED (SELECT DISTINCT id FROM cu_t) SELECT o.k, q.* FROM (VALUES (1), (2)) o(k), LATERAL (SELECT * FROM w UNION ALL SELECT o.k + 10) q ORDER BY 1, 2; }
step exists	{ SELECT o.k, EXISTS (WITH w AS MATERIALIZED (SELECT DISTINCT id FROM cu_t WHERE id > 2) SELECT * FROM w WHERE id < 9 UNION ALL SELECT 1 WHERE o.k = 2) FROM (VALUES (1), (2)) o(k); }

permutation distinct
permutation sorted
permutation twice
permutation above
permutation exists
