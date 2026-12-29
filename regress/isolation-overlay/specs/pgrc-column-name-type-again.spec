# ALTER TABLE on a column-store table, where a segment companion keeps a column's old name, a load its codec choice or an
# index is built before the parts are written anew:
#   first: after RENAME COLUMN a new column takes the freed name, over rows in the segment and in a part
#   second: a column added, loaded, taken back by ROLLBACK TO and added again with another type takes a bulk load
#   third: a change of the collation alone, of a column with an index
#   fourth: the freed name again, where a column of the table has the name the companion would give the new one

setup
{
    CREATE TABLE pgrc_na (id int, a int) USING pgrcolumnar;
    CREATE TABLE pgrc_ty (id int, k text) USING pgrcolumnar;
    CREATE TABLE pgrc_co (id int, c text COLLATE "C") USING pgrcolumnar;
    CREATE TABLE pgrc_sb (id int, a int, pgrc_added_4 int, pgrc_added_5 int) USING pgrcolumnar;
    CREATE INDEX pgrc_co_c ON pgrc_co (c);
}
setup { SET pgrust.pgrc_bulk_rows = 100; INSERT INTO pgrc_na SELECT g, g % 7 FROM generate_series(1, 600) g; INSERT INTO pgrc_ty SELECT g, 'k' || g FROM generate_series(1, 300) g; INSERT INTO pgrc_co SELECT g, 'c' || g FROM generate_series(1, 300) g; INSERT INTO pgrc_sb SELECT g, g, g, g FROM generate_series(1, 300) g; }
setup { INSERT INTO pgrc_na SELECT g, g % 7 FROM generate_series(601, 640) g; }

teardown { DROP TABLE pgrc_na, pgrc_ty, pgrc_co, pgrc_sb; }

session s
setup      { SET pgrust.pgrc_bulk_rows = 100; }
step ren   { ALTER TABLE pgrc_na RENAME a TO b; }
step add   { ALTER TABLE pgrc_na ADD COLUMN a text DEFAULT 'd'; }
step ins   { INSERT INTO pgrc_na (id, b, a) VALUES (700, 9, 'new'); }
step ren2  { ALTER TABLE pgrc_na RENAME a TO c; ALTER TABLE pgrc_na ADD COLUMN a int; UPDATE pgrc_na SET a = b WHERE id > 630; }
step sel   { SELECT count(*), sum(b), min(a::text), max(a::text) FROM pgrc_na; }
step sel2  { SELECT count(*), sum(b), sum(a), min(c), max(c) FROM pgrc_na; }
step begin { BEGIN; SAVEPOINT a; ALTER TABLE pgrc_ty ADD COLUMN c numeric; }
step load  { INSERT INTO pgrc_ty SELECT g, 'k', 1.5 FROM generate_series(1, 2000) g; }
step back  { ROLLBACK TO a; ALTER TABLE pgrc_ty ADD COLUMN c text; }
step load2 { INSERT INTO pgrc_ty SELECT g, 'k', 'abcd' FROM generate_series(1, 2000) g; }
step end   { COMMIT; }
step ty    { SELECT c, count(*) FROM pgrc_ty GROUP BY c ORDER BY c; }
step coll  { INSERT INTO pgrc_co VALUES (301, 'd'); ALTER TABLE pgrc_co ALTER c TYPE text; }
step colr  { SET enable_seqscan = off; SELECT count(*), max(c) FROM pgrc_co WHERE c > 'c29'; SELECT indisvalid, pg_relation_size(indexrelid) > 8192 AS filled FROM pg_index WHERE indrelid = 'pgrc_co'::regclass; }
step sub   { ALTER TABLE pgrc_sb RENAME a TO b; ALTER TABLE pgrc_sb ADD COLUMN a int DEFAULT 5; ALTER TABLE pgrc_sb RENAME a TO c; ALTER TABLE pgrc_sb ADD COLUMN a text; INSERT INTO pgrc_sb SELECT g, g, g, g, g, 't' FROM generate_series(301, 500) g; }
step subr  { SELECT count(*), sum(b), sum(pgrc_added_4), sum(pgrc_added_5), sum(c), count(a) FROM pgrc_sb; }

permutation ren add ins sel ren2 sel2
permutation begin load back load2 end ty
permutation coll colr
permutation sub subr
