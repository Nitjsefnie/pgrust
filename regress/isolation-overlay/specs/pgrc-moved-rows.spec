# SET TABLESPACE moves a table's rows and writes none: an UPDATE of a moved row whose key stays queues no foreign key check, so a later ALTER
# of the transaction finds none pending and nobody waits for the parent row. A row the transaction wrote before the move does queue one.

setup		{ SET allow_in_place_tablespaces = on; }
setup		{ CREATE TABLESPACE regress_mv_space LOCATION ''; }
setup
{
 CREATE TABLE mv_p (id int PRIMARY KEY);
 INSERT INTO mv_p VALUES (1);
 CREATE TABLE mv_c (id int, p int REFERENCES mv_p DEFERRABLE INITIALLY DEFERRED, x int) USING pgrcolumnar;
 INSERT INTO mv_c VALUES (1, 1, 0);
}

teardown	{ DROP TABLESPACE regress_mv_space; }

session s1
step moved	{ BEGIN; ALTER TABLE mv_c SET TABLESPACE regress_mv_space; UPDATE mv_c SET x = 1; ALTER TABLE mv_c ADD COLUMN y int; COMMIT; }
step unlocked	{ BEGIN; ALTER TABLE mv_c SET TABLESPACE regress_mv_space; UPDATE mv_c SET x = 2; COMMIT; }
step written	{ BEGIN; INSERT INTO mv_c VALUES (2, 1, 0); SET CONSTRAINTS ALL IMMEDIATE; SET CONSTRAINTS ALL DEFERRED; ALTER TABLE mv_c SET TABLESPACE regress_mv_space; UPDATE mv_c SET x = 3 WHERE id = 2; ALTER TABLE mv_c ADD COLUMN y int; }
step back	{ ROLLBACK; }
step see	{ SELECT id, p, x FROM mv_c ORDER BY 1; }
teardown	{ DROP TABLE mv_c, mv_p; }

session s2
step lock	{ BEGIN; SELECT * FROM mv_p FOR UPDATE; }
step unlock	{ COMMIT; }

permutation moved see
permutation lock unlocked unlock see
permutation written back see
