# A WITH query that ends in a sort or a DISTINCT and that only a subquery called per row reads, where no row calls it: it does not run, so it neither raises nor
# takes a number from a sequence. And one that raises is read twice: the second reader raises the same error.

setup
{
 CREATE TABLE na_t (id int, g int);
 INSERT INTO na_t SELECT i, i % 4 FROM generate_series(1, 30) i;
 CREATE TABLE na_c AS SELECT * FROM na_t WHERE id < 16;
 CREATE SEQUENCE na_s;
 ANALYZE na_t, na_c;
}
teardown	{ DROP TABLE na_t, na_c; DROP SEQUENCE na_s; }

session s1
step scalar	{ WITH w AS MATERIALIZED (SELECT 10 / (id - 5) id FROM na_t ORDER BY 1) SELECT a.id, (SELECT max(id) FROM w WHERE w.id < a.id) FROM na_t a WHERE g = 77; }
step distinct	{ WITH w AS MATERIALIZED (SELECT DISTINCT 10 / (id - 5) id FROM na_t) SELECT a.id FROM na_t a WHERE a.id > 99 AND (SELECT count(*) FROM w WHERE w.id = a.id) > 0; }
step lateral	{ WITH w AS MATERIALIZED (SELECT id FROM na_t ORDER BY 10 / (id - 5)) SELECT a.id, l.* FROM na_t a LEFT JOIN LATERAL (SELECT max(id) m FROM w WHERE w.id < a.id) l ON true WHERE g = 77; }
step inside	{ SELECT a.id, (WITH w AS MATERIALIZED (SELECT 10 / (id - 5) id FROM na_t ORDER BY 1) SELECT max(id) FROM w WHERE w.id < a.id) FROM na_t a WHERE g = 77; }
step number	{ WITH w AS MATERIALIZED (SELECT nextval('na_s') id FROM na_t ORDER BY 1) SELECT a.id, (SELECT max(id) FROM w WHERE w.id < a.id) FROM na_t a WHERE g = 77; }
step taken	{ SELECT is_called FROM na_s; }
step asked	{ WITH w AS MATERIALIZED (SELECT 10 / (id - 5) id FROM na_t ORDER BY 1) SELECT a.id, (SELECT max(id) FROM w WHERE w.id < a.id) FROM na_t a WHERE g = 1; }
step rows	{ WITH w AS MATERIALIZED (SELECT 10 / id id FROM na_t ORDER BY 1) SELECT a.id, (SELECT max(id) FROM w WHERE w.id < a.id), (SELECT count(*) FROM w WHERE w.id = a.id) FROM na_t a WHERE id < 5 ORDER BY 1; }
step hash	{ SET enable_mergejoin = off; SET enable_nestloop = off; }
step twice	{ WITH w AS MATERIALIZED (SELECT 10 / (id - 1) y, id, g FROM na_t WHERE id < 9 ORDER BY id, g LIMIT 40) SELECT w.g FROM na_c t JOIN w ON w.y = t.id WHERE t.id < (SELECT max(id) FROM w); }

permutation scalar distinct lateral inside number taken asked rows
permutation hash twice
