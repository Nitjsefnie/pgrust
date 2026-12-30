# A top over a column-store table whose sort key is a numeric: the run keeps the key and the row's place, the winners'
# columns are fetched once. NaN (in the last rows alone: the parts before keep packed values), NULL and equal keys, both directions, an offset, a second key, a changed table.

setup
{
  create table tnk(id int, k numeric(12,2), j numeric(6,1), t1 text, t2 text, t3 text, t4 text, t5 text, t6 text, t7 text, t8 text, t9 text) using pgrcolumnar;
  insert into tnk select g, case when g % 997 = 0 and g > 16384 then 'NaN' when g % 991 = 0 then null else ((g * 7919) % 100003 - 50000) / 100.0 end, (g % 13) / 10.0,
    'a' || g, 'b' || g % 7, 'c' || g, 'd' || g % 11, 'e' || g, 'f' || g, 'g' || g, 'h' || g, repeat('i', g % 5) from generate_series(1, 20000) g;
}
setup { vacuum analyze tnk; }

teardown { drop table tnk; }

session s
step asc { select * from tnk where id > 10 order by k, id limit 5; }
step desc { select * from tnk where id > 10 order by k desc nulls last, id limit 22; }
step nulls { select * from tnk where id > 10 order by k desc, id limit 23; }
step first { select * from tnk where id > 10 order by k nulls first, id desc limit 22; }
step off { select * from tnk where id > 10 order by k, id limit 3 offset 1000; }
step two { select * from tnk where id > 10 order by j desc, k, id limit 5; }
step rest { select k, id from (select * from tnk where id > 10 order by k, id limit 4) q order by id; }

session w
step change { insert into tnk select g, -600 - g, 1, 'n', 'n', 'n', 'n', 'n', 'n', 'n', 'n', 'n' from generate_series(1, 3) g; update tnk set k = -999.99, t1 = 'u' where id = 77; delete from tnk where k between -500 and -499.9 and id > 10; }

permutation asc desc nulls first off two rest
permutation asc change asc desc two
