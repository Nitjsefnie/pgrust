# A kept plan the compiled engine refuses runs by rows; the refusal is remembered, so its next execution does not
# compile it again. Ten executions of the kept plan take about as long as ten that are sent to the rows at once
# (pgrust.gravity_admit = shape): the statement reads a few rows and its text is long, so a compile is most of its time.
# A statement sent again with other constants keeps its refusal too: ten of them against ten sent to the rows at once. No
# two constants of one text are equal: which are is part of what a refusal is kept by.

setup
{
 CREATE TABLE rfo_r (id int PRIMARY KEY, owner int);
 INSERT INTO rfo_r SELECT g, g % 10 FROM generate_series(1, 40) g;
 CREATE TABLE rfo_i (id int PRIMARY KEY, r int, pts int);
 INSERT INTO rfo_i SELECT g, g % 40 + 1, g % 9 FROM generate_series(1, 200) g;
 ANALYZE rfo_r, rfo_i;
 CREATE FUNCTION rfo_ms() RETURNS float8 LANGUAGE plpgsql AS $$
 DECLARE t timestamptz; best float8 := 'infinity'; n int;
 BEGIN
  FOR i IN 1..10 LOOP
   t := clock_timestamp();
   EXECUTE 'EXECUTE rfo_q(3)' INTO n;
   best := least(best, extract(epoch FROM clock_timestamp() - t) * 1000);
  END LOOP;
  RETURN best;
 END $$;
 CREATE FUNCTION rfo_text(k int) RETURNS text LANGUAGE sql AS $$
  SELECT 'SELECT i.id, '
   || (SELECT string_agg(format('coalesce((SELECT sum(x.pts) FILTER (WHERE x.id > %s) FROM rfo_i x WHERE x.id = i.id + %s), 0)', k * 100 + g, 20 + g), ' + ' ORDER BY g) FROM generate_series(1, 20) g)
   || format(' FROM rfo_i i JOIN (SELECT id FROM rfo_r WHERE owner = %s LIMIT 3) r ON r.id = i.r ORDER BY i.pts, i.id LIMIT 2 FOR UPDATE OF i', k % 10)
 $$;
 CREATE FUNCTION rfo_texts_ms() RETURNS float8 LANGUAGE plpgsql AS $$
 DECLARE t timestamptz; best float8 := 'infinity'; n int; q text;
 BEGIN
  FOR k IN 1..10 LOOP
   q := rfo_text(k);
   t := clock_timestamp();
   EXECUTE q INTO n;
   best := least(best, extract(epoch FROM clock_timestamp() - t) * 1000);
  END LOOP;
  RETURN best;
 END $$;
}

teardown
{
 DROP FUNCTION rfo_ms(), rfo_texts_ms(), rfo_text(int);
 DROP TABLE rfo_i, rfo_r;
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
step once
{
 CREATE TEMP TABLE m AS SELECT rfo_ms() AS kept;
 SET pgrust.gravity_admit = shape;
 SELECT kept < 5 * rfo_ms() AS refused_once FROM m;
 DROP TABLE m;
}
step texts
{
 CREATE TEMP TABLE m AS SELECT rfo_texts_ms() AS kept;
 SET pgrust.gravity_admit = shape;
 SELECT kept < 5 * rfo_texts_ms() AS refused_once FROM m;
 DROP TABLE m;
}
teardown { DEALLOCATE ALL; RESET pgrust.gravity_admit; }

permutation rows once
permutation texts
