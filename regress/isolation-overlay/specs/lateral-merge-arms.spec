# A lateral or correlated subquery whose UNION ALL is merged by a sort key, one part a sorted subquery or a sorted WITH query: each part's
# sorted rows are read again for every outer row.

setup
{
 CREATE TABLE lm_t (id int);
 INSERT INTO lm_t SELECT i FROM generate_series(1, 6) i;
}
setup		{ ANALYZE lm_t; }

teardown	{ DROP TABLE lm_t; }

session s1
step sub	{ SELECT * FROM (VALUES (1), (2)) o(k), LATERAL (SELECT * FROM ((SELECT id FROM lm_t ORDER BY id OFFSET 0) UNION ALL SELECT id FROM lm_t ORDER BY 1 LIMIT 3) q WHERE o.k > 0 OFFSET 0) q; }
step both	{ SELECT * FROM (VALUES (1), (2), (3)) o(k), LATERAL (SELECT * FROM ((SELECT id FROM lm_t ORDER BY id OFFSET 1) UNION ALL (SELECT id + 1 FROM lm_t ORDER BY 1 OFFSET 0) ORDER BY 1 LIMIT 4) q WHERE q.id > o.k OFFSET 0) q; }
step cte	{ SELECT * FROM (VALUES (1), (2)) o(k), LATERAL (WITH a AS MATERIALIZED (SELECT id FROM lm_t ORDER BY id) SELECT id FROM a UNION ALL SELECT id FROM lm_t ORDER BY 1 LIMIT o.k) q; }
step outercte	{ WITH a AS MATERIALIZED (SELECT id FROM lm_t ORDER BY id) SELECT * FROM (VALUES (1), (2)) o(k), LATERAL (SELECT id FROM a UNION ALL SELECT id FROM lm_t ORDER BY 1 LIMIT o.k) q; }
step scalar	{ SELECT o.id, (SELECT sum(id) FROM ((SELECT id FROM lm_t ORDER BY id OFFSET 0) UNION ALL SELECT id FROM lm_t ORDER BY 1 LIMIT 5) q WHERE q.id < o.id) AS n FROM lm_t o ORDER BY 1; }
step once	{ (SELECT id FROM lm_t ORDER BY id OFFSET 0) UNION ALL SELECT id FROM lm_t ORDER BY 1 LIMIT 3; }

permutation sub both cte outercte scalar once
