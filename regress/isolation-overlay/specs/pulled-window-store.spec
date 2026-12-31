# A WITH query with a window, read twice: the reader pulls it on demand, after a later grouping of the statement has
# taken its spill partitions, and the join under the window still reads its own hash table then.

setup
{
  CREATE TABLE item (id int PRIMARY KEY, k int);
  INSERT INTO item SELECT g, g % 17 FROM generate_series(1, 300) g;
  CREATE INDEX ON item (k);
  CREATE TABLE sale (id int PRIMARY KEY, item int, q int);
  INSERT INTO sale SELECT g, 1 + g * 7 % 300, g % 11 FROM generate_series(1, 700) g;
  CREATE TABLE part (id int, k int) PARTITION BY RANGE (id);
  CREATE TABLE part1 PARTITION OF part FOR VALUES FROM (0) TO (100);
  CREATE TABLE part2 PARTITION OF part FOR VALUES FROM (100) TO (1000);
  INSERT INTO part SELECT g, g % 9 FROM generate_series(1, 300) g;
  CREATE INDEX ON part (id);
  CREATE VIEW sold AS SELECT i.id, i.k, count(s.id) n FROM item i LEFT JOIN sale s ON s.item = i.id GROUP BY i.id;
}

setup { VACUUM ANALYZE item; }
setup { VACUUM ANALYZE sale; }
setup { VACUUM ANALYZE part; }

teardown
{
  DROP VIEW sold;
  DROP TABLE item, sale, part;
}

session s1
step empty
{
  WITH w AS (SELECT r.id, sum(r.k) OVER (ORDER BY r.id) FROM item o JOIN part r ON r.id = o.k
    WHERE 9 = (SELECT max(m.id) FROM (SELECT k id, sum(id)::int k FROM item GROUP BY k) m WHERE m.k = r.k))
  SELECT count(*), (SELECT count(*) FROM w) FROM w, item i WHERE 25 > (SELECT count(v.id) FROM sold v WHERE v.k = i.k);
}
step rows
{
  WITH w AS (SELECT r.id, sum(r.k) OVER (ORDER BY r.id) s FROM item o JOIN part r ON r.id = o.k
    WHERE 11 = (SELECT max(m.id) FROM (SELECT k id, count(id)::int - 10 k FROM item GROUP BY k) m WHERE m.k = r.k))
  SELECT count(*), sum(w.s), (SELECT max(s) FROM w) FROM w, item i WHERE 25 > (SELECT count(v.id) FROM sold v WHERE v.k = i.k);
}

permutation empty rows
