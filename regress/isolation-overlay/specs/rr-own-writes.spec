# REPEATABLE READ: a statement does not see what it writes itself while it runs (a trigger's rows, a volatile function's), on the later
# pages of its scan either. The portals ran on the transaction's snapshot itself, whose command id moves with each command: such an UPDATE
# failed ("attempted to lock invisible tuple") and a SELECT counted the new rows.

setup
{
 CREATE TABLE ow_log (op text);
 CREATE TABLE ow_t (id int, k text);
 INSERT INTO ow_t SELECT i, repeat('v', 100) FROM generate_series(1, 300) i;
 CREATE TABLE ow_u (id int, k text);
 INSERT INTO ow_u SELECT i, repeat('v', 100) FROM generate_series(1, 300) i;
 CREATE FUNCTION ow_trig() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN INSERT INTO ow_log VALUES (tg_op); RETURN coalesce(new, old); END';
 CREATE TRIGGER ow_b BEFORE UPDATE OR DELETE ON ow_u FOR EACH ROW EXECUTE FUNCTION ow_trig();
 CREATE FUNCTION ow_ins(i int) RETURNS int LANGUAGE plpgsql AS 'BEGIN INSERT INTO ow_t VALUES (i + 1000, repeat(''w'', 100)); RETURN i; END';
 CREATE FUNCTION ow_upd(i int) RETURNS int LANGUAGE plpgsql AS 'BEGIN UPDATE ow_t SET k = ''z'' WHERE id = i + 290; RETURN i; END';
}

teardown	{ DROP TABLE ow_log, ow_t, ow_u; DROP FUNCTION ow_trig(), ow_ins(int), ow_upd(int); }

session s1
step rr		{ BEGIN ISOLATION LEVEL REPEATABLE READ; }
step ser	{ BEGIN ISOLATION LEVEL SERIALIZABLE; }
step select	{ SELECT count(ow_ins(id)) FROM ow_t; }
step ahead	{ SELECT count(ow_upd(id)), count(*) FILTER (WHERE k = 'z') FROM ow_t; }
step inssel	{ INSERT INTO ow_t SELECT ow_ins(id), '' FROM ow_t; }
step delete	{ DELETE FROM ow_t WHERE ow_ins(id) > 0; }
step update	{ UPDATE ow_t SET k = k || ow_ins(id); }
step trigger	{ UPDATE ow_u SET k = k; }
step merge	{ MERGE INTO ow_u USING generate_series(1, 300) g ON id = g WHEN MATCHED THEN UPDATE SET k = 'm'; }
step prepared	{ PREPARE ow_p AS UPDATE ow_u SET k = k WHERE id < $1; EXECUTE ow_p(1000); DEALLOCATE ow_p; }
step see	{ SELECT (SELECT count(*) FROM ow_t) AS t, (SELECT count(*) FROM ow_u) AS u, (SELECT count(*) FROM ow_log) AS log; }
step r		{ ROLLBACK; }

permutation rr select see r
permutation rr ahead see r
permutation rr inssel see r
permutation rr delete see r
permutation rr update see r
permutation rr trigger see r
permutation rr merge see r
permutation rr prepared see r
permutation ser select trigger see r
