# An ALTER for which PostgreSQL writes no row anew (a wider varchar, SET TABLESPACE) inside a REPEATABLE READ transaction: a column table's rows
# are copied, and the copy would show the transaction what others committed after its snapshot, or hide what they deleted. It fails with a
# serialization failure instead (PostgreSQL goes on, and shows the rows of the snapshot); with nothing changed it runs. An ALTER that writes
# the rows anew shows the later rows, as PostgreSQL's does.

setup		{ SET allow_in_place_tablespaces = on; }
setup		{ CREATE TABLESPACE regress_os_space LOCATION ''; }
setup
{
 CREATE TABLE os_c (id int, k varchar(5)) USING pgrcolumnar;
 INSERT INTO os_c VALUES (1, 'a'), (2, 'b');
}

teardown	{ DROP TABLESPACE regress_os_space; }

session s1
step begin	{ BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT id FROM os_c ORDER BY 1; }
step widen	{ ALTER TABLE os_c ALTER k TYPE varchar(9); }
step anew	{ ALTER TABLE os_c ALTER id TYPE bigint; }
step move	{ ALTER TABLE os_c SET TABLESPACE regress_os_space; }
step own	{ INSERT INTO os_c VALUES (4, 'd'); DELETE FROM os_c WHERE id = 1; }
step see	{ SELECT id FROM os_c ORDER BY 1; }
step end	{ COMMIT; }
teardown	{ DROP TABLE os_c; }

session s2
step insert	{ INSERT INTO os_c VALUES (3, 'c'); }
step delete	{ DELETE FROM os_c WHERE id = 2; }
step vacuum	{ VACUUM os_c; }

permutation begin insert widen end see
permutation begin insert move end see
permutation begin delete move end see
permutation begin insert vacuum move end
permutation begin own widen see move see end see
permutation begin insert anew see end
