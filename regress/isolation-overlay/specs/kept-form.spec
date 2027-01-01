# A statement with a sub-select is planned in several forms, and the form that was the cheapest is kept for its next
# execution. A cursor over the kept form scrolls and names its row as one over the statement as written does, each time.

setup
{
 CREATE TABLE kfo_t (id int PRIMARY KEY, n int);
 CREATE TABLE kfo_u (t int, v int);
 INSERT INTO kfo_t SELECT g, 0 FROM generate_series(1, 300) g;
 INSERT INTO kfo_u SELECT g % 300 + 1, g FROM generate_series(1, 3000) g;
 ANALYZE kfo_t, kfo_u;
}

teardown { DROP TABLE kfo_t, kfo_u; }

session s
step cursor
{
 DO $$
 DECLARE c refcursor; r record; b record; k int;
 BEGIN
  OPEN c FOR EXECUTE 'SELECT id, (SELECT sum(v) FROM kfo_u WHERE t = id) FROM kfo_t';
  MOVE FORWARD 6 FROM c;
  FETCH c INTO r;
  UPDATE kfo_t SET n = n + 1 WHERE CURRENT OF c RETURNING id INTO k;
  FETCH PRIOR FROM c INTO b;
  RAISE NOTICE 'its own row: %, a row before it: %', k = r.id, b.id <> r.id;
 END $$;
}
step other { SELECT id, (SELECT sum(v) FROM kfo_u WHERE t = id) FROM kfo_t WHERE id IN (3, 5) ORDER BY id; }
step index { CREATE INDEX kfo_u_t ON kfo_u (t); ANALYZE kfo_u; }

permutation cursor cursor cursor other other index cursor other
