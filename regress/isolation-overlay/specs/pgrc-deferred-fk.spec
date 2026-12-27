# A row inserted (or given a new key) and then updated in one transaction, its foreign key not yet checked: the UPDATE hides the row the pending
# check names, so it queues a check of its own, whether or not it changed the key. A column table's row did not tell that this transaction wrote
# it, and the unchecked key was committed. A row this transaction did not write queues nothing, an ADD COLUMN in the transaction or not,
# nor when an ALTER TYPE moved it into one part with rows the transaction wrote.

setup
{
 CREATE TABLE df_p (id int PRIMARY KEY);
 INSERT INTO df_p VALUES (1), (2);
 CREATE TABLE df_c (id int, p int REFERENCES df_p DEFERRABLE INITIALLY DEFERRED, x int, k varchar(5)) USING pgrcolumnar;
 INSERT INTO df_c VALUES (10, 1, 0);
 CREATE TABLE df_t (id int, p int REFERENCES df_p, x int) USING pgrcolumnar;
 CREATE FUNCTION df_touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN UPDATE df_t SET x = 1 WHERE id = new.id AND x = 0; RETURN NULL; END';
 CREATE TRIGGER "A_touch" AFTER INSERT ON df_t FOR EACH ROW EXECUTE FUNCTION df_touch();
}

teardown	{ DROP TABLE df_c, df_t, df_p; DROP FUNCTION df_touch(); }

session s1
step inserted	{ BEGIN; INSERT INTO df_c VALUES (1, 99, 0); UPDATE df_c SET x = 1 WHERE id = 1; COMMIT; }
step changed	{ BEGIN; UPDATE df_c SET p = 99 WHERE id = 10; UPDATE df_c SET x = 1 WHERE id = 10; COMMIT; }
step savepoint	{ BEGIN; INSERT INTO df_c VALUES (1, 99, 0); SAVEPOINT a; UPDATE df_c SET x = 1 WHERE id = 1; RELEASE a; COMMIT; }
step loaded	{ BEGIN; INSERT INTO df_c SELECT i, 99, 0 FROM generate_series(1, 300000) i; UPDATE df_c SET x = 1 WHERE p = 99; COMMIT; }
step nested	{ INSERT INTO df_t VALUES (1, 99, 0); }
step mended	{ BEGIN; INSERT INTO df_c VALUES (1, 99, 0); UPDATE df_c SET x = 1 WHERE id = 1; UPDATE df_c SET p = 2 WHERE id = 1; COMMIT; }
step held	{ BEGIN; UPDATE df_c SET x = 2 WHERE id = 10; COMMIT; }
step vacuum	{ VACUUM df_c; }
step added	{ BEGIN; ALTER TABLE df_c ADD COLUMN y int; UPDATE df_c SET y = 6; ALTER TABLE df_c ALTER y SET NOT NULL; COMMIT; }
step flushed	{ BEGIN; INSERT INTO df_c VALUES (1, 99, 0); DO $$ BEGIN IF to_regproc('pgrc_flush') IS NOT NULL THEN PERFORM pgrc_flush('df_c'); END IF; END $$; UPDATE df_c SET x = 1 WHERE id = 1; COMMIT; }
step sealed	{ BEGIN; INSERT INTO df_c VALUES (3, 1, 0); SET CONSTRAINTS ALL IMMEDIATE; SET CONSTRAINTS ALL DEFERRED; ALTER TABLE df_c ALTER k TYPE varchar(20); UPDATE df_c SET x = 5 WHERE id = 10; ALTER TABLE df_c ADD COLUMN z int; COMMIT; }
step see	{ SELECT id, p, x FROM df_c UNION ALL SELECT id, p, x FROM df_t ORDER BY 1; }

permutation inserted changed savepoint nested see mended held see
permutation loaded see
permutation vacuum added see
permutation vacuum flushed see
permutation sealed see
