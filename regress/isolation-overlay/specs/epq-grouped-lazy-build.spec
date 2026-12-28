# A write or a row lock over a hash join whose outer side is a finished group, sort or limit and whose hashed side is the target
# behind a function: it waits for another session's update of the rows, and checks each again with the build run when the
# subquery's stored row reaches the join. Then an upsert into a partitioned table whose policy holds a subquery.

setup
{
 CREATE TABLE egl_t (id int PRIMARY KEY, g int);
 INSERT INTO egl_t SELECT i, 0 FROM generate_series(1, 12) i;
 CREATE TABLE egl_m (id int);
 INSERT INTO egl_m SELECT generate_series(1, 20);
 CREATE FUNCTION egl_even(a int) RETURNS bool LANGUAGE plpgsql STABLE AS 'BEGIN RETURN a % 2 = 0; END';
 CREATE FUNCTION egl_six(a int) RETURNS bool LANGUAGE plpgsql STABLE AS 'BEGIN RETURN a = 6; END';
 CREATE TABLE egl_p (id int PRIMARY KEY, x text) PARTITION BY RANGE (id);
 CREATE TABLE egl_p1 PARTITION OF egl_p FOR VALUES FROM (1) TO (5);
 CREATE TABLE egl_p2 PARTITION OF egl_p FOR VALUES FROM (5) TO (100);
 INSERT INTO egl_p SELECT i, 'a' FROM generate_series(1, 8) i;
 ALTER TABLE egl_p ENABLE ROW LEVEL SECURITY;
 CREATE POLICY egl_pol ON egl_p USING (EXISTS (SELECT FROM egl_m WHERE egl_m.id = egl_p.id));
 CREATE ROLE regress_egl;
 GRANT ALL ON egl_p, egl_m TO regress_egl;
}
setup		{ ANALYZE egl_t, egl_m, egl_p; }
teardown	{ DROP TABLE egl_t, egl_p, egl_m; DROP FUNCTION egl_even, egl_six; DROP ROLE regress_egl; }

session s1
step b1		{ BEGIN; }
step all1	{ UPDATE egl_t SET g = 1; }
step one1	{ UPDATE egl_t SET g = 1 WHERE id = 6; }
step c1		{ COMMIT; }

session s2
step del	{ DELETE FROM egl_t WHERE egl_even(id) AND id IN (SELECT id FROM egl_m GROUP BY id); }
step ret	{ DELETE FROM egl_t t USING (SELECT id FROM egl_m ORDER BY id OFFSET 0) q WHERE egl_even(t.id) AND q.id = t.id RETURNING t.id, t.g; }
step upd	{ UPDATE egl_t t SET g = t.g + q.n + 10 FROM (SELECT id, count(*) n FROM egl_m GROUP BY id) q WHERE egl_even(t.id) AND q.id = t.id; }
step lim	{ UPDATE egl_t t SET g = t.g + 5 FROM (SELECT id FROM egl_m LIMIT 20) q WHERE egl_even(t.id) AND q.id = t.id; }
step mrg	{ MERGE INTO egl_t t USING (SELECT id FROM egl_m GROUP BY id) q ON q.id = t.id AND egl_even(t.id) WHEN MATCHED THEN UPDATE SET g = t.g + 7; }
step lock	{ SELECT t.id, t.g FROM egl_t t WHERE egl_six(id) AND id IN (SELECT id FROM egl_m GROUP BY id) FOR UPDATE; }
step rows	{ SELECT id, g FROM egl_t ORDER BY id; }

session s3
step role	{ SET ROLE regress_egl; }
step ups	{ INSERT INTO egl_p SELECT i, 'n' FROM generate_series(1, 10) i ON CONFLICT (id) DO UPDATE SET x = egl_p.x || excluded.x || 'c'; }
step new	{ INSERT INTO egl_p VALUES (12, 'n'), (3, 'n') ON CONFLICT (id) DO UPDATE SET x = excluded.x || 'f' RETURNING id, x; }
step left	{ SELECT id, x FROM egl_p ORDER BY id; }
step back	{ RESET ROLE; }

permutation b1 all1 del c1 rows
permutation b1 one1 del c1 rows
permutation b1 all1 ret c1 rows
permutation b1 all1 upd c1 rows
permutation b1 all1 lim c1 rows
permutation b1 all1 mrg c1 rows
permutation b1 all1 lock c1
permutation role ups new left back
