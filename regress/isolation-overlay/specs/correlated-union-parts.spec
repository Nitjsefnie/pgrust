# A correlated subquery over a union whose first or last arm is a partitioned table, a union of its own: every part of it runs again with the
# outer row. On its own and inside a scalar subquery, with a join as the other arm.

setup
{
 CREATE TABLE up_t (id int, x text, g int);
 INSERT INTO up_t SELECT i, 'x' || i % 5, i % 9 FROM generate_series(1, 20) i;
 CREATE TABLE up_p (id int, x text, g int) PARTITION BY RANGE (id);
 CREATE TABLE up_p1 PARTITION OF up_p FOR VALUES FROM (0) TO (4);
 CREATE TABLE up_p2 PARTITION OF up_p FOR VALUES FROM (4) TO (8);
 CREATE TABLE up_p3 PARTITION OF up_p FOR VALUES FROM (8) TO (99);
 INSERT INTO up_p SELECT i, 'y' || i % 3, i % 6 FROM generate_series(1, 12) i;
}
setup		{ ANALYZE up_t; ANALYZE up_p; }

teardown	{ DROP TABLE up_t, up_p; }

session s1
step last	{ SELECT (SELECT sum(id) FROM up_t o WHERE g NOT IN (SELECT g FROM (SELECT 1, 'z', a.g FROM up_t a JOIN up_t b ON a.id = b.id WHERE a.id < 3 UNION SELECT id, x, g FROM up_p WHERE o.id > up_p.id) u(id, x, g))) AS n; }
step first	{ SELECT (SELECT sum(id) FROM up_t o WHERE g NOT IN (SELECT g FROM (SELECT id, x, g FROM up_p WHERE o.id > up_p.id UNION SELECT 1, 'z', a.g FROM up_t a JOIN up_t b ON a.id = b.id WHERE a.id < 3) u)) AS n; }
step both	{ SELECT (SELECT sum(id) FROM up_t o WHERE g IN (SELECT g FROM (SELECT id, x, g FROM up_p WHERE o.id > up_p.id UNION SELECT id + 1, x, g + 1 FROM up_p WHERE o.id < up_p.id) u)) AS n; }
step rows	{ SELECT o.id, (SELECT count(g) FROM (SELECT g FROM up_p WHERE o.id > up_p.id UNION SELECT a.g FROM up_t a JOIN up_t b ON a.id = b.id WHERE a.id < 3) u) AS n FROM up_t o WHERE o.id < 13 ORDER BY 1; }
step shared	{ SELECT (SELECT sum(id) FROM up_t o WHERE g NOT IN (SELECT g FROM (SELECT 1, 'z', a.g FROM up_p a JOIN up_t b ON a.id = b.id WHERE a.id < 3 UNION SELECT id, x, g FROM up_p WHERE o.x >= o.x) u(id, x, g))) AS n; }

permutation last first both rows shared
