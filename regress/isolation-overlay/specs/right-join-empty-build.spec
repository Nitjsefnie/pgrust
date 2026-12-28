# A correlated subquery over a right or full hash join finds no row where this outer row leaves the hashed side empty, not the rows the
# outer row before left behind; a row security policy hides what it has to.

setup
{
 CREATE TABLE re_a (id int PRIMARY KEY, tier int);
 INSERT INTO re_a SELECT i, CASE WHEN i % 3 = 0 THEN 9 ELSE 1 END FROM generate_series(1, 12) i;
 CREATE TABLE re_o (id int PRIMARY KEY, tier int, note text);
 INSERT INTO re_o SELECT i, i % 5, 'order ' || i FROM generate_series(1, 400) i;
 CREATE TABLE re_i (id int PRIMARY KEY, ord int, price int);
 INSERT INTO re_i SELECT i, i % 4000, i % 97 FROM generate_series(1, 40000) i;
 CREATE ROLE regress_re_reader;
 GRANT SELECT ON re_a, re_o, re_i TO regress_re_reader;
 ALTER TABLE re_a ENABLE ROW LEVEL SECURITY;
 CREATE POLICY p ON re_a USING ((SELECT o.note FROM re_o o LEFT JOIN re_i i ON i.ord = o.id AND i.id < 3000 WHERE o.tier >= re_a.tier ORDER BY i.price DESC NULLS LAST, o.id LIMIT 1) IS NOT NULL);
}
setup		{ VACUUM ANALYZE re_o; }
setup		{ VACUUM ANALYZE re_i; }
setup		{ VACUUM ANALYZE re_a; }

teardown	{ DROP TABLE re_a, re_o, re_i; DROP ROLE regress_re_reader; }

session s1
setup		{ SET statement_timeout = '60s'; SET enable_nestloop = off; SET enable_mergejoin = off; }
step left	{ SELECT a.id, (SELECT o.note FROM re_o o LEFT JOIN re_i i ON i.ord = o.id AND i.id < 3000 WHERE o.tier >= a.tier ORDER BY i.price DESC NULLS LAST, o.id LIMIT 1) FROM re_a a ORDER BY 1; }
step full	{ SELECT a.id, (SELECT o.note FROM (SELECT * FROM re_o WHERE tier >= a.tier) o FULL JOIN (SELECT * FROM re_i WHERE id < 0) i ON i.ord = o.id ORDER BY i.price DESC NULLS LAST, o.id LIMIT 1) FROM re_a a ORDER BY 1; }
step policy	{ SET ROLE regress_re_reader; SELECT id FROM re_a ORDER BY 1; RESET ROLE; }

permutation left
permutation full
permutation policy
