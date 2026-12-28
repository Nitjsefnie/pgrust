# A WITH query read inside the set of a hashed NOT IN that is built at its first probe, and by something outside that set too: it was filled ahead of its
# readers, and the statement refused.

setup
{
 CREATE TABLE cs_t (id int, g int);
 INSERT INTO cs_t SELECT i, i % 7 FROM generate_series(1, 60) i;
 ANALYZE cs_t;
}
teardown	{ DROP TABLE cs_t; }

session s1
step win	{ WITH w AS MATERIALIZED (SELECT g id, id g FROM cs_t), r AS (SELECT (row_number() OVER (PARTITION BY g % 5 ORDER BY g))::int n FROM w WHERE g < 20) SELECT count(*), sum(a.g) FROM w a WHERE a.g NOT IN (SELECT n FROM r WHERE n IS NOT NULL); }
step sets	{ WITH w AS MATERIALIZED (SELECT g id, id g FROM cs_t) SELECT count(*), sum(a.id) FROM cs_t a WHERE a.id NOT IN (SELECT id FROM w WHERE id IS NOT NULL GROUP BY id) AND a.id NOT IN (SELECT id + 9 FROM w WHERE id IS NOT NULL GROUP BY id); }
step arms	{ WITH w AS (SELECT id, g FROM cs_t WHERE id < 40 INTERSECT SELECT g, g FROM cs_t) SELECT count(*) FROM cs_t a WHERE a.id NOT IN (SELECT id FROM (SELECT g id, count(*)::int g FROM w GROUP BY g UNION ALL SELECT id, g FROM cs_t WHERE id % 2 = 0) z WHERE id IS NOT NULL) AND a.id NOT IN (SELECT id FROM (SELECT g id, count(*)::int g FROM w GROUP BY g UNION ALL SELECT id, g FROM cs_t WHERE id < 9) z WHERE id IS NOT NULL); }

permutation win sets arms
