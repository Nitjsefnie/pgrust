# Under SERIALIZABLE a statement that writes many rows is read by index while it still runs (an index's function waits): its first rows have their index entries, but
# do not lie anywhere the reader could look yet. The reader has to be ordered before the writer all the same, as with a heap table.

setup
{
 CREATE TABLE mw_c (id int, k int) USING pgrcolumnar;
 INSERT INTO mw_c SELECT i, i FROM generate_series(1, 300) i;
 CREATE INDEX ON mw_c (id);
 CREATE TABLE mw_d (a int);
 INSERT INTO mw_d VALUES (1);
 CREATE FUNCTION mw_wait(i int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN IF i = -5 THEN PERFORM pg_advisory_xact_lock(4711); END IF; RETURN i; END $$;
 CREATE INDEX ON mw_c (mw_wait(k));
}
teardown	{ DROP TABLE mw_c, mw_d; DROP FUNCTION mw_wait(int); }

session s1
step b1		{ BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT * FROM mw_d; }
step parts	{ SET pgrust.pgrc_bulk_rows = 1; }
step rows	{ SET pgrust.pgrc_bulk_rows = 1000000; }
step bulk	{ INSERT INTO mw_c SELECT 1000, -i FROM generate_series(1, 5) i; }
step upd	{ UPDATE mw_c SET id = 1000, k = -k WHERE id < 6; }
step c1		{ COMMIT; }

session s2
step b2		{ BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT 1; }
step ix		{ SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off; }
step bm		{ SET LOCAL enable_seqscan = off; SET LOCAL enable_indexscan = off; SET LOCAL enable_indexonlyscan = off; }
step new	{ SELECT id, k FROM mw_c WHERE id = 1000; }
step only	{ SELECT count(id) FROM mw_c WHERE id = 1000; }
step w2		{ INSERT INTO mw_d VALUES (2); COMMIT; }

session s3
step hold	{ SELECT pg_advisory_lock(4711); }
step go		{ SELECT pg_advisory_unlock(4711); }
step vacuum	{ VACUUM mw_c; }

permutation hold parts b1 b2 bulk ix new w2 go c1
permutation hold parts b1 b2 bulk ix only w2 go c1
permutation hold parts b1 b2 bulk bm new w2 go c1
permutation hold parts vacuum b1 b2 bulk ix new w2 go c1
permutation hold rows b1 b2 bulk ix new w2 go c1
permutation hold rows vacuum b1 b2 bulk ix new w2 go c1
permutation hold parts b1 b2 upd ix new w2 go c1
permutation hold rows vacuum b1 b2 upd ix only w2 go c1
