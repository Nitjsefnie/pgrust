# A WITH query that raises, or that a subquery reads anew for each row, while a hash table is made from it: the error is the statement's
# and the session goes on; and the WITH query's rows stay until the statement's end.

setup
{
 CREATE TABLE rb_t (id int, g int);
 INSERT INTO rb_t SELECT i, i % 4 FROM generate_series(1, 30) i;
 ANALYZE rb_t;
}
teardown	{ DROP TABLE rb_t; }

session s1
step sorted	{ WITH w AS MATERIALIZED (SELECT 10 / (id - 7) y, id, g FROM rb_t WHERE id < 9 ORDER BY g LIMIT 9) SELECT t.id FROM rb_t t JOIN w ON w.id = t.id; }
step after	{ SELECT count(*) FROM rb_t; }
step again	{ WITH a AS MATERIALIZED (SELECT 1 AS id), b(id) AS (SELECT g FROM rb_t INTERSECT SELECT g FROM rb_t) SELECT o.id, (SELECT sum(a.id) FROM a JOIN b ON a.id = b.id WHERE a.id > o.id - 3), (SELECT max(id) FROM b) FROM rb_t o WHERE o.id < 6 ORDER BY 1; }

permutation sorted after
permutation again
