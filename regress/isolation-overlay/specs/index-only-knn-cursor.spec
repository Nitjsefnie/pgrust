# A cursor names its row, also over a GiST walk that reads the index alone: its nearest-first
# rows come back, and WHERE CURRENT OF finds the one last fetched.

setup
{
  CREATE TABLE near (id int, p point);
  INSERT INTO near SELECT g, CASE WHEN g % 7 = 0 THEN NULL ELSE point(g % 50, g % 31) END FROM generate_series(1, 900) g;
  CREATE INDEX near_p ON near USING gist (p) INCLUDE (id);
}

setup { VACUUM ANALYZE near; }

teardown
{
  DROP TABLE near;
}

session s1
setup       { SET enable_seqscan = off; SET enable_bitmapscan = off; }
step begin  { BEGIN; }
step open   { DECLARE q NO SCROLL CURSOR FOR SELECT id, p <-> point(3, 4.5) AS d FROM near WHERE p IS NOT NULL AND id % 3 = 0 ORDER BY p <-> point(3, 4.5); }
step two    { FETCH 2 FROM q; }
step mark   { UPDATE near SET id = -id WHERE CURRENT OF q; }
step marked { SELECT id, p FROM near WHERE id < 0; }
step undo   { ROLLBACK; }

permutation begin open two mark marked two undo
