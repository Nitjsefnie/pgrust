# A subquery that runs again for every outer row and joins an aggregate that runs once (by a nested loop from a table never analyzed): the
# aggregate's rows are read at every outer row, also after the subquery's own memory was handed out again.

setup
{
 CREATE TABLE kf_t (id int, g int);
 INSERT INTO kf_t SELECT i, i % 4 + 1 FROM generate_series(1, 20) i;
 CREATE TABLE kf_c (id int, x text, n numeric(10,2), g int) USING pgrcolumnar;
 INSERT INTO kf_c SELECT i, 'x', i, i FROM generate_series(1, 20) i;
 CREATE TABLE kf_n (id int, t text);
 INSERT INTO kf_n SELECT i, repeat('n' || i, 40) FROM generate_series(1, 20) i;
}
setup		{ ANALYZE kf_t; ANALYZE kf_n; }

teardown	{ DROP TABLE kf_t, kf_c, kf_n; }

session s1
step except	{ SELECT (SELECT string_agg(v::text, ' ') FROM (SELECT (SELECT count(*) FROM (SELECT q1.id FROM kf_t q1 WHERE q1.id <> oo.k EXCEPT SELECT q2.id FROM kf_c q2 JOIN (SELECT DISTINCT id FROM kf_t) y ON y.id = q2.id)) v FROM kf_t oo(k))) AS n; }
step union	{ SELECT (SELECT string_agg(v::text, ' ') FROM (SELECT (SELECT count(*) FROM (SELECT id FROM kf_c WHERE id < 3 UNION SELECT q2.id FROM kf_c q2 JOIN (SELECT DISTINCT id FROM kf_t) y ON y.id = q2.id WHERE q2.id <> oo.k)) v FROM kf_t oo(k))) AS n; }
step intersect	{ SELECT (SELECT string_agg(v::text, ' ') FROM (SELECT (SELECT count(*) FROM (SELECT q1.id FROM kf_t q1 WHERE q1.id <> oo.k INTERSECT SELECT q2.id FROM kf_c q2 JOIN (SELECT DISTINCT id FROM kf_t) y ON y.id = q2.id)) v FROM kf_t oo(k))) AS n; }
step text	{ SELECT (SELECT string_agg(v::text, ' ') FROM (SELECT (SELECT sum(length(m)) FROM (SELECT q1.t AS m FROM kf_n q1 WHERE q1.id <> oo.k EXCEPT SELECT y.m FROM kf_c q2 JOIN (SELECT id, max(t) AS m FROM kf_n GROUP BY id) y ON y.id = q2.id AND q2.id < 9)) v FROM kf_t oo(k))) AS n; }
step direct	{ SELECT k, (SELECT count(*) FROM (SELECT q1.id FROM kf_t q1 WHERE q1.id <> oo.k EXCEPT SELECT q2.id FROM kf_c q2 JOIN (SELECT DISTINCT id FROM kf_t) y ON y.id = q2.id)) AS n FROM kf_t oo(k) ORDER BY 1; }

permutation except union intersect text direct
