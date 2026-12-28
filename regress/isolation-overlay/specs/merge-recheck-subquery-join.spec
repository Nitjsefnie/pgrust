# A row another transaction changed is judged again: a subquery that joins two tables is asked anew over the new version, in a
# MERGE's condition and action, in an UPDATE's, a DELETE's and a row lock's condition, also where it is a join inside an aggregate
# or an InitPlan's, over a partitioned table, and in a policy.

setup
{
 CREATE TABLE mrj_t (id int, g int, x text);
 INSERT INTO mrj_t SELECT i, i % 4, 'x' || i FROM generate_series(1, 6) i;
 CREATE TABLE mrj_m (id int, g int);
 INSERT INTO mrj_m SELECT i % 30, i % 4 FROM generate_series(1, 300) i;
 CREATE TABLE mrj_z (id int);
 INSERT INTO mrj_z SELECT i FROM generate_series(1, 60) i;
 CREATE TABLE mrj_p (id int, g int) PARTITION BY LIST (g);
 CREATE TABLE mrj_p1 PARTITION OF mrj_p FOR VALUES IN (0, 1);
 CREATE TABLE mrj_p2 PARTITION OF mrj_p FOR VALUES IN (2, 3);
 INSERT INTO mrj_p SELECT * FROM mrj_m;
 CREATE TABLE mrj_d (id int, open bool, x text);
 INSERT INTO mrj_d VALUES (1, false, 'a'), (2, true, 'b'), (99, false, 'c');
 CREATE ROLE regress_mrj;
 GRANT SELECT, UPDATE, DELETE ON mrj_d TO regress_mrj;
 GRANT SELECT ON mrj_m, mrj_z TO regress_mrj;
 ALTER TABLE mrj_d ENABLE ROW LEVEL SECURITY;
 CREATE POLICY p ON mrj_d USING (open OR NOT EXISTS (SELECT FROM mrj_m m, mrj_z z WHERE z.id = m.id AND m.id = mrj_d.id));
}
setup		{ ANALYZE mrj_t, mrj_m, mrj_z, mrj_p, mrj_d; }
teardown	{ DROP TABLE mrj_t, mrj_m, mrj_z, mrj_p, mrj_d; DROP ROLE regress_mrj; }

session s1
step b		{ BEGIN; }
step upd	{ UPDATE mrj_t SET g = g; }
step hide	{ UPDATE mrj_d SET open = false, x = 'hidden' WHERE id = 2; }
step c		{ COMMIT; }

session s2
step mrg	{ MERGE INTO mrj_t t USING mrj_z b ON b.id = t.id WHEN MATCHED AND EXISTS (SELECT FROM mrj_m m, mrj_z z WHERE z.id = m.id AND m.id = t.id) THEN UPDATE SET x = t.x || 'm' WHEN MATCHED THEN DELETE; }
step act	{ MERGE INTO mrj_t t USING mrj_z b ON b.id = t.id WHEN MATCHED THEN UPDATE SET x = (SELECT count(*) FROM mrj_m m, mrj_z z WHERE z.id = m.id AND m.id = t.id)::text; }
step init	{ MERGE INTO mrj_t t USING mrj_z b ON b.id = t.id WHEN MATCHED AND t.id < (SELECT count(*) FROM mrj_m m, mrj_z z WHERE z.id >= m.id AND z.id < 3) THEN UPDATE SET x = t.x || 'm' WHEN MATCHED THEN DELETE; }
step wupd	{ UPDATE mrj_t t SET x = t.x || 'u' WHERE EXISTS (SELECT FROM mrj_m m, mrj_z z WHERE z.id = m.id AND m.id = t.id AND m.g <> t.g + 9 OFFSET 0); }
step wset	{ UPDATE mrj_t t SET x = (SELECT count(*) FROM mrj_m m, mrj_z z WHERE z.id = m.id AND m.id = t.id); }
step wdel	{ DELETE FROM mrj_t t WHERE (SELECT count(*) FROM mrj_m m, mrj_z z WHERE z.id = m.id AND m.id = t.id) = 10; }
step lock	{ SELECT id FROM mrj_t t WHERE (SELECT count(*) FROM mrj_m m, mrj_z z WHERE z.id = m.id AND m.id = t.id) = 10 FOR UPDATE; }
step part	{ MERGE INTO mrj_t t USING mrj_z b ON b.id = t.id WHEN MATCHED AND EXISTS (SELECT FROM mrj_p m WHERE m.id = t.id) THEN UPDATE SET x = t.x || 'm' WHEN MATCHED THEN DELETE; }
step pact	{ MERGE INTO mrj_t t USING mrj_z b ON b.id = t.id WHEN MATCHED THEN UPDATE SET x = (SELECT count(*) FROM mrj_p m WHERE m.id = t.id)::text; }
step pcte	{ MERGE INTO mrj_t t USING mrj_z b ON b.id = t.id WHEN MATCHED AND EXISTS (WITH w AS MATERIALIZED (SELECT id FROM mrj_p WHERE id = t.id) SELECT FROM w OFFSET 9) THEN UPDATE SET x = t.x || 'm' WHEN MATCHED THEN DELETE; }
step keep	{ DELETE FROM mrj_t t WHERE t.g < 0 OR NOT EXISTS (SELECT FROM mrj_m m, mrj_z z WHERE z.id = m.id AND m.id = t.id); }
step first	{ UPDATE mrj_t t SET x = (SELECT m.id FROM mrj_m m, mrj_z z WHERE z.id = m.id AND m.id = t.id LIMIT 1); }
step role	{ SET ROLE regress_mrj; }
step see	{ SELECT * FROM mrj_d ORDER BY id FOR UPDATE; }
step del	{ DELETE FROM mrj_d; }
step left	{ RESET ROLE; SELECT * FROM mrj_d ORDER BY id; }
step rows	{ SELECT * FROM mrj_t ORDER BY id; }

permutation b upd mrg c rows
permutation b upd act c rows
permutation b upd init c rows
permutation b upd wupd c rows
permutation b upd wset c rows
permutation b upd wdel c rows
permutation b upd lock c rows
permutation b upd part c rows
permutation b upd pact c rows
permutation b upd pcte c rows
permutation b upd keep c rows
permutation b upd first c rows
permutation b hide role see c left
permutation b hide role del c left
