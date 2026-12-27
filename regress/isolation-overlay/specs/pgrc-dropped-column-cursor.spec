# A pgrcolumnar column is read by an index, then dropped, then a later column is read by the same index, all in one
# transaction: the part's decode cursors are kept in between, and each column has to be read through its own.

setup
{
    CREATE DOMAIN pgrc_dd AS int8;
    CREATE TABLE pgrc_dc (id int, k text, a pgrc_dd, b int, t text, c int8) USING pgrcolumnar;
    CREATE INDEX pgrc_dc_id ON pgrc_dc (id);
}
setup { SET pgrust.pgrc_bulk_rows = 100; INSERT INTO pgrc_dc SELECT g, 'k' || g, 93, g * 2, 't' || g, g * 3 FROM generate_series(1, 20000) g; }

teardown { DROP TABLE pgrc_dc; DROP DOMAIN IF EXISTS pgrc_dd; }

session s
step begin   { SET enable_seqscan = off; BEGIN; }
step a       { SELECT a FROM pgrc_dc WHERE id = 122; }
step a2      { SELECT sum(a) FROM pgrc_dc WHERE id BETWEEN 100 AND 200; }
step cascade { SET client_min_messages = error; DROP DOMAIN pgrc_dd CASCADE; }
step alter   { ALTER TABLE pgrc_dc DROP COLUMN a; }
step b       { SELECT b FROM pgrc_dc WHERE id = 2; }
step t       { SELECT t, c FROM pgrc_dc WHERE id = 3; }
step all     { SELECT * FROM pgrc_dc WHERE id BETWEEN 7 AND 9 ORDER BY id; }
step upd     { UPDATE pgrc_dc SET b = b + 1 WHERE id = 11 RETURNING *; }
step end     { ROLLBACK; }

permutation begin a cascade b t all upd end
permutation begin a a2 alter b t all upd end
