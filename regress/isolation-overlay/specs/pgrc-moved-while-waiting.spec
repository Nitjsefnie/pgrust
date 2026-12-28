# A READ COMMITTED statement that waits for another session's SET TABLESPACE of a column table goes on with the moved table, a
# foreign key's cascade into it too.

setup { SET allow_in_place_tablespaces = on; }
setup { CREATE TABLESPACE moved_wait_ts LOCATION ''; }
setup
{
  CREATE TABLE mw (id int, v text) USING pgrcolumnar;
  INSERT INTO mw SELECT i, 'v' || i FROM generate_series(1, 300) i;
  CREATE TABLE mwp (id int PRIMARY KEY);
  INSERT INTO mwp SELECT generate_series(1, 5);
  CREATE TABLE mwc (id int, v int REFERENCES mwp ON UPDATE CASCADE) USING pgrcolumnar;
  INSERT INTO mwc SELECT i, i % 5 + 1 FROM generate_series(1, 300) i;
}
setup { VACUUM ANALYZE mw; }

teardown { DROP TABLESPACE moved_wait_ts; }

session s1
step b     { BEGIN; ALTER TABLE mw SET TABLESPACE moved_wait_ts; }
step bc    { BEGIN; ALTER TABLE mwc SET TABLESPACE moved_wait_ts; }
step c     { COMMIT; }

session s2
step count { SELECT count(*) FROM mw; }
step one   { SELECT * FROM mw WHERE id = 7 ORDER BY id; }
step upd   { UPDATE mw SET v = 'u' WHERE id < 3; }
step del   { DELETE FROM mw WHERE id > 290; }
step rows  { SELECT count(*), min(v), max(id) FROM mw; }
step key   { UPDATE mwp SET id = 7 WHERE id = 1; }
step keys  { SELECT v, count(*) FROM mwc GROUP BY v ORDER BY v; }
teardown   { DROP TABLE mw, mwc, mwp; }

permutation b count c rows
permutation b one c rows
permutation b upd c rows
permutation b del c rows
permutation bc key c keys
