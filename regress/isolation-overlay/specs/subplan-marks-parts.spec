# A hash join in a subquery that runs for every outer row, over a hashed side it keeps: the scans of a partitioned table, or the arms of a UNION
# ALL, mark the hashed rows they match one after the other, and the join hands on the rows that none of them marked, or that one did.

setup
{
 CREATE TABLE mp_a (id int, g int) PARTITION BY RANGE (id);
 CREATE TABLE mp_a1 PARTITION OF mp_a FOR VALUES FROM (1) TO (11);
 CREATE TABLE mp_a2 PARTITION OF mp_a FOR VALUES FROM (11) TO (21);
 CREATE TABLE mp_a3 PARTITION OF mp_a FOR VALUES FROM (21) TO (1000);
 INSERT INTO mp_a SELECT i, i % 4 FROM generate_series(1, 300) i;
 CREATE TABLE mp_b (id int, g int);
 INSERT INTO mp_b SELECT i * 4, i % 4 FROM generate_series(0, 12) i;
 CREATE TABLE mp_o (n int, k int);
 INSERT INTO mp_o SELECT i, i * 8 FROM generate_series(1, 4) i;
}
setup		{ ANALYZE mp_a; ANALYZE mp_b; ANALYZE mp_o; }

teardown	{ DROP TABLE mp_a, mp_b, mp_o; }

session s1
setup		{ SET enable_mergejoin = off; SET enable_nestloop = off; }
step full	{ SELECT n, l.* FROM mp_o o, LATERAL (SELECT count(*), count(a), count(b), sum(b.id) FROM mp_a a FULL JOIN mp_b b ON a.id = b.id WHERE b.id IS DISTINCT FROM o.k) l ORDER BY n; }
step right	{ SELECT n, l.* FROM mp_o o, LATERAL (SELECT count(*), count(a), count(b), sum(b.id) FROM mp_a a RIGHT JOIN mp_b b ON a.id = b.id WHERE a.id IS DISTINCT FROM o.k) l ORDER BY n; }
step outer	{ SELECT n, l.* FROM mp_o o, LATERAL (SELECT count(*), count(a), count(b), sum(b.id) FROM (SELECT * FROM mp_a WHERE id <> o.k) a RIGHT JOIN mp_b b ON a.id = b.id) l ORDER BY n; }
step anti	{ SELECT n, l.* FROM mp_o o, LATERAL (SELECT count(*), sum(b.id) FROM mp_b b WHERE NOT EXISTS (SELECT FROM mp_a a WHERE a.id = b.id AND a.id <> o.k)) l ORDER BY n; }
step semi	{ SELECT n, l.* FROM mp_o o, LATERAL (SELECT count(*), sum(b.id) FROM mp_b b WHERE EXISTS (SELECT FROM mp_a a WHERE a.id = b.id AND a.id <> o.k)) l ORDER BY n; }
step union	{ SELECT n, l.* FROM mp_o o, LATERAL (SELECT count(*), sum(b.id) FROM (SELECT id FROM mp_a1 UNION ALL SELECT id FROM mp_a2 UNION ALL SELECT id FROM mp_a3) a RIGHT JOIN mp_b b ON a.id = b.id WHERE a.id IS NULL AND b.id <> o.k * 6) l ORDER BY n; }
step rows	{ SELECT n, l.id FROM mp_o o, LATERAL (SELECT b.id FROM mp_a a FULL JOIN mp_b b ON a.id = b.id WHERE a.id IS NULL AND b.id IS DISTINCT FROM o.k OFFSET 0) l WHERE n < 3 ORDER BY 1, 2; }

permutation full right outer anti semi union rows
