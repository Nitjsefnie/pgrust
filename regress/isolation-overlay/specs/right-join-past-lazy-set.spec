# A hash join that hands on rows after its probe (right, right semi, right anti) in a subquery, beside a filter of the outer row that asks
# a hashed subquery built on demand: its table is found at its place among the regions the statement reads.

setup
{
 CREATE TABLE rl_t (id int, g int);
 INSERT INTO rl_t SELECT i, i % 4 FROM generate_series(1, 9) i;
 CREATE TABLE rl_o (id int);
 INSERT INTO rl_o SELECT generate_series(1, 4);
 CREATE TABLE rl_b (id int);
 INSERT INTO rl_b SELECT generate_series(1, 1000);
}
setup		{ ANALYZE rl_t; ANALYZE rl_o; ANALYZE rl_b; }

teardown	{ DROP TABLE rl_t, rl_o, rl_b; }

session s1
setup		{ SET statement_timeout = '20s'; }
step anti	{ SET enable_nestloop = off; SET enable_mergejoin = off; SELECT q.id, l.id FROM (SELECT * FROM rl_t t WHERE EXISTS (SELECT t.id IN (SELECT 12 / t.id) OFFSET 0)) q CROSS JOIN LATERAL (SELECT a.id FROM rl_o a WHERE a.id + q.g > 0 AND NOT EXISTS (SELECT FROM rl_b b WHERE b.id = a.id + 2000) OFFSET 0) l ORDER BY 1, 2; }
step outer	{ SET enable_nestloop = off; SET enable_mergejoin = off; SELECT q.id, l.id, l.b FROM (SELECT * FROM rl_t t WHERE EXISTS (SELECT t.id IN (SELECT 12 / t.id) OFFSET 0)) q CROSS JOIN LATERAL (SELECT a.id, b.id AS b FROM rl_o a LEFT JOIN rl_b b ON b.id = a.id * 400 WHERE a.id + q.g > 2 OFFSET 0) l ORDER BY 1, 2; }
step semi	{ SET enable_nestloop = off; SET enable_mergejoin = off; SELECT q.id, EXISTS (SELECT FROM rl_o a WHERE a.id + q.g > 4 AND EXISTS (SELECT FROM rl_b b WHERE b.id = a.id)) FROM (SELECT * FROM rl_t t WHERE EXISTS (SELECT t.id IN (SELECT 12 / t.id) OFFSET 0)) q ORDER BY 1; }

permutation anti
permutation outer
permutation semi
