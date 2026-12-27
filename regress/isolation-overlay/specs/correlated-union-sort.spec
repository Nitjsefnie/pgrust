# A correlated subquery that sorts the rows of a partitioned table or of a UNION ALL runs again for each outer row: every arm fills one record,
# at every run.

setup
{
 CREATE TABLE cu_o (id int, x text, g int);
 INSERT INTO cu_o SELECT i, 'x' || i % 5, i % 3 FROM generate_series(1, 25) i;
 CREATE TABLE cu_p (id int, x text, g int) PARTITION BY RANGE (id);
 CREATE TABLE cu_p1 PARTITION OF cu_p FOR VALUES FROM (0) TO (8);
 CREATE TABLE cu_p2 PARTITION OF cu_p FOR VALUES FROM (8) TO (15);
 CREATE TABLE cu_p3 PARTITION OF cu_p FOR VALUES FROM (15) TO (100);
 INSERT INTO cu_p SELECT i, 'x' || i % 5, i % 4 FROM generate_series(1, 22) i;
}
setup		{ ANALYZE cu_o; ANALYZE cu_p; }

teardown	{ DROP TABLE cu_o, cu_p; }

session s1
step filter	{ SELECT id FROM cu_o o WHERE x = (SELECT p.x FROM cu_p p WHERE p.id = o.id ORDER BY 1 LIMIT 1) ORDER BY 1; }
step anyof	{ SELECT id, (SELECT p.x FROM cu_p p WHERE p.id = ANY (ARRAY[o.id, o.g]) ORDER BY 1 DESC LIMIT 1) AS x FROM cu_o o ORDER BY 1; }
step top	{ SELECT id, (SELECT p.id FROM cu_p p WHERE p.g = o.g ORDER BY p.id DESC LIMIT 1) AS top FROM cu_o o ORDER BY 1; }
step agg	{ SELECT id, (SELECT string_agg(q.id::text, ',' ORDER BY q.id) FROM (SELECT id FROM cu_p WHERE g = o.g) q) AS s FROM cu_o o WHERE id < 9 ORDER BY 1; }
step joined	{ SELECT o.id FROM cu_o o FULL JOIN cu_p t ON o.g = t.g WHERE 'x' || o.g <> (SELECT p.x FROM cu_p p WHERE o.id > 0 ORDER BY 1 NULLS FIRST LIMIT 1) GROUP BY 1 ORDER BY 1; }
step prepared	{ PREPARE q(int) AS SELECT id, (SELECT p.x FROM cu_p p WHERE p.id = o.id AND p.g <> $1 ORDER BY 1 LIMIT 1) AS x FROM cu_o o ORDER BY 1; SET plan_cache_mode = force_generic_plan; EXECUTE q(1); EXECUTE q(9); DEALLOCATE q; RESET plan_cache_mode; }

permutation filter anyof top agg joined prepared
