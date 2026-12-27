# A REPEATABLE READ snapshot taken before an ADD COLUMN or DROP COLUMN reads a pgrcolumnar table after it, where a column
# went before without an ALTER of the table itself: by a dependency's cascade, or through the partitioned parent. The
# ALTER stays metadata-only, as heap's, so the older snapshot sees every row.

setup
{
    CREATE DOMAIN pgrc_cd AS int;
    CREATE TABLE pgrc_cc (id int8, e pgrc_cd, v text, l int) USING pgrcolumnar;
    CREATE TABLE pgrc_cp (id int8, e int, v text) PARTITION BY RANGE (id);
    CREATE TABLE pgrc_cp1 PARTITION OF pgrc_cp FOR VALUES FROM (0) TO (10000) USING pgrcolumnar;
    CREATE TABLE pgrc_cc_other (id int8);
}
setup { SET pgrust.pgrc_bulk_rows = 100; INSERT INTO pgrc_cc SELECT g, g, 'p' || g, 1 FROM generate_series(1, 600) g; INSERT INTO pgrc_cp SELECT g, g, 'p' || g FROM generate_series(1, 600) g; }
setup { INSERT INTO pgrc_cc SELECT g, g, 'f' || g, 1 FROM generate_series(601, 640) g; DELETE FROM pgrc_cc WHERE id % 50 = 0; }
setup { DROP DOMAIN pgrc_cd CASCADE; ALTER TABLE pgrc_cp DROP COLUMN e; }

teardown { DROP TABLE pgrc_cc, pgrc_cp, pgrc_cc_other; }

session r
step rb    { BEGIN ISOLATION LEVEL REPEATABLE READ; }
step rsnap { SELECT count(*) FROM pgrc_cc_other; }
step rs    { SELECT count(*), sum(id), max(v) FROM pgrc_cc; }
step rp    { SELECT count(*), sum(id), max(v) FROM pgrc_cp; }
step rc    { COMMIT; }

session a
step aadd  { ALTER TABLE pgrc_cc ADD COLUMN z int DEFAULT 4; }
step ains  { INSERT INTO pgrc_cc (id, v) VALUES (9001, 'new'); }
step adrop { ALTER TABLE pgrc_cc DROP COLUMN l; }
step apart { ALTER TABLE pgrc_cp ADD COLUMN z int DEFAULT 4; }
step az    { SELECT count(*), sum(z), sum(id) FROM pgrc_cc; }
step ap    { SELECT count(*), sum(z), sum(id) FROM pgrc_cp; }

permutation rb rsnap aadd ains rs rc rs az
permutation rb rsnap adrop rs rc rs
permutation rb rsnap apart rp rc rp ap
