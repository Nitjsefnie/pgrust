# A statement a session keeps prepared holds its query tree, not the arena its analysis worked in, and the compiled
# conditions of its kept plan hold no block for values they never make.

setup
{
  create table pay (id int primary key, a int not null, v int, p point);
  insert into pay select i, i % 50 + 1, i, point(i, i) from generate_series(1, 2000) i;
  create table bill (id int primary key, a int not null, v int);
  insert into bill select i, i % 50 + 1, i from generate_series(1, 2000) i;
  create index on pay (a);
  create index on bill (a);
  create index on pay using gist (p);
}
setup { analyze pay; analyze bill; }

teardown { drop table pay, bill; }

session s
setup
{
  prepare j(int) as select a.id, a.v, b.a, f.v from pay a join bill b on b.id = a.id join bill f on f.id = b.id where a.a = $1 and b.v > 3 and f.v <> 4 order by a.v limit 2;
  prepare c(int) as select t.id, (select count(*) from pay a where a.a = t.id and a.v > 3 and a.v <> 9), (select max(b.v) from bill b join pay f using (id) where b.a = t.id and f.v > 3 and b.v <> 9) from bill t where t.id = $1;
  prepare n(int) as select id from pay where v > $1 and v <> 9 order by p <-> point(7, 7) limit 2;
}
step run { execute j(7); execute c(7); execute n(7); }
step trees
{
  select count(*) as statements, max(total_bytes) <= 16384 as small from pg_backend_memory_contexts where name = 'CachedPlanQuery';
}
step conditions
{
  select count(*) as holding from pg_backend_memory_contexts where name in ('GravityPrefilterRow', 'gravity index recheck row') and total_bytes > 0;
}
step plans { select name, generic_plans > 0 as generic from pg_prepared_statements order by name; }

session d
step redefine { alter table pay add column w int; alter table bill add column w int; }

permutation run trees run run run run run run run conditions plans redefine run trees
