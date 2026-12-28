# A READ COMMITTED statement that waits for another session's SET TABLESPACE of a column table goes on with the moved table.

setup { SET allow_in_place_tablespaces = on; }
setup { CREATE TABLESPACE moved_wait_ts LOCATION ''; }
setup
{
  CREATE TABLE mw (id int, v text) USING pgrcolumnar;
  INSERT INTO mw SELECT i, 'v' || i FROM generate_series(1, 300) i;
}
setup { VACUUM ANALYZE mw; }

teardown { DROP TABLESPACE moved_wait_ts; }

session s1
step b     { BEGIN; ALTER TABLE mw SET TABLESPACE moved_wait_ts; }
step c     { COMMIT; }

session s2
step count { SELECT count(*) FROM mw; }
step one   { SELECT * FROM mw WHERE id = 7 ORDER BY id; }
step upd   { UPDATE mw SET v = 'u' WHERE id < 3; }
step del   { DELETE FROM mw WHERE id > 290; }
step rows  { SELECT count(*), min(v), max(id) FROM mw; }
teardown   { DROP TABLE mw; }

permutation b count c rows
permutation b one c rows
permutation b upd c rows
permutation b del c rows
