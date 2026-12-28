# A WITH query whose rows are read later than its readers stand in the plan: by a hash build that waits for a union's first row, by a union below a nest
# loop, through a sort that is the probing side of an outer join, by a subquery called per row in another WITH query that nothing asks.

setup
{
 CREATE TABLE cl_t (id int, g int);
 INSERT INTO cl_t SELECT i, i % 4 FROM generate_series(1, 30) i;
 CREATE TABLE cl_x (id int PRIMARY KEY, g int);
 INSERT INTO cl_x SELECT * FROM cl_t;
 CREATE TABLE cl_p (id int, g int) PARTITION BY LIST (g);
 CREATE TABLE cl_p0 PARTITION OF cl_p FOR VALUES IN (0, 1);
 CREATE TABLE cl_p1 PARTITION OF cl_p DEFAULT;
 INSERT INTO cl_p SELECT * FROM cl_t;
 ANALYZE cl_t, cl_x, cl_p;
}
teardown	{ DROP TABLE cl_t, cl_x, cl_p; }

session s1
step begin	{ BEGIN; }
step open	{ DECLARE c CURSOR FOR WITH w AS (SELECT id, count(*)::int g FROM cl_t GROUP BY id) SELECT count(*) FROM (SELECT id, g FROM w WHERE g > 5 UNION ALL SELECT id, g FROM cl_t) a JOIN w b ON a.id = b.id; }
step fetch	{ FETCH 1 FROM c; }
step commit	{ COMMIT; }
step arms	{ WITH w AS (SELECT id, g FROM cl_t WHERE id < 1) SELECT count(a.id), count(b.id) FROM (SELECT id, g FROM w UNION ALL SELECT id, g FROM cl_t) a JOIN (SELECT id, g FROM w UNION SELECT id, g FROM cl_x) b ON a.id = b.id; }
step hash	{ SET enable_mergejoin = off; SET enable_nestloop = off; }
step sorted	{ WITH w AS MATERIALIZED (SELECT DISTINCT id, g FROM cl_t WHERE id < 20) SELECT count(*), count(b.id), sum(b.g) FROM cl_t a LEFT JOIN (SELECT id, g FROM w ORDER BY g) b ON a.id = b.id; }
step absent	{ WITH w AS MATERIALIZED (SELECT DISTINCT id, g FROM cl_t WHERE id < 20) SELECT count(*), min(id) FROM cl_t a WHERE NOT EXISTS (SELECT FROM (SELECT id, g FROM w ORDER BY g) b WHERE a.id = b.id); }
step nest	{ SET enable_hashjoin = off; SET enable_mergejoin = off; SET enable_nestloop = on; }
step inner	{ WITH w AS (SELECT id, count(*)::int g FROM cl_t WHERE id % 2 = 0 GROUP BY 1) SELECT count(*) FROM (SELECT DISTINCT g FROM w) a JOIN (SELECT id, g FROM cl_x WHERE id < 0 UNION ALL SELECT id, g FROM w UNION ALL SELECT id, g FROM w) b ON a.g = b.id - 1; }
step second	{ WITH w AS MATERIALIZED (SELECT id, g FROM cl_t ORDER BY id LIMIT 1), v AS MATERIALIZED (SELECT id, g FROM w WHERE EXISTS (SELECT)) SELECT count(*) FROM (SELECT g FROM w GROUP BY 1) a JOIN (SELECT id, g FROM v UNION ALL SELECT id, g FROM v) b ON a.g = b.id; }
step reset	{ RESET ALL; }
step unasked	{ WITH w AS (SELECT id, g FROM cl_t ORDER BY g, id LIMIT 3), v AS MATERIALIZED (SELECT a.id, (SELECT count(*) FROM w b WHERE b.id = a.id) c FROM cl_t a ORDER BY 2) SELECT count(o.id) FROM cl_t o WHERE o.id = 1 AND o.id = 2 AND (SELECT count(*) FROM v WHERE v.id = o.id) > 0; }
step twice	{ WITH w AS (SELECT id, g FROM cl_p ORDER BY g, id LIMIT 3), v AS MATERIALIZED (SELECT a.id, (SELECT count(*) FROM w b WHERE b.id = a.id) c FROM cl_t a ORDER BY 2) SELECT count(*), sum(b.c) FROM v a JOIN v b ON a.id = b.id; }

permutation begin open fetch commit arms
permutation hash sorted absent
permutation nest inner second reset
permutation unasked
permutation twice
