# SET TABLESPACE of a column table beside other sessions. A snapshot older than the move cannot read the moved copy: its read fails with a
# serialization failure (PostgreSQL shows the rows of the snapshot), never as an empty table; a later snapshot reads every row. And where
# another session holds the table's segment (a vacuum of it), so that the move cannot seal it, the rows this transaction wrote before stay
# its own: an UPDATE of one still queues its foreign key check.

setup		{ SET allow_in_place_tablespaces = on; }
setup		{ CREATE TABLESPACE regress_mo_space LOCATION ''; }
setup
{
 CREATE TABLE mo_p (id int PRIMARY KEY);
 INSERT INTO mo_p VALUES (1);
 CREATE TABLE mo_c (id int, p int, x int) USING pgrcolumnar;
 INSERT INTO mo_c VALUES (100, 1, 0), (101, 1, 0);
 CREATE INDEX mo_i ON mo_c (id);
}

teardown	{ DROP TABLESPACE regress_mo_space; }

session s1
step old	{ BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT 1 AS one; }
step see	{ SELECT id FROM mo_c ORDER BY 1; }
step byindex	{ SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off; SELECT id FROM mo_c WHERE id = 100; }
step add	{ INSERT INTO mo_c VALUES (102, 1, 0); }
step end	{ COMMIT; }
step hold	{ BEGIN; DO $$BEGIN EXECUTE 'LOCK TABLE pg_toast.pgrc_seg_' || 'mo_c'::regclass::oid || '_0 IN SHARE UPDATE EXCLUSIVE MODE'; END$$; }
teardown	{ DROP TABLE mo_c, mo_p; }

session s2
step move	{ ALTER TABLE mo_c SET TABLESPACE regress_mo_space; }
step wipe	{ DELETE FROM mo_c; }
step own	{ BEGIN; INSERT INTO mo_c VALUES (1, 99, 0); ALTER TABLE mo_c ADD CONSTRAINT mo_fk FOREIGN KEY (p) REFERENCES mo_p NOT VALID; }
step update	{ UPDATE mo_c SET x = 1 WHERE id = 1; }
step undo	{ ROLLBACK; }

permutation old move see end see
permutation old move byindex end see
permutation old move add see end see
permutation old wipe move see end see
permutation own hold move end update undo see
