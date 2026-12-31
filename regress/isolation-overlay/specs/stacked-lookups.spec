# Chains of nested loops over Memoize nodes, as a list view with its lookup names makes: each Memoize hands rows on at a miss and
# at a hit, a LEFT JOIN at its NULL-extended row too. The keys are NULL, missing, unique and double.

setup
{
  CREATE TABLE sl_t (id int PRIMARY KEY, r1 int, r2 int, r3 int, r4 int, r5 int, r6 int, r7 int, r8 int, v text);
  INSERT INTO sl_t SELECT g, g%30+1, nullif(g*2%30, 4), g*3%30+1, g*5%37, g%7, g*7%30+1, g%11, g%30+1, 'v'||g FROM generate_series(1,3000) g;
  DO $$ BEGIN FOR i IN 1..8 LOOP
    EXECUTE format('CREATE TABLE sl_%s (id int, p int, v text)', i);
    EXECUTE format('INSERT INTO sl_%s SELECT g, nullif(g*3%%30, 9), nullif(''n%s-''||g, ''n%s-7'') FROM generate_series(1,30) g', i, i, i);
    IF i IN (2, 5) THEN EXECUTE format('INSERT INTO sl_%s SELECT g, g, ''twin''||g FROM generate_series(3,30,4) g', i); END IF;
    EXECUTE format('CREATE INDEX ON sl_%s (id)', i);
  END LOOP; END $$;
  ANALYZE sl_t, sl_1, sl_2, sl_3, sl_4, sl_5, sl_6, sl_7, sl_8;
}

teardown
{
  DROP TABLE sl_t, sl_1, sl_2, sl_3, sl_4, sl_5, sl_6, sl_7, sl_8;
}

session s1
setup
{
  SET enable_hashjoin = off; SET enable_mergejoin = off; SET enable_material = off; SET enable_seqscan = off;
  SET max_parallel_workers_per_gather = 0; SET statement_timeout = '20s';
}
step left7
{
  SELECT t.id, a.v, b.v, c.v, d.v, e.v, f.v, g.v
  FROM sl_t t LEFT JOIN sl_1 a ON a.id=t.r1 LEFT JOIN sl_2 b ON b.id=t.r2 LEFT JOIN sl_3 c ON c.id=t.r3 LEFT JOIN sl_4 d ON d.id=t.r4
    LEFT JOIN sl_5 e ON e.id=t.r5 LEFT JOIN sl_6 f ON f.id=t.r6 LEFT JOIN sl_7 g ON g.id=t.r7
  ORDER BY t.id, b.v, e.v LIMIT 12 OFFSET 25;
}
step inner7
{
  SELECT count(*), count(b.v), max(c.v), min(e.v), sum(length(g.v))
  FROM sl_t t JOIN sl_1 a ON a.id=t.r1 JOIN sl_2 b ON b.id=t.r2 JOIN sl_3 c ON c.id=t.r3 JOIN sl_4 d ON d.id=t.r4
    JOIN sl_5 e ON e.id=t.r5 JOIN sl_6 f ON f.id=t.r6 JOIN sl_7 g ON g.id=t.r7;
}
step mixed7
{
  SELECT t.id%3 AS k, count(*), count(b.v), count(d.v), max(e.v), count(g.v)
  FROM sl_t t JOIN sl_1 a ON a.id=t.r1 LEFT JOIN sl_2 b ON b.id=a.p LEFT JOIN sl_3 c ON c.id=b.p AND c.v IS NOT NULL JOIN sl_4 d ON d.id=t.r4
    LEFT JOIN sl_5 e ON e.id=c.p LEFT JOIN sl_6 f ON f.id=t.r6 LEFT JOIN sl_7 g ON g.id=f.p
  WHERE EXISTS (SELECT 1 FROM sl_8 h WHERE h.id=t.r8) GROUP BY 1 ORDER BY 1;
}
step top8
{
  SELECT t.id, a.v, b.v, c.v, d.v, e.v, f.v, g.v, h.v FROM sl_t t
    LEFT JOIN LATERAL (SELECT v FROM sl_1 x WHERE x.id=t.r1 ORDER BY v DESC LIMIT 1) a ON true
    LEFT JOIN LATERAL (SELECT v FROM sl_2 x WHERE x.id=t.r2 ORDER BY v DESC LIMIT 1) b ON true
    LEFT JOIN LATERAL (SELECT v FROM sl_3 x WHERE x.id=t.r3 ORDER BY v DESC LIMIT 1) c ON true
    LEFT JOIN LATERAL (SELECT v FROM sl_4 x WHERE x.id=t.r4 ORDER BY v DESC LIMIT 1) d ON true
    LEFT JOIN LATERAL (SELECT v FROM sl_5 x WHERE x.id=t.r5 ORDER BY v DESC LIMIT 1) e ON true
    LEFT JOIN LATERAL (SELECT v FROM sl_6 x WHERE x.id=t.r6 ORDER BY v DESC LIMIT 1) f ON true
    LEFT JOIN LATERAL (SELECT v FROM sl_7 x WHERE x.id=t.r7 ORDER BY v DESC LIMIT 1) g ON true
    LEFT JOIN LATERAL (SELECT v FROM sl_8 x WHERE x.id=t.r8 ORDER BY v DESC LIMIT 1) h ON true
  WHERE t.id < 9 ORDER BY t.id;
}
step pieces
{
  BEGIN;
  DECLARE sl_c CURSOR FOR SELECT t.id, a.v, b.v, e.v, f.v FROM sl_t t LEFT JOIN sl_1 a ON a.id=t.r1 JOIN sl_2 b ON b.id=t.r2
    LEFT JOIN sl_5 e ON e.id=t.r5 LEFT JOIN sl_6 f ON f.id=t.r6 WHERE t.id BETWEEN 31 AND 45;
  FETCH 1 FROM sl_c; FETCH 2 FROM sl_c; FETCH 1 FROM sl_c; FETCH 3 FROM sl_c; FETCH ALL FROM sl_c;
  COMMIT;
}
step lockrows
{
  SELECT t.id, t.v, a.v, b.v, e.v, f.v FROM sl_t t LEFT JOIN sl_1 a ON a.id=t.r1 LEFT JOIN sl_2 b ON b.id=t.r2
    LEFT JOIN sl_5 e ON e.id=t.r5 LEFT JOIN sl_6 f ON f.id=t.r6 WHERE t.id < 8 ORDER BY t.id, e.v FOR UPDATE OF t;
}
step write
{
  UPDATE sl_t t SET v = t.v||'/'||a.v||'/'||b.v||'/'||f.v FROM sl_1 a, sl_2 b, sl_6 f
    WHERE a.id=t.r1 AND b.id=t.r2 AND f.id=t.r6 AND t.id < 6 RETURNING t.id, t.v;
}

session s2
step hold	{ BEGIN; UPDATE sl_t SET v = v||'+', r1 = CASE id WHEN 3 THEN 9 ELSE r1 END WHERE id IN (3, 5); }
step free	{ COMMIT; }

permutation left7 inner7 mixed7 top8 pieces
permutation hold lockrows free
permutation hold write free
