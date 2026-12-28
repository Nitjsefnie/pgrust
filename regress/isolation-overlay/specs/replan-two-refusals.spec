# A plan with two shapes the engine refuses, a top over hashed groups and a Material over a grouping, is planned again without
# either: neither switch alone gives a plan it takes. So is a count per row over a partitioned table joined.

setup
{
  create table few (id int, x text, n numeric, g int);
  insert into few select i, 'x' || i % 4, i * 1.5, i % 4 from generate_series(3, 20) i;
  create table parts (id int, g int) partition by range (id);
  create table parts1 partition of parts for values from (0) to (10);
  create table parts2 partition of parts for values from (10) to (99);
  insert into parts select i, i % 5 from generate_series(1, 30) i;
  create table keyed (id int primary key);
  insert into keyed select generate_series(1, 300);
  analyze;
}

teardown
{
  drop table few, parts, keyed;
}

session s1
step both { with u as materialized (select * from few union all select f.id, q.x, f.n, q.g from few f left join (select id, max(x) x, sum(n) n, count(*)::int g from few group by id) q on true), v as materialized (select * from few union select * from u) (select * from u where id < 0) union all (select * from v order by id, x, n, g limit 3); }
step perrow { select a.id, (select count(*) from parts x join keyed y on y.id = x.g + 1 where x.id = a.g) from few a order by 1; }

permutation both
permutation perrow
