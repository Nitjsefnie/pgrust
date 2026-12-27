# A set operation run again for each outer row, its left side empty for the first of them: its right side, a table of its own that no outer
# row changes, is read by the first run that needs it.

setup
{
 CREATE TABLE ke_t (id int, g int);
 INSERT INTO ke_t SELECT i, i % 5 FROM generate_series(1, 60) i;
 CREATE TABLE ke_p (id int, g int) PARTITION BY RANGE (id);
 CREATE TABLE ke_p1 PARTITION OF ke_p FOR VALUES FROM (0) TO (20);
 CREATE TABLE ke_p2 PARTITION OF ke_p FOR VALUES FROM (20) TO (100);
 INSERT INTO ke_p SELECT * FROM ke_t;
 CREATE TABLE ke_o (n int, k int);
 INSERT INTO ke_o VALUES (1, 0), (2, 25), (3, 0), (4, 4);
 CREATE ROLE regress_ke_reader;
 GRANT SELECT ON ke_t, ke_p, ke_o TO regress_ke_reader;
 ALTER TABLE ke_o ENABLE ROW LEVEL SECURITY;
 CREATE POLICY p ON ke_o USING (NOT EXISTS (SELECT id FROM ke_t WHERE id < k INTERSECT SELECT t.id FROM ke_t t JOIN ke_p b ON b.id = t.id WHERE b.id <= (SELECT 5)));
}
setup		{ ANALYZE ke_t; ANALYZE ke_p; ANALYZE ke_o; }

teardown	{ DROP TABLE ke_p, ke_t, ke_o; DROP ROLE regress_ke_reader; }

session s1
step join	{ SELECT n, (SELECT count(*) FROM (SELECT id FROM ke_t WHERE id < k INTERSECT SELECT t.id FROM ke_t t JOIN ke_p b ON b.id = t.id WHERE b.id <= (SELECT 5)) s) AS c FROM ke_o ORDER BY 1; }
step in		{ SELECT n, (SELECT count(*) FROM (SELECT id FROM ke_t WHERE id < k INTERSECT SELECT id FROM ke_t WHERE g IN (SELECT g FROM ke_p WHERE id <= (SELECT 2))) s) AS c FROM ke_o ORDER BY 1; }
step distinct	{ SELECT n, (SELECT count(*) FROM (SELECT id FROM ke_t WHERE id < k INTERSECT SELECT DISTINCT id FROM ke_p WHERE id <= (SELECT 5)) s) AS c FROM ke_o ORDER BY 1; }
step nested	{ SELECT n, (SELECT count(*) FROM (SELECT id FROM ke_t WHERE id < k EXCEPT (SELECT id FROM ke_t WHERE id < k - 3 INTERSECT SELECT t.id FROM ke_t t JOIN ke_p b ON b.id = t.id WHERE b.id <= (SELECT 5))) s) AS c FROM ke_o ORDER BY 1; }
step recursive	{ WITH RECURSIVE c(i, z) AS (SELECT 0, 0 UNION ALL SELECT i + 1, (SELECT count(*)::int FROM (SELECT id FROM ke_t WHERE id <= c.i * 3 INTERSECT SELECT t.id FROM ke_t t JOIN ke_p b ON b.id = t.id WHERE b.id <= (SELECT 5)) s) FROM c WHERE i < 5) SELECT * FROM c ORDER BY 1; }
step sorted	{ SET enable_hashagg = off; SELECT n, (SELECT count(*) FROM (SELECT id FROM ke_t WHERE id < k EXCEPT SELECT id FROM ke_p WHERE id <= (SELECT 5)) s) AS c FROM ke_o ORDER BY 1; RESET enable_hashagg; }
step cte	{ SET enable_hashjoin = off; SELECT n, (WITH c AS MATERIALIZED (SELECT id FROM ke_t WHERE id <= k INTERSECT SELECT id FROM ke_p WHERE id <= (SELECT 9)) SELECT count(*) FROM c x JOIN c y ON x.id = y.id) AS c FROM ke_o ORDER BY 1; RESET enable_hashjoin; }
step policy	{ SET ROLE regress_ke_reader; SELECT n, k FROM ke_o ORDER BY 1; RESET ROLE; }

permutation join in distinct nested recursive sorted cte policy
