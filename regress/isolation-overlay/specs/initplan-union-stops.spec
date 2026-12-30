# An EXISTS or LIMIT subquery run once over a partitioned table or a UNION ALL reads no partition behind the one that
# answers it: the last partition's rows raise, and a sequence counts the rows read.

setup
{
 CREATE TABLE is_p (id int, g int) PARTITION BY RANGE (id);
 CREATE TABLE is_p1 PARTITION OF is_p FOR VALUES FROM (0) TO (30);
 CREATE TABLE is_p2 PARTITION OF is_p FOR VALUES FROM (30) TO (60);
 CREATE TABLE is_p3 PARTITION OF is_p FOR VALUES FROM (60) TO (101);
 INSERT INTO is_p SELECT i, i % 5 FROM generate_series(1, 100) i;
 CREATE TABLE is_o (id int);
 INSERT INTO is_o SELECT generate_series(1, 4);
 CREATE SEQUENCE is_s;
}
setup		{ ANALYZE is_p; ANALYZE is_o; }

teardown	{ DROP TABLE is_p, is_o; DROP SEQUENCE is_s; }

session s1
step first	{ SELECT EXISTS (SELECT FROM is_p WHERE 10 / (id - 80) <= 0); }
step second	{ SELECT EXISTS (SELECT FROM is_p WHERE id > 40 AND 10 / (id - 80) <= 0); }
step limited	{ SELECT (SELECT id FROM is_p WHERE 10 / (id - 80) <= 0 LIMIT 1); }
step skipped	{ SELECT (SELECT id FROM is_p WHERE 10 / (id - 80) <= 0 OFFSET 34 LIMIT 1); }
step listed	{ SELECT ARRAY(SELECT id FROM is_p WHERE 10 / (id - 80) <= 0 LIMIT 3); }
step unioned	{ SELECT EXISTS (SELECT id FROM is_o UNION ALL SELECT 10 / (id - 80) FROM is_p); }
step outer	{ SELECT count(*) FROM is_o WHERE EXISTS (SELECT FROM is_p WHERE 10 / (id - 80) <= 0); }
step per_row	{ SELECT o.id, (SELECT EXISTS (SELECT FROM is_p WHERE is_p.id = o.id)) AS e FROM is_o o ORDER BY 1; }
step none	{ SELECT EXISTS (SELECT FROM is_p WHERE id > 1000), (SELECT id FROM is_p WHERE id > 1000 LIMIT 1); }
step reached	{ SELECT EXISTS (SELECT FROM is_p WHERE id > 60 AND 10 / (id - 80) > 100); }
step counted	{ SELECT EXISTS (SELECT FROM is_p WHERE nextval('is_s') > 0); SELECT last_value FROM is_s; }
step behind	{ SELECT EXISTS (SELECT FROM (SELECT id, g FROM is_p LIMIT 40) z WHERE id = 3), EXISTS (SELECT FROM (SELECT id FROM is_p LIMIT 40) z OFFSET 39), EXISTS (SELECT FROM (SELECT id FROM is_p LIMIT 40) z OFFSET 40), EXISTS (SELECT FROM (SELECT id FROM is_p LIMIT 40) z JOIN is_o o USING (id)), ARRAY(SELECT id FROM (SELECT id, g FROM is_p LIMIT 9) z WHERE g = 2 LIMIT 1); }
step kept	{ BEGIN; DELETE FROM is_o WHERE NOT EXISTS (SELECT FROM (SELECT id FROM is_p LIMIT 40) z WHERE id = 3); SELECT count(*) FROM is_o; ROLLBACK; }

permutation first second limited skipped listed unioned outer per_row none reached counted behind kept
