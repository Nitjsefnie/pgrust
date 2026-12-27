# A hash join that hands on the rows of its hashed side (Hash Right Semi, Hash Right Anti), first in a correlated subquery, and nothing in it that changes
# with the outer row: every outer row reads the same rows of it, not the first one alone.

setup
{
 CREATE TABLE km_t (id int, x text, g int);
 INSERT INTO km_t SELECT i, 'x' || i % 7, i % 4 FROM generate_series(1, 20) i;
 CREATE TABLE km_b (id int, x text);
 INSERT INTO km_b SELECT i, 'x' || i % 7 FROM generate_series(1, 20) i;
 CREATE TABLE km_p (id int, x text, g int) PARTITION BY RANGE (id);
 CREATE TABLE km_p1 PARTITION OF km_p FOR VALUES FROM (1) TO (8);
 CREATE TABLE km_p2 PARTITION OF km_p FOR VALUES FROM (8) TO (100);
 INSERT INTO km_p SELECT * FROM km_t;
 CREATE TABLE km_h (id int, g int);
 INSERT INTO km_h SELECT i % 30, i % 4 FROM generate_series(1, 3000) i;
}
setup		{ ANALYZE km_t; ANALYZE km_b; ANALYZE km_p; ANALYZE km_h; }

teardown	{ DROP TABLE km_t, km_b, km_p, km_h; }

session s1
setup		{ SET enable_mergejoin = off; SET enable_indexscan = off; }
step semi	{ SELECT count(*), sum(a.id) FROM km_t a WHERE a.id NOT IN (SELECT c.id FROM km_b b LEFT JOIN km_p c ON c.x = b.x WHERE c.id = a.id AND b.id IN (SELECT id FROM km_h WHERE g = 2 AND id < 5) OFFSET 0); }
step anti	{ SELECT count(*), sum(a.id) FROM km_t a WHERE a.id NOT IN (SELECT c.id FROM km_b b LEFT JOIN km_p c ON c.x = b.x WHERE c.id = a.id AND NOT EXISTS (SELECT FROM km_h h WHERE h.id = b.id AND h.id < 16) OFFSET 0); }
step semi2	{ SELECT count(*), sum(a.id) FROM km_t a WHERE NOT EXISTS (SELECT c.id FROM km_b b LEFT JOIN km_p c ON c.x = b.x WHERE c.id = a.id AND b.id IN (SELECT id FROM km_h WHERE g = 2 AND id < 5) OFFSET 0) OR a.id < 0; }
step anti2	{ SELECT count(*), sum(a.id) FROM km_t a WHERE a.id NOT IN (SELECT c.id FROM km_b b LEFT JOIN km_p c ON c.x = b.x WHERE c.id = a.id AND b.id > 0 AND NOT EXISTS (SELECT FROM km_h h WHERE h.id = b.id AND h.id < 16 AND h.g < 3) OFFSET 0); }
step nohash	{ SET enable_hashagg = off; SET enable_hashjoin = on; SET enable_material = off; }

permutation semi anti semi2 anti2 nohash semi anti semi2 anti2
