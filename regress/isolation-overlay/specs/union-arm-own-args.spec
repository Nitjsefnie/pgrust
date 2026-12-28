# A union's parts that call one subquery, each with a value of its own: a part's filter reads the subquery's answer for its own value.

setup
{
 CREATE TABLE ua_t (id int, g int);
 INSERT INTO ua_t SELECT i, i % 4 FROM generate_series(1, 9) i;
}
setup		{ ANALYZE ua_t; }

teardown	{ DROP TABLE ua_t; }

session s1
setup		{ SET statement_timeout = '20s'; }
step scalar	{ SELECT q.id, l.id AS l FROM ua_t q CROSS JOIN LATERAL (SELECT u.id FROM (SELECT q.id AS v UNION ALL SELECT 7) u(id) WHERE u.id <> (SELECT u.id)) l ORDER BY 1, 2; }
step notin	{ SELECT q.id, l.id AS l FROM ua_t q CROSS JOIN LATERAL (SELECT u.id FROM (SELECT q.id AS v UNION ALL SELECT 7) u(id) WHERE u.id NOT IN (SELECT u.id % 5)) l ORDER BY 1, 2; }
step exists	{ SELECT q.id FROM ua_t q WHERE EXISTS (SELECT FROM (SELECT q.id AS v UNION ALL SELECT 7) u(id) WHERE u.id <> (SELECT u.id)) ORDER BY 1; }
step table	{ SELECT q.id, count(*) FROM ua_t q CROSS JOIN LATERAL (SELECT u.id FROM (SELECT q.id AS v UNION ALL SELECT o.g FROM ua_t o) u(id) WHERE u.id NOT IN (SELECT u.id % 3)) l GROUP BY 1 ORDER BY 1; }

permutation scalar
permutation notin
permutation exists
permutation table
