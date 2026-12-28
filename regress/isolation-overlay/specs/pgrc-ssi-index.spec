# A row of a column table read by an index scan or by its ctid under SERIALIZABLE, then deleted or updated by a concurrent transaction whose
# own read the reader's insert invalidates: one of the two fails, as with a heap table. Another row's write does not.

setup
{
 CREATE TABLE si_c (id int, k int, x int) USING pgrcolumnar;
 INSERT INTO si_c SELECT i, i, 0 FROM generate_series(1, 300) i;
 CREATE INDEX ON si_c (id);
 CREATE TABLE si_tid AS SELECT ctid t FROM si_c WHERE id = 3;
 CREATE TABLE si_d (a int);
 INSERT INTO si_d VALUES (1);
}
teardown	{ DROP TABLE si_c, si_d, si_tid; }

session s1
step b1		{ BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT * FROM si_d; }
step del	{ DELETE FROM si_c WHERE id = 3; }
step upd	{ UPDATE si_c SET x = 1 WHERE id = 3; }
step other	{ DELETE FROM si_c WHERE id = 299; }
step c1		{ COMMIT; }

session s2
setup		{ SET enable_seqscan = off; SET enable_bitmapscan = off; }
step row	{ BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT * FROM si_c WHERE id = 3; INSERT INTO si_d VALUES (2); COMMIT; }
step only	{ BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT count(*) FROM si_c WHERE id = 3; INSERT INTO si_d VALUES (2); COMMIT; }
step bytid	{ BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT id FROM si_c WHERE ctid = (SELECT t FROM si_tid); INSERT INTO si_d VALUES (2); COMMIT; }
step nested	{ BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT c.x FROM (VALUES (3), (4)) v(i), LATERAL (SELECT x FROM si_c WHERE id = v.i OFFSET 0) c; INSERT INTO si_d VALUES (2); COMMIT; }

session s3
step vacuum	{ VACUUM si_c; }

permutation b1 row del c1
permutation b1 row upd c1
permutation b1 only del c1
permutation b1 nested upd c1
permutation b1 bytid del c1
permutation b1 row other c1
permutation b1 nested other c1
permutation b1 bytid other c1
permutation vacuum b1 row del c1
permutation vacuum b1 only upd c1
permutation b1 row vacuum del c1
