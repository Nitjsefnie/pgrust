# A sorted union's arm and a nest loop's inner that read one table by one index are two scans, each by its own keys: neither
# drives a pipeline, so each names the plan node it was made from.

setup
{
  create table few (id int, g int);
  insert into few select i, i % 7 from generate_series(1, 40) i;
  create table many (id int primary key, g int);
  insert into many select i, i % 4 from generate_series(1, 400) i;
  create index many_g on many (g, id);
  analyze;
}

teardown
{
  drop table few, many;
}

session s1
setup { set enable_hashjoin = off; set enable_mergejoin = off; set enable_bitmapscan = off; }
step none { select count(*), sum(id) from few where g > 0; create temp table r as select a.id from (select distinct id, g from few) a join many b on a.g = b.id union all (select id from few where id < 0 union select id from many where id < 0); select count(*), sum(id) from r; drop table r; }
step some { create temp table r as select a.id from (select distinct id, g from few) a join many b on a.g = b.id union all (select id from few where id < 0 union select id from many where id between 3 and 4); select count(*), sum(id) from r; drop table r; }
step other { create temp table r as select a.id from (select distinct id, g from few) a join many b on a.g = b.id union all (select id from few where id < 0 union select g from many where id < 3 order by 1); select count(*), sum(id) from r; drop table r; }
step twice { create temp table r as select a.id, b.id b from (select distinct id, g from few) a join many b on b.g = a.g and b.id < 9 union all (select id, g from many where g = 2 and id < 20 union select id, g from many where g = 3 and id < 20) union all select a.id, b.id from (select distinct id, g from few where id < 9) a join many b on b.g = a.g and b.id > 390; select count(*), sum(id), sum(b) from r; drop table r; }
step limits { create temp table r as select a.id from (select distinct id, g from few) a join many b on a.g = b.id union all (select id from (select id from many where id > 5 union all select id from many where id > 390) m order by id limit 4); select count(*), sum(id) from r; drop table r; }
step lateral { create temp table r as select a.id, l.id b from (select distinct id, g from few) a cross join lateral (select id from many where id = a.g union all select id from many where id = a.g + 100) l union all (select id, 0 from many where id < 3 union select id, 1 from many where id between 5 and 6); select count(*), sum(id), sum(b) from r; drop table r; }

permutation none some other twice limits lateral
