# A correlated subquery whose hash table the outer row fills, probed on the inner side of a nested loop: the table is built again for each outer
# row and kept across the loop's. On its own, and inside a scalar subquery.

setup
{
 CREATE TABLE nb_t (id int, x text, g int);
 INSERT INTO nb_t SELECT i, 'x' || i % 5, i % 4 FROM generate_series(1, 20) i;
 CREATE TABLE nb_c (id int, x text, g int);
 INSERT INTO nb_c SELECT i, 'x' || i % 3, i % 7 FROM generate_series(1, 20) i;
}
setup		{ ANALYZE nb_t; ANALYZE nb_c; }

teardown	{ DROP TABLE nb_t, nb_c; }

session s1
step scalar	{ SELECT (SELECT sum(v) FROM (SELECT (SELECT count(*) FROM nb_c c JOIN (SELECT s FROM nb_t t, generate_series(1, t.g) s WHERE t.id < 15) y ON y.s = c.id WHERE c.id <= k) v FROM (VALUES (25), (2), (0), (1), (5)) o(k)) w) AS n; }
step rows	{ SELECT k, (SELECT count(*) FROM nb_c c JOIN (SELECT s FROM nb_t t, generate_series(1, t.g) s WHERE t.id < 15) y ON y.s = c.id WHERE c.id <= k) AS n FROM (VALUES (25), (2), (0), (1), (5)) o(k); }
step outer	{ SELECT o.id, (SELECT sum(c.g) FROM nb_c c JOIN (SELECT s FROM nb_t t, generate_series(1, t.g) s WHERE t.id < 15) y ON y.s = c.id WHERE c.id <= o.g) AS n FROM nb_t o ORDER BY 1; }
step anti	{ SELECT k, (SELECT count(*) FROM (SELECT s FROM nb_t t, generate_series(1, t.g) s WHERE t.id < 15) y WHERE NOT EXISTS (SELECT FROM nb_c c WHERE c.id = y.s AND c.id <= k)) AS n FROM (VALUES (25), (2), (0), (1), (5)) o(k); }

permutation scalar rows outer anti
