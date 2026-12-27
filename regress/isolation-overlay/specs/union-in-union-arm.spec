# A UNION ALL one part of which is a partitioned table (a union of its own), its rows filtered by a correlated subquery, joined to every row
# of another table: the inner union's rows reach the outer one, once.

setup
{
 CREATE TABLE uu_o (id int);
 INSERT INTO uu_o VALUES (1), (2), (3);
 CREATE TABLE uu_e (id int);
 CREATE TABLE uu_f (id int);
 INSERT INTO uu_f VALUES (100), (101);
 CREATE TABLE uu_p (id int, g int) PARTITION BY RANGE (id);
 CREATE TABLE uu_p1 PARTITION OF uu_p FOR VALUES FROM (0) TO (10);
 CREATE TABLE uu_p2 PARTITION OF uu_p FOR VALUES FROM (10) TO (20);
 INSERT INTO uu_p SELECT i, i % 4 FROM generate_series(8, 11) i;
}
setup		{ ANALYZE uu_o; ANALYZE uu_e; ANALYZE uu_f; ANALYZE uu_p; }

teardown	{ DROP TABLE uu_o, uu_e, uu_f, uu_p; }

session s1
setup		{ SET enable_material = off; SET statement_timeout = '20s'; }
step empty	{ SELECT o.id, u.id AS u FROM uu_o o LEFT JOIN (SELECT id FROM uu_e UNION ALL SELECT p.id FROM uu_p p WHERE p.g <> (SELECT p.id)) u ON true ORDER BY 1, 2; }
step filled	{ SELECT o.id, count(u.id), sum(u.id) FROM uu_o o LEFT JOIN (SELECT id FROM uu_f UNION ALL SELECT p.id FROM uu_p p WHERE p.g <> (SELECT p.id)) u ON true GROUP BY 1 ORDER BY 1; }
step last	{ SELECT o.id, count(u.id), sum(u.id) FROM uu_o o LEFT JOIN (SELECT p.id FROM uu_p p WHERE p.g <> (SELECT p.id) UNION ALL SELECT id FROM uu_f) u ON true GROUP BY 1 ORDER BY 1; }
step middle	{ SELECT o.id, count(u.id), sum(u.id) FROM uu_o o LEFT JOIN (SELECT id FROM uu_f UNION ALL SELECT p.id FROM uu_p p WHERE p.g <> (SELECT max(f.id) FROM uu_f f WHERE f.id > p.id) UNION ALL SELECT id FROM uu_f) u ON true GROUP BY 1 ORDER BY 1; }
step exists	{ SET enable_hashjoin = off; SET enable_mergejoin = off; SELECT o.id FROM uu_o o WHERE EXISTS (SELECT FROM (SELECT id FROM uu_e UNION ALL SELECT p.id FROM uu_p p WHERE p.id = (SELECT q.id FROM uu_p q WHERE q.g = p.g ORDER BY q.id LIMIT 1)) u WHERE u.id <> o.id) ORDER BY 1; }

permutation empty filled last middle exists
