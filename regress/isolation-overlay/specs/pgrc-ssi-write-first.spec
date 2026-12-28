# Under SERIALIZABLE a column table's row is written first and read by another transaction, which does not see the write, afterwards: where
# each reads what the other writes, one of the two fails, as with a heap table, whichever way the row is read and wherever it lies.

setup
{
 CREATE TABLE wf_c (id int, k int) USING pgrcolumnar;
 INSERT INTO wf_c SELECT i, i FROM generate_series(1, 300) i;
 CREATE INDEX ON wf_c (id);
 CREATE TABLE wf_tid AS SELECT ctid t FROM wf_c WHERE id = 3;
 CREATE TABLE wf_d (a int);
 INSERT INTO wf_d VALUES (1);
}
teardown	{ DROP TABLE wf_c, wf_d, wf_tid; }

session s1
step b1		{ BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT * FROM wf_d; }
step del	{ DELETE FROM wf_c WHERE id = 3; }
step upd	{ UPDATE wf_c SET k = 0 WHERE id = 3; }
step ins	{ INSERT INTO wf_c VALUES (1000, 0); }
step bulk	{ SET pgrust.pgrc_bulk_rows = 1; INSERT INTO wf_c SELECT 1000, i FROM generate_series(1, 3) i; }
step c1		{ COMMIT; }

session s2
step b2		{ BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT 1; }
step ix		{ SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off; }
step bm		{ SET LOCAL enable_seqscan = off; SET LOCAL enable_indexscan = off; SET LOCAL enable_indexonlyscan = off; }
step row	{ SELECT id, k FROM wf_c WHERE id = 3; }
step only	{ SELECT count(id) FROM wf_c WHERE id = 3; }
step new	{ SELECT id, k FROM wf_c WHERE id >= 300; }
step bytid	{ SELECT id FROM wf_c WHERE ctid = (SELECT t FROM wf_tid); }
step all	{ SELECT count(*), sum(k) FROM wf_c; }
step w2		{ INSERT INTO wf_d VALUES (2); COMMIT; }

session s3
step vacuum	{ VACUUM wf_c; }

permutation b1 b2 del ix row w2 c1
permutation b1 b2 upd ix row w2 c1
permutation b1 b2 del ix only w2 c1
permutation b1 b2 del bm row w2 c1
permutation b1 b2 del bytid w2 c1
permutation b1 b2 del all w2 c1
permutation b1 b2 ins ix new w2 c1
permutation b1 b2 ins bm new w2 c1
permutation b1 b2 ins all w2 c1
permutation b1 b2 bulk ix new w2 c1
permutation b1 b2 bulk bm new w2 c1
permutation b1 b2 bulk all w2 c1
permutation vacuum b1 b2 del ix row w2 c1
permutation vacuum b1 b2 upd bm row w2 c1
permutation vacuum b1 b2 del bytid w2 c1
permutation vacuum b1 b2 del all w2 c1
permutation vacuum b1 b2 bulk ix new w2 c1
permutation vacuum b1 b2 bulk all w2 c1
permutation b1 b2 del ix new w2 c1
permutation b1 b2 bulk ix row w2 c1
