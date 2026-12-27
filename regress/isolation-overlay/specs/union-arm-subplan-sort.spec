# A union a nested loop reads again for every outer row, one arm of it with a subquery that sorts, groups or aggregates for each of the arm's rows: every row
# of that arm comes back. With one outer row at the default settings, and with more where nothing is kept in a Materialize.

setup
{
 CREATE TABLE us_t (id int, x text, g int);
 INSERT INTO us_t SELECT i, 'x' || i % 5, i % 9 FROM generate_series(1, 20) i;
 CREATE TABLE us_one (id int, g int);
 INSERT INTO us_one VALUES (5, 5);
}
setup		{ ANALYZE us_t; ANALYZE us_one; }

teardown	{ DROP TABLE us_t, us_one; }

session s1
setup		{ SET enable_hashjoin = off; SET enable_mergejoin = off; }
step one	{ SELECT o.id FROM us_one o WHERE EXISTS (SELECT FROM (SELECT a.id FROM us_t a WHERE a.id = (SELECT b.id FROM us_t b WHERE b.id >= a.id ORDER BY 1 LIMIT 1) UNION ALL SELECT id FROM us_t WHERE id < 0) u WHERE u.id >= o.id); }
step nomat	{ SET enable_material = off; }
step semi	{ SELECT count(*), sum(o.id) FROM us_t o WHERE EXISTS (SELECT FROM (SELECT a.id FROM us_t a WHERE a.id = (SELECT b.id FROM us_t b WHERE b.id >= a.id ORDER BY 1 LIMIT 1) UNION ALL SELECT id FROM us_t WHERE id < 0) u WHERE u.id > o.id); }
step anti	{ SELECT count(*), sum(o.id) FROM us_t o WHERE NOT EXISTS (SELECT FROM (SELECT id FROM us_t WHERE id < 3 UNION ALL SELECT a.id FROM us_t a WHERE a.x = (SELECT b.x FROM us_t b WHERE b.g >= a.g ORDER BY b.x DESC LIMIT 1)) u WHERE u.id > o.id); }
step left	{ SELECT count(*), sum(o.id), sum(u.id) FROM us_t o LEFT JOIN (SELECT a.id FROM us_t a WHERE a.id = (SELECT b.id FROM us_t b WHERE b.id >= a.id ORDER BY 1 LIMIT 1) UNION ALL SELECT id FROM us_t WHERE id < 3) u ON o.id > u.id; }
step sorted	{ SELECT count(*), sum(o.id) FROM (SELECT * FROM us_t ORDER BY g, id LIMIT 9) o WHERE EXISTS (SELECT FROM (SELECT a.x FROM us_t a WHERE a.id = (SELECT b.id FROM us_t b WHERE b.id >= a.id ORDER BY b.x, b.id LIMIT 1) UNION ALL SELECT x FROM us_t WHERE id < 0) u WHERE u.x >= o.x); }
step agg	{ SELECT count(*), sum(o.id) FROM us_t o WHERE EXISTS (SELECT FROM (SELECT a.id FROM us_t a WHERE a.id = (SELECT min(b.id) FROM us_t b WHERE b.id >= a.id) UNION ALL SELECT id FROM us_t WHERE id < 0) u WHERE u.id > o.id); }
step group	{ SELECT count(*), sum(o.id) FROM us_t o WHERE EXISTS (SELECT FROM (SELECT a.id FROM us_t a WHERE a.g = (SELECT b.g FROM us_t b WHERE b.g = a.g GROUP BY b.g) UNION ALL SELECT id FROM us_t WHERE id < 0) u WHERE u.id > o.id); }

permutation one nomat semi anti left sorted agg group
