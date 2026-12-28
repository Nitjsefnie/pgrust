# A plan with two shapes the engine refuses, a top over hashed groups and a Material over a grouping, is planned again without
# either: neither switch alone gives a plan it takes.

setup
{
  create table few (id int, x text, n numeric, g int);
  insert into few select i, 'x' || i % 4, i * 1.5, i % 4 from generate_series(3, 20) i;
  analyze;
}

teardown
{
  drop table few;
}

session s1
step both { with u as materialized (select * from few union all select f.id, q.x, f.n, q.g from few f left join (select id, max(x) x, sum(n) n, count(*)::int g from few group by id) q on true), v as materialized (select * from few union select * from u) (select * from u where id < 0) union all (select * from v order by id, x, n, g limit 3); }

permutation both
