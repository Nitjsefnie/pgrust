# A scalar subquery whose join reads nothing by itself (its outer side is an Append of filtered partitions, computed ahead): the scans numbered
# behind it are read by their own number. Off by one, a large table was cut into the blocks of the small one after it, and most of its rows were
# not read; where none followed, the statement was refused.

setup
{
 CREATE TABLE sh_t (id int);
 INSERT INTO sh_t VALUES (1), (2);
 CREATE TABLE sh_p (id int, x text) PARTITION BY LIST (id);
 CREATE TABLE sh_p1 PARTITION OF sh_p FOR VALUES IN (3);
 CREATE TABLE sh_p2 PARTITION OF sh_p FOR VALUES IN (4);
 CREATE TABLE sh_p3 PARTITION OF sh_p FOR VALUES IN (5);
 INSERT INTO sh_p VALUES (3, 'three'), (4, 'four'), (5, 'five');
 CREATE TABLE sh_e (x text);
 INSERT INTO sh_e VALUES ('a'), ('b');
 CREATE TABLE sh_big (id int, v int, p text);
 INSERT INTO sh_big SELECT i, 1, repeat('x', 200) FROM generate_series(1, 100000) i;
 CREATE TABLE sh_small (id int, v int);
 INSERT INTO sh_small VALUES (1, 1), (2, 1);
 CREATE FUNCTION sh_f(int) RETURNS int LANGUAGE plpgsql VOLATILE PARALLEL UNSAFE AS 'BEGIN RETURN $1; END';
}
setup		{ ANALYZE sh_t; ANALYZE sh_p; ANALYZE sh_e; ANALYZE sh_big; ANALYZE sh_small; }

teardown	{ DROP TABLE sh_t, sh_p, sh_e, sh_big, sh_small; DROP FUNCTION sh_f(int); }

session s1
setup		{ SET enable_material = off; }
step rows	{ SELECT (SELECT q3.x || q2.x id FROM sh_p q2 CROSS JOIN sh_e q3 WHERE q2.id > ALL (SELECT id FROM sh_t) ORDER BY q3.x LIMIT 1) IS NOT NULL AS q, b.c, s.v FROM (SELECT count(v) c FROM sh_big) b, sh_small s WHERE sh_f(s.v) = 1; }
step last	{ SELECT (SELECT q3.x || q2.x id FROM sh_p q2 CROSS JOIN sh_e q3 WHERE q2.id > ALL (SELECT id FROM sh_t) ORDER BY q3.x LIMIT 1) IS NOT NULL AS q, (SELECT count(v) FROM sh_big); }
step both	{ SELECT (SELECT q3.x || q2.x id FROM sh_p q2 CROSS JOIN sh_e q3 WHERE q2.id > ALL (SELECT id FROM sh_t) ORDER BY q3.x LIMIT 1) IS NOT NULL AS q, (SELECT count(v) FROM sh_big), (SELECT count(v) FROM sh_small); }

permutation rows last both
