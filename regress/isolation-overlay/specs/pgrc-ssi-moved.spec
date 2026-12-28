# A column table that a concurrent SERIALIZABLE transaction read is copied to another tablespace, or written anew by an ALTER: neither changes a
# row, so neither is a conflict, as with a heap table. Dropping or emptying the table is one, and so is a write after the copy.

setup		{ SET allow_in_place_tablespaces = on; }
setup		{ CREATE TABLESPACE regress_sm_space LOCATION ''; }
setup
{
 CREATE TABLE sm_c (id int, x int) USING pgrcolumnar;
 INSERT INTO sm_c VALUES (1, 0), (2, 0);
 CREATE TABLE sm_d (a int);
 INSERT INTO sm_d VALUES (1);
}
teardown	{ DROP TABLESPACE regress_sm_space; }

session s1
step b1		{ BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT * FROM sm_d; }
step move	{ ALTER TABLE sm_c SET TABLESPACE regress_sm_space; }
step anew	{ ALTER TABLE sm_c ALTER x TYPE bigint; }
step write	{ DELETE FROM sm_c WHERE id = 1; }
step drop	{ DROP TABLE sm_c; }
step empty	{ TRUNCATE sm_c; }
step c1		{ COMMIT; }
teardown	{ DROP TABLE IF EXISTS sm_c; DROP TABLE sm_d; }

session s2
step read	{ BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT count(*) FROM sm_c; INSERT INTO sm_d VALUES (2); COMMIT; }

permutation b1 read move c1
permutation b1 read anew c1
permutation b1 read move write c1
permutation b1 read anew write c1
permutation b1 read drop c1
permutation b1 read empty c1
