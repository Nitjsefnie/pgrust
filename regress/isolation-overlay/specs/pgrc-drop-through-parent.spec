# A column dropped from a pgrcolumnar table through its partitioned parent, or by a cascade: its name can be given to a new column, also where
# the drop came first and the add in a later ALTER, and twelve such columns at once leave the table readable and writable.

setup
{
    CREATE TABLE pgrc_dp (id int, e int, k text) PARTITION BY RANGE (id);
    CREATE TABLE pgrc_dp1 PARTITION OF pgrc_dp FOR VALUES FROM (0) TO (10000) USING pgrcolumnar;
    CREATE TABLE pgrc_di (id int, e int, k text);
    CREATE TABLE pgrc_di1 () INHERITS (pgrc_di) USING pgrcolumnar;
    CREATE TABLE pgrc_dw (id int, a1 int, a2 int, a3 int, a4 int, a5 int, a6 int, a7 int, a8 int, a9 int, a10 int, a11 int, a12 int, k text) PARTITION BY RANGE (id);
    CREATE TABLE pgrc_dw1 PARTITION OF pgrc_dw FOR VALUES FROM (0) TO (10000) USING pgrcolumnar;
    CREATE DOMAIN pgrc_dd AS int;
    CREATE TABLE pgrc_dc (id int, a1 pgrc_dd, a2 pgrc_dd, a3 pgrc_dd, a4 pgrc_dd, a5 pgrc_dd, a6 pgrc_dd, a7 pgrc_dd, a8 pgrc_dd, a9 pgrc_dd, a10 pgrc_dd, a11 pgrc_dd, a12 pgrc_dd, k text) USING pgrcolumnar;
}
setup
{
    SET pgrust.pgrc_bulk_rows = 100;
    INSERT INTO pgrc_dp SELECT g, g, 'k' || g FROM generate_series(1, 300) g;
    INSERT INTO pgrc_di1 SELECT g, g, 'k' || g FROM generate_series(1, 300) g;
    INSERT INTO pgrc_dw SELECT g, g, g, g, g, g, g, g, g, g, g, g, g, 'k' || g FROM generate_series(1, 300) g;
    INSERT INTO pgrc_dc SELECT g, g, g, g, g, g, g, g, g, g, g, g, g, 'k' || g FROM generate_series(1, 300) g;
}

teardown { DROP TABLE pgrc_dp, pgrc_di, pgrc_di1, pgrc_dw, pgrc_dc; DROP DOMAIN IF EXISTS pgrc_dd; }

session s
step pdrop { ALTER TABLE pgrc_dp DROP COLUMN e; }
step padd  { ALTER TABLE pgrc_dp ADD COLUMN e text DEFAULT 'new'; }
step pboth { ALTER TABLE pgrc_dp DROP COLUMN e, ADD COLUMN e text DEFAULT 'both'; }
step pins  { INSERT INTO pgrc_dp (id, k) VALUES (9000, 'late'); }
step pread { SELECT count(*), sum(id), max(k) FROM pgrc_dp; }
step pe    { SELECT e, count(*) FROM pgrc_dp GROUP BY e ORDER BY e; }
step idrop { ALTER TABLE pgrc_di DROP COLUMN e; }
step iadd  { ALTER TABLE pgrc_di ADD COLUMN e text DEFAULT 'new'; }
step iread { SELECT count(*), sum(id), min(e), max(k) FROM pgrc_di; }
step wdrop { ALTER TABLE pgrc_dw DROP COLUMN a1, DROP COLUMN a2, DROP COLUMN a3, DROP COLUMN a4, DROP COLUMN a5, DROP COLUMN a6, DROP COLUMN a7, DROP COLUMN a8, DROP COLUMN a9, DROP COLUMN a10, DROP COLUMN a11, DROP COLUMN a12; }
step wdel  { DELETE FROM pgrc_dw WHERE id % 50 = 0; }
step wadd  { ALTER TABLE pgrc_dw ADD COLUMN a1 text DEFAULT 'new'; }
step wread { SELECT count(*), sum(id), max(k) FROM pgrc_dw; }
step cdrop { SET client_min_messages = error; DROP DOMAIN pgrc_dd CASCADE; }
step cdel  { DELETE FROM pgrc_dc WHERE id % 50 = 0; }
step cadd  { ALTER TABLE pgrc_dc ADD COLUMN a1 text DEFAULT 'new'; }
step cread { SELECT count(*), sum(id), max(k) FROM pgrc_dc; }

permutation pdrop pread padd pins pread pe
permutation pboth pins pread pe
permutation idrop iadd iread
permutation wdrop wread wdel wadd wread
permutation cdrop cread cdel cadd cread
