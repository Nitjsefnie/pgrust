# A kept plan the compiled engine refuses runs by rows; the refusal is remembered, so its next executions do not compile
# it again. pgrust.gravity_lowerings counts the plans a session has compiled, refused ones among them; PostgreSQL has no
# such setting. Ten executions of the kept plan compile a few times at most, and so do ten statements after ten
# others that differ from them in their constants alone. No two constants of one text are equal: which are is part of
# what a refusal is kept by. Another session compiles them no more than that: what one saw refused is refused for all.

setup
{
 CREATE TABLE rfo_r (id int PRIMARY KEY, owner int);
 INSERT INTO rfo_r SELECT g, g % 10 FROM generate_series(1, 40) g;
 CREATE TABLE rfo_i (id int PRIMARY KEY, r int, pts int);
 INSERT INTO rfo_i SELECT g, g % 40 + 1, g % 9 FROM generate_series(1, 200) g;
 ANALYZE rfo_r, rfo_i;
 CREATE FUNCTION rfo_lowered(sqls text[]) RETURNS int LANGUAGE plpgsql AS $$
 DECLARE before int := current_setting('pgrust.gravity_lowerings', true); q text; n int;
 BEGIN
  FOREACH q IN ARRAY sqls LOOP EXECUTE q INTO n; END LOOP;
  RETURN current_setting('pgrust.gravity_lowerings', true)::int - before;
 END $$;
 CREATE FUNCTION rfo_text(k int) RETURNS text LANGUAGE sql AS $$
  SELECT 'SELECT i.id, '
   || (SELECT string_agg(format('coalesce((SELECT sum(x.pts) FILTER (WHERE x.id > %s) FROM rfo_i x WHERE x.id = i.id + %s), 0)', k * 100 + g, 20 + g), ' + ' ORDER BY g) FROM generate_series(1, 20) g)
   || format(' FROM rfo_i i JOIN (SELECT id FROM rfo_r WHERE owner = %s LIMIT 3) r ON r.id = i.r ORDER BY i.pts, i.id LIMIT 2 FOR UPDATE OF i', k % 10)
 $$;
 CREATE TABLE rfo_a (id int PRIMARY KEY);
 INSERT INTO rfo_a SELECT generate_series(1, 2000);
 CREATE TABLE rfo_p (id int PRIMARY KEY, a int, v int);
 INSERT INTO rfo_p SELECT i, i % 50 + 1, i FROM generate_series(1, 2000) i;
 CREATE TABLE rfo_b (LIKE rfo_p INCLUDING ALL);
 INSERT INTO rfo_b SELECT * FROM rfo_p;
 CREATE INDEX ON rfo_p (a);
 CREATE INDEX ON rfo_b (a);
 ANALYZE rfo_a, rfo_p, rfo_b;
 CREATE FUNCTION rfo_both(k int) RETURNS text LANGUAGE sql AS $$
  SELECT format('SELECT t.id, x.v FROM rfo_a t JOIN LATERAL (SELECT v FROM rfo_p WHERE a = t.id UNION ALL SELECT b.v FROM rfo_b b JOIN rfo_p p ON p.id = b.id WHERE b.a = t.id) x ON true WHERE t.id = %s', k)
 $$;
}

teardown
{
 DROP FUNCTION rfo_lowered(text[]), rfo_text(int), rfo_both(int);
 DROP TABLE rfo_i, rfo_r, rfo_a, rfo_p, rfo_b;
}

session s
setup
{
 SET plan_cache_mode = force_generic_plan;
 DO $$ BEGIN
  EXECUTE 'PREPARE rfo_q(int) AS SELECT i.id, '
   || (SELECT string_agg(format('coalesce((SELECT sum(x.pts) FILTER (WHERE x.id > %s) FROM rfo_i x WHERE x.id = i.id + %s), 0)', g, g), ' + ' ORDER BY g) FROM generate_series(1, 20) g)
   || ' FROM rfo_i i JOIN (SELECT id FROM rfo_r WHERE owner = $1 LIMIT 3) r ON r.id = i.r ORDER BY i.pts, i.id LIMIT 2 FOR UPDATE OF i';
 END $$;
}
step rows { EXECUTE rfo_q(3); }
step once { SELECT coalesce(rfo_lowered(array_fill('EXECUTE rfo_q(3)'::text, ARRAY[10])) < 5, true) AS refused_once; }
step texts
{
 SELECT coalesce(first > 0 AND later < 5, true) AS refused_once
 FROM (SELECT rfo_lowered((SELECT array_agg(rfo_text(k)) FROM generate_series(1, 10) k)) AS first,
              rfo_lowered((SELECT array_agg(rfo_text(k)) FROM generate_series(11, 20) k)) AS later OFFSET 0) n;
}
# refused in plan order too
step both
{
 SELECT coalesce(first > 0 AND later < 5, true) AS refused_once
 FROM (SELECT rfo_lowered((SELECT array_agg(rfo_both(k)) FROM generate_series(1, 10) k)) AS first,
              rfo_lowered((SELECT array_agg(rfo_both(k)) FROM generate_series(11, 20) k)) AS later OFFSET 0) n;
}
teardown { DEALLOCATE ALL; }

session n
step next
{
 SELECT coalesce(rfo_lowered((SELECT array_agg(rfo_text(k)) FROM generate_series(21, 30) k))
   + rfo_lowered((SELECT array_agg(rfo_both(k)) FROM generate_series(21, 30) k)) < 5, true) AS refused_before;
}

permutation rows once
permutation texts
permutation both
permutation texts both next
