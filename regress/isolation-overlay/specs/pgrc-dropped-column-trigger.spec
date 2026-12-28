# A row trigger's read keeps the granule it decoded for the rest of the transaction. A column that goes with its type (DROP DOMAIN .. CASCADE) publishes nothing
# for the column table, so the next statement found that granule under its old columns and read each value under the type of the column after it.

setup
{
 CREATE DOMAIN dt_a AS text; CREATE DOMAIN dt_b AS text;
 CREATE TABLE dt_log (w text);
 CREATE TABLE dt (a dt_a DEFAULT 'aa', id int, b dt_b DEFAULT 'bb', k text) USING pgrcolumnar;
 CREATE FUNCTION dt_note() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO dt_log VALUES (old::text || ' > ' || new::text); RETURN new; END $$;
 CREATE TRIGGER dt_note AFTER UPDATE ON dt FOR EACH ROW EXECUTE FUNCTION dt_note();
 INSERT INTO dt (id, k) SELECT i, 'v' || i FROM generate_series(1, 300) i;
}
setup		{ VACUUM dt; }
teardown	{ DROP TABLE dt, dt_log; DROP FUNCTION dt_note(); DROP DOMAIN IF EXISTS dt_a; DROP DOMAIN IF EXISTS dt_b; }

session s1
step b		{ BEGIN; }
step two	{ UPDATE dt SET k = k || 'x' WHERE id < 3; }
step a		{ DROP DOMAIN dt_a CASCADE; }
step bb		{ DROP DOMAIN dt_b CASCADE; }
step more	{ UPDATE dt SET k = k || 'y' WHERE id IN (5, 6); }
step del	{ DELETE FROM dt WHERE id = 7 RETURNING *; }
step sp		{ SAVEPOINT s; }
step back	{ ROLLBACK TO s; }
step log	{ SELECT w FROM dt_log ORDER BY w; }
step rows	{ SELECT * FROM dt WHERE id < 9 ORDER BY id; }
step r		{ ROLLBACK; }

permutation b two a more del log rows r
permutation b two bb more del log rows r
permutation b two sp a more back more log rows r
permutation b sp a two back bb more log rows r
