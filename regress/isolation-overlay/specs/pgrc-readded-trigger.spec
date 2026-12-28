# A column added again after a ROLLBACK TO takes the number of the one that went. A row trigger's read had kept the granule it decoded with the old column's
# default: the next statement read an integer as a text, or the old default for the new one.

setup
{
 CREATE TABLE ra (id int, k text) USING pgrcolumnar;
 INSERT INTO ra SELECT i, 'k' || i FROM generate_series(1, 20) i;
 CREATE FUNCTION ra_note() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE 'old %', old; RETURN null; END $$;
 CREATE TRIGGER ra_note AFTER UPDATE OR DELETE ON ra FOR EACH ROW EXECUTE FUNCTION ra_note();
}
setup		{ VACUUM ra; }
teardown	{ DROP TABLE ra; DROP FUNCTION ra_note(); }

session s1
step b		{ BEGIN; SAVEPOINT s; }
step int	{ ALTER TABLE ra ADD c int DEFAULT 5; }
step int7	{ ALTER TABLE ra ADD c int DEFAULT 7; }
step none	{ ALTER TABLE ra ADD c int; }
step text	{ ALTER TABLE ra ADD c text DEFAULT 'seven'; }
step text8	{ ALTER TABLE ra ADD c text DEFAULT 'eight'; }
step one	{ UPDATE ra SET k = 'x' WHERE id = 1; }
step two	{ UPDATE ra SET k = 'y' WHERE id = 2 RETURNING *; }
step del	{ DELETE FROM ra WHERE id IN (3, 4) RETURNING *; }
step back	{ ROLLBACK TO s; }
step rows	{ SELECT * FROM ra WHERE id < 6 ORDER BY id; }
step r		{ ROLLBACK; }

permutation b int one back text two del rows r
permutation b int one back int7 two del rows r
permutation b int one back none two del rows r
permutation b none one back int two del rows r
permutation b text one back text8 two del rows r
permutation b text one back int two del rows r
