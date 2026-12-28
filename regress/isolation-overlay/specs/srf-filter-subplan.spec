# A function in FROM is called again when a parameter of its arguments changed; a subquery its rows are filtered by, or an
# outer value beside it, is the filter's to read, not the function's.

setup
{
  create table few (id int, g int);
  insert into few select i, i % 4 from generate_series(1, 8) i;
  create table bad (g int);
  insert into bad values (2), (3), (null);
  analyze;
}

teardown
{
  drop table few, bad;
}

session s1
step notin { select f.id, l.x from few f cross join lateral unnest(array[f.g, 1]) l(x) where l.x not in (select g from bad where g is not null) order by 1, 2; }
step both { select f.id, l.x from few f cross join lateral generate_series(1, f.g) l(x) where l.x not in (select g from bad where g is not null) and l.x <> f.id order by 1, 2; }
step out { select f.id, l.x, l.x in (select g from bad) i from few f cross join lateral unnest(array[f.g, 1]) l(x) order by 1, 2; }
step max { select f.id, l.x from few f left join lateral unnest(array[f.g, 1]) l(x) on l.x < (select max(g) from bad) and l.x not in (select g from bad where g > 2) order by 1, 2; }

permutation notin both out max
