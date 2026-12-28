# A WITH query that raises while a hash table is made from it: the error is the statement's and the session goes on.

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

permutation sorted after
