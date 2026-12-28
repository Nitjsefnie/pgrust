# A condition on the whole statement that asks a WITH query written after another one, whose rows it stands above, or a
# join whose inner side is read again for each outer row.

setup
{
 CREATE TABLE glc_t (id int);
 INSERT INTO glc_t SELECT i FROM generate_series(1, 30) i;
 CREATE TABLE glc_c (n int, k int);
 INSERT INTO glc_c SELECT i, i + 4 FROM generate_series(1, 5) i;
 CREATE TABLE glc_l (id int);
 CREATE TABLE glc_p (id int) PARTITION BY RANGE (id);
 CREATE TABLE glc_p1 PARTITION OF glc_p FOR VALUES FROM (0) TO (20);
 CREATE TABLE glc_p2 PARTITION OF glc_p FOR VALUES FROM (20) TO (99);
 INSERT INTO glc_p SELECT id FROM glc_t;
 CREATE INDEX ON glc_p (id);
 ANALYZE glc_t, glc_c, glc_p;
}
teardown	{ DROP TABLE glc_t, glc_c, glc_l, glc_p; }

session s1
step yes	{ WITH w AS MATERIALIZED (SELECT id FROM glc_t), c AS MATERIALIZED (SELECT n, k FROM glc_c WHERE n = 1) SELECT count(*) FROM glc_t o JOIN w z ON z.id = o.id WHERE (SELECT k FROM c) = 5; }
step no		{ WITH w AS MATERIALIZED (SELECT id FROM glc_t), c AS MATERIALIZED (SELECT n, k FROM glc_c WHERE n = 1) SELECT count(*) FROM glc_t o JOIN w z ON z.id = o.id WHERE (SELECT k FROM c) = 6; }
step through	{ WITH w AS (SELECT id % 3 g FROM glc_t GROUP BY 1), c AS MATERIALIZED (SELECT max(n) m FROM glc_c), d AS MATERIALIZED (SELECT m FROM c) SELECT count(*) FROM w JOIN glc_t o ON o.id = w.g WHERE (SELECT m FROM d) > 0; }
step each	{ WITH w AS MATERIALIZED (SELECT id FROM glc_t), v(id) AS MATERIALIZED (SELECT 1) SELECT o.id, (SELECT sum(w.id) FROM w WHERE w.id = o.id) FROM glc_t o WHERE (SELECT id FROM v) = 1 AND o.id < 4 ORDER BY 1; }
step ins	{ WITH w AS MATERIALIZED (SELECT id FROM glc_t), c AS MATERIALIZED (SELECT n, k FROM glc_c WHERE n = 1) INSERT INTO glc_l SELECT o.id FROM glc_t o JOIN w z ON z.id = o.id WHERE (SELECT k FROM c) = 5; }
step group	{ WITH w AS MATERIALIZED (SELECT id % 3 g, sum(id) / count(*) av FROM glc_t GROUP BY 1), c AS MATERIALIZED (SELECT n, k FROM glc_c WHERE n = 1) SELECT count(*) FROM glc_t o JOIN w ON w.g = o.id WHERE (SELECT k FROM c) = 5; }
step avg	{ WITH w AS MATERIALIZED (SELECT id % 3 g, avg(id) av FROM glc_t GROUP BY 1), c AS MATERIALIZED (SELECT n, k FROM glc_c WHERE n = 1) SELECT count(*) FROM glc_t o JOIN w ON w.g = o.id WHERE (SELECT k FROM c) = 5; }
step sorted	{ WITH w AS MATERIALIZED (SELECT id, 6 / id av FROM glc_t ORDER BY id), c AS MATERIALIZED (SELECT n, k FROM glc_c WHERE n = 1) SELECT count(*) FROM glc_t o JOIN w ON w.id = o.id WHERE (SELECT k FROM c) = 5; }
step raises	{ WITH w AS MATERIALIZED (SELECT id % 3 g, sum(10 / (id - 7)) y FROM glc_t GROUP BY 1 ORDER BY 1), c AS MATERIALIZED (SELECT n, k FROM glc_c WHERE n = 1) SELECT o.id FROM glc_t o JOIN w ON w.g = o.id WHERE (SELECT k FROM c) = 6; }
step volatile	{ WITH w AS MATERIALIZED (SELECT id, random() r FROM glc_t), c AS MATERIALIZED (SELECT n, k FROM glc_c WHERE n = 1) SELECT count(*) FROM glc_t o JOIN w ON w.id = o.id WHERE (SELECT k FROM c) = 5; }
step first	{ WITH w AS MATERIALIZED (SELECT id FROM glc_t ORDER BY id LIMIT 2), c AS MATERIALIZED (SELECT n, k FROM glc_c WHERE n = 1) SELECT w.id FROM w WHERE (SELECT n FROM c) = 1 ORDER BY 1; }
step any	{ WITH w AS MATERIALIZED (SELECT id FROM glc_t LIMIT 40), c AS MATERIALIZED (SELECT n, k FROM glc_c WHERE n = 1) SELECT count(*) FROM glc_t o JOIN w ON w.id = o.id WHERE (SELECT n FROM c) = 1; }
step on		{ WITH w AS MATERIALIZED (SELECT DISTINCT ON (id % 3) id % 3 g, id FROM glc_t ORDER BY id % 3, id), c AS MATERIALIZED (SELECT n, k FROM glc_c WHERE n = 1) SELECT o.id FROM glc_t o JOIN w ON w.id = o.id WHERE (SELECT n FROM c) = 1 ORDER BY 1; }
step func	{ WITH w AS MATERIALIZED (SELECT i id FROM generate_series(1, 9) i), v AS MATERIALIZED (SELECT n, k FROM glc_c WHERE n = 1) SELECT count(*) FROM glc_t o JOIN w ON w.id = o.id WHERE (SELECT n FROM v) = 1; }
step win	{ WITH w AS MATERIALIZED (SELECT id, row_number() OVER (PARTITION BY id % 3 ORDER BY id) r FROM glc_t), v AS MATERIALIZED (SELECT n, k FROM glc_c WHERE n = 1) SELECT count(*) FROM glc_t o JOIN w ON w.id = o.id WHERE (SELECT n FROM v) = 1; }
step sum	{ WITH w AS MATERIALIZED (SELECT id, sum(id) OVER (ORDER BY id)::int r FROM glc_t), v AS MATERIALIZED (SELECT n, k FROM glc_c WHERE n = 1) SELECT count(*) FROM glc_t o JOIN w ON w.id = o.id WHERE (SELECT n FROM v) = 1; }
step inter	{ WITH w AS MATERIALIZED (SELECT id FROM glc_t INTERSECT SELECT n FROM glc_c), v AS MATERIALIZED (SELECT n, k FROM glc_c WHERE n = 1) SELECT count(*) FROM glc_t o JOIN w ON w.id = o.id WHERE (SELECT n FROM v) = 1; }
step srf	{ WITH w AS MATERIALIZED (SELECT id, generate_series(1, 2) s FROM glc_t), v AS MATERIALIZED (SELECT n, k FROM glc_c WHERE n = 1) SELECT count(*) FROM glc_t o JOIN w ON w.id = o.id WHERE (SELECT n FROM v) = 1; }
step vals	{ WITH w(id) AS MATERIALIZED (VALUES (1), (2), (40)), v AS MATERIALIZED (SELECT n, k FROM glc_c WHERE n = 1) SELECT count(*) FROM glc_t o JOIN w ON w.id = o.id WHERE (SELECT n FROM v) = 1; }
step sample	{ WITH w AS MATERIALIZED (SELECT id FROM glc_t TABLESAMPLE bernoulli (100)), v AS MATERIALIZED (SELECT n, k FROM glc_c WHERE n = 1) SELECT count(*) FROM glc_t o JOIN w ON w.id = o.id WHERE (SELECT n FROM v) = 1; }
step winraises	{ WITH w AS MATERIALIZED (SELECT id, sum(10 / (id - 7)) OVER (ORDER BY id) y FROM glc_t), v AS MATERIALIZED (SELECT n, k FROM glc_c WHERE n = 1) SELECT o.id FROM glc_t o JOIN w ON w.id = o.id WHERE (SELECT n FROM v) = 2; }
step log	{ SELECT count(*), sum(id) FROM glc_l; }
step join	{ WITH w AS MATERIALIZED (SELECT DISTINCT id % 3 g FROM glc_t) SELECT g FROM w WHERE EXISTS (SELECT FROM glc_p p JOIN glc_t c ON c.id % 5 = p.id) ORDER BY 1; }
step none	{ WITH w AS MATERIALIZED (SELECT DISTINCT id % 3 g FROM glc_t) SELECT g FROM w WHERE EXISTS (SELECT FROM glc_p p JOIN glc_t c ON c.id % 5 = p.id + 100) ORDER BY 1; }
step union	{ WITH w AS MATERIALIZED (SELECT id FROM glc_t WHERE id < 4 UNION SELECT id FROM glc_t WHERE id > 28) SELECT id FROM w WHERE EXISTS (SELECT FROM glc_p p JOIN glc_t c ON c.id % 5 = p.id) ORDER BY 1; }
step noraise	{ WITH w AS MATERIALIZED (SELECT DISTINCT 1 / (id - id) g FROM glc_t) SELECT g FROM w WHERE EXISTS (SELECT FROM glc_p p JOIN glc_t c ON c.id % 5 = p.id + 100); }
step mayraise	{ WITH w AS MATERIALIZED (SELECT DISTINCT 1 / (id - id) g FROM glc_t) SELECT g FROM w WHERE EXISTS (SELECT FROM glc_p p JOIN glc_t c ON c.id % 5 = p.id); }
step armstops	{ WITH w AS MATERIALIZED (SELECT id FROM glc_t WHERE 1 / (id - id) = 1 UNION SELECT n FROM glc_c) SELECT id FROM w WHERE (SELECT count(*) FROM (SELECT DISTINCT k FROM glc_c WHERE n = 1000) y) > 0; }
step armraises	{ WITH w AS MATERIALIZED (SELECT id FROM glc_t WHERE 1 / (id - id) = 1 UNION SELECT n FROM glc_c) SELECT id FROM w WHERE (SELECT count(*) FROM (SELECT DISTINCT k FROM glc_c WHERE n = 1) y) > 0; }
step top	{ WITH w AS MATERIALIZED (SELECT id FROM glc_t ORDER BY id LIMIT 7) SELECT b.id FROM glc_t b WHERE b.id IN (SELECT id FROM w) AND (SELECT max(b.id) FROM glc_t a JOIN glc_t b ON b.id = a.id % 5) > 5; }

permutation yes no through each group avg sorted raises volatile first any on func win sum inter srf vals sample winraises ins log
permutation join none union noraise mayraise armstops armraises top
