# A row trigger's read keeps the granule it decoded for the rest of the transaction. A rewrite (ALTER COLUMN TYPE, TRUNCATE) gives the table a new file whose
# generations and parts are numbered from the start again: the next statement found the old file's granule under the same number, handed out its rows, and
# read its integers under the new column's type.

setup
{
 CREATE TABLE rt (id int, v bigint, k text) USING pgrcolumnar;
 CREATE FUNCTION rt_note() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN null; END $$;
 CREATE TRIGGER rt_note AFTER UPDATE OR DELETE ON rt FOR EACH ROW EXECUTE FUNCTION rt_note();
 INSERT INTO rt SELECT i, i, 'k' || i FROM generate_series(1, 300) i;
 ALTER TABLE rt ALTER v TYPE int;
}
teardown	{ DROP TABLE rt; DROP FUNCTION rt_note(); }

session s1
step b		{ BEGIN; }
step one	{ UPDATE rt SET k = 'x' WHERE id = 1; }
step num	{ ALTER TABLE rt ALTER v TYPE bigint USING v + 1000; }
step text	{ ALTER TABLE rt ALTER v TYPE text USING 'text' || v; }
step trunc	{ TRUNCATE rt; INSERT INTO rt SELECT i, i + 1000, 'n' || i FROM generate_series(1, 20000) i; }
step sp		{ SAVEPOINT s; }
step back	{ ROLLBACK TO s; }
step upd	{ UPDATE rt SET k = 'y' WHERE id IN (2, 3) RETURNING *; }
step del	{ DELETE FROM rt WHERE id = 4 RETURNING *; }
step rows	{ SELECT * FROM rt WHERE id < 6 ORDER BY id; }
step r		{ ROLLBACK; }

permutation b one num upd del rows r
permutation b one text upd del rows r
permutation b one trunc upd del rows r
permutation b one sp text upd back del upd rows r
