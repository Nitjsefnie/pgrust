# A row lock or a write that waited: the row it reads again is joined to a hashed subquery whose constant or parameter column is kept by its address, or by
# its bytes where the stored row is read back.

setup
{
 CREATE TABLE bc_t (id int PRIMARY KEY, g int, x text);
 INSERT INTO bc_t SELECT i, 1, 'x' || i FROM generate_series(1, 200) i;
 CREATE TABLE bc_z (id int, g int);
 INSERT INTO bc_z SELECT i, i % 3 FROM generate_series(1, 90) i;
 ANALYZE bc_t, bc_z;
}
teardown	{ DROP TABLE bc_t, bc_z; }

session s1
step hold	{ BEGIN; UPDATE bc_t SET g = 2; }
step let	{ COMMIT; }
session s2
setup		{ SET enable_mergejoin = off; SET enable_nestloop = off; }
step lock	{ SELECT t.id, q.x, q.n, q.l FROM bc_t t, (SELECT id, 'd' x, 1.25 n, CASE WHEN g = 1 THEN 'one' ELSE 'other' END l FROM bc_z WHERE id < 5 LIMIT 30) q WHERE q.id = t.id FOR UPDATE OF t; }
step write	{ UPDATE bc_t t SET x = q.x FROM (SELECT id, 'd' x FROM bc_z LIMIT 30) q WHERE q.id = t.id; }
step rows	{ SELECT x, g, count(*) FROM bc_t WHERE x = 'd' GROUP BY 1, 2; }

permutation hold lock let
permutation hold write let rows
