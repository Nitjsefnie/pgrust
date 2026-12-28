# A data-modifying WITH query whose input is joined to a grouped subquery writes every row of its own, whatever join reads it:
# the groups are not cut to the keys of the reader's hash table.

setup
{
 CREATE TABLE cwg_r (id int);
 INSERT INTO cwg_r SELECT i FROM generate_series(1, 12) i;
 CREATE TABLE cwg_m (id int);
 INSERT INTO cwg_m SELECT i % 500 FROM generate_series(1, 1500) i;
 CREATE TABLE cwg_a (id int);
 INSERT INTO cwg_a VALUES (1), (2), (3);
 CREATE TABLE cwg_l (id int);
}
setup		{ ANALYZE cwg_r, cwg_m, cwg_a; }
teardown	{ DROP TABLE cwg_r, cwg_m, cwg_a, cwg_l; }

session s1
step b		{ BEGIN; }
step distinct	{ WITH d AS (INSERT INTO cwg_l SELECT r.id FROM cwg_r r JOIN (SELECT DISTINCT id FROM cwg_m) m USING (id) RETURNING id) SELECT count(*), sum(a.id) FROM cwg_a a JOIN d USING (id); }
step alone	{ WITH d AS (INSERT INTO cwg_l SELECT id FROM cwg_m GROUP BY id RETURNING id) SELECT count(*), sum(a.id) FROM cwg_a a JOIN d USING (id); }
step in		{ WITH d AS (INSERT INTO cwg_l SELECT id FROM cwg_r WHERE id IN (SELECT id FROM cwg_m GROUP BY id) RETURNING id) SELECT count(*) FROM cwg_a WHERE id IN (SELECT id FROM d); }
step left	{ WITH d AS (INSERT INTO cwg_l SELECT r.id FROM cwg_r r JOIN (SELECT id, count(*) FROM cwg_m GROUP BY id) m USING (id) RETURNING id) SELECT count(*), count(a.id) FROM d LEFT JOIN cwg_a a USING (id); }
step insert	{ WITH d AS (INSERT INTO cwg_l SELECT r.id FROM cwg_r r JOIN (SELECT id FROM cwg_m GROUP BY id) m USING (id) RETURNING id) INSERT INTO cwg_a SELECT a.id FROM cwg_a a JOIN d USING (id); }
step read	{ WITH d AS MATERIALIZED (SELECT r.id FROM cwg_r r JOIN (SELECT id FROM cwg_m GROUP BY id) m USING (id)) SELECT count(*), sum(id) FROM (SELECT a.id FROM cwg_a a JOIN d USING (id) UNION ALL SELECT -id FROM d) u; }
step rows	{ SELECT count(*), sum(id) FROM cwg_l; }
step r		{ ROLLBACK; }

permutation b distinct rows r
permutation b alone rows r
permutation b in rows r
permutation b left rows r
permutation b insert rows r
permutation read
