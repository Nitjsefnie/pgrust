# An InitPlan that reads a partitioned table, inside a subquery the planner copies into every partition of the outer table:
# each run of it reads all the partitions. The value bounds a NOT IN, so a missing one lets every row through.

setup
{
 CREATE TABLE iu_p (id int, g int) PARTITION BY RANGE (id);
 CREATE TABLE iu_p1 PARTITION OF iu_p FOR VALUES FROM (0) TO (30);
 CREATE TABLE iu_p2 PARTITION OF iu_p FOR VALUES FROM (30) TO (101);
 INSERT INTO iu_p SELECT i, i % 5 FROM generate_series(1, 100) i;
 CREATE TABLE iu_cfg (id int, v int) PARTITION BY RANGE (id);
 CREATE TABLE iu_cfg1 PARTITION OF iu_cfg FOR VALUES FROM (0) TO (10);
 CREATE TABLE iu_cfg2 PARTITION OF iu_cfg FOR VALUES FROM (10) TO (20);
 CREATE TABLE iu_cfg3 PARTITION OF iu_cfg FOR VALUES FROM (20) TO (30);
 INSERT INTO iu_cfg VALUES (1, 50), (12, 40);
}
setup		{ ANALYZE iu_p; ANALYZE iu_cfg; }

teardown	{ DROP TABLE iu_p, iu_cfg; }

session s1
step pruned	{ SELECT count(*) FROM iu_p a WHERE a.g NOT IN (SELECT b.g FROM iu_p b WHERE b.id <= (SELECT v FROM iu_cfg WHERE id = (SELECT 1))); }
step middle	{ SELECT count(*) FROM iu_p a WHERE a.g NOT IN (SELECT b.g FROM iu_p b WHERE b.id <= (SELECT v FROM iu_cfg WHERE id = (SELECT 12))); }
step whole	{ SELECT count(*) FROM iu_p a WHERE a.g NOT IN (SELECT b.g FROM iu_p b WHERE b.id <= (SELECT max(v) FROM iu_cfg WHERE id <= (SELECT 12))); }
step grouped	{ SELECT count(*) FROM iu_p a WHERE a.g NOT IN (SELECT b.g FROM iu_p b WHERE b.id <= (SELECT sum(v) FROM (SELECT v FROM iu_cfg WHERE id >= (SELECT 1) GROUP BY v) x)); }
step alone	{ SELECT (SELECT v FROM iu_cfg WHERE id = (SELECT 1)) + (SELECT v FROM iu_cfg WHERE id = (SELECT 12)) AS sum; }

permutation pruned middle whole grouped alone
