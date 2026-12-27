# A union read again for every outer row, one arm of it with a subquery that reads a hash join's table for each of the arm's rows: every row of that arm
# comes back, under a nested loop and where nothing is kept in a Materialize.

setup
{
 CREATE TABLE uh_t (id int, x text, g int);
 INSERT INTO uh_t SELECT i, 'x' || i, i % 9 FROM generate_series(1, 20) i;
 CREATE TABLE uh_o (id int, x text);
 INSERT INTO uh_o VALUES (1, 'x1'), (2, 'x2'), (3, 'x3'), (12, 'x12');
}
setup		{ ANALYZE uh_t; ANALYZE uh_o; }

teardown	{ DROP TABLE uh_t, uh_o; }

session s1
setup		{ SET enable_mergejoin = off; SET enable_material = off; }
step semi	{ SELECT count(*), sum(o.id) FROM uh_t o WHERE EXISTS (SELECT FROM (SELECT a.id FROM uh_t a WHERE a.id = (SELECT b.id FROM uh_t b JOIN uh_o c ON b.id = c.id WHERE b.id >= a.id LIMIT 1) UNION ALL SELECT id FROM uh_t WHERE id < 0) u WHERE u.id >= o.id); }
step anti	{ SELECT count(*), sum(o.id) FROM uh_t o WHERE NOT EXISTS (SELECT FROM (SELECT a.id FROM uh_t a WHERE a.id = (SELECT b.id FROM uh_t b JOIN uh_o c ON b.id = c.id WHERE b.id >= a.id LIMIT 1) UNION ALL SELECT id FROM uh_t WHERE id < 0) u WHERE u.id >= o.id); }
step value	{ SELECT count(*), sum(o.id) FROM uh_t o WHERE EXISTS (SELECT FROM (SELECT a.id, (SELECT c.x FROM uh_t b JOIN uh_o c ON b.id = c.id WHERE b.id >= a.id LIMIT 1) x FROM uh_t a UNION ALL SELECT id, x FROM uh_o WHERE id < 0) u WHERE u.id >= o.id AND u.x IS NOT NULL); }
step deep	{ SELECT count(*), sum(o.id) FROM uh_t o WHERE EXISTS (SELECT FROM (SELECT a.id FROM uh_t a WHERE a.id = (SELECT d.id FROM uh_t d WHERE d.id >= (SELECT b.id FROM uh_t b JOIN uh_o c ON b.id = c.id WHERE b.id >= a.id LIMIT 1) LIMIT 1) UNION ALL SELECT id FROM uh_t WHERE id < 0) u WHERE u.id >= o.id); }

permutation semi anti value deep
