# An UPDATE or DELETE that joins its row with an aggregate asked for that row, and waits: the recheck joins the row's newest
# version with the aggregate it had already, and the row is written.

setup
{
  create table t (id int primary key, g int, x text);
  insert into t select i, i % 3, 'x' || i from generate_series(1, 8) i;
  create table m (id int, g int);
  insert into m select i % 9, i % 4 from generate_series(1, 90) i;
  create index on m (id);
}
setup { analyze; }

teardown
{
  drop table t, m;
}

session s1
step b1 { begin; update t set g = 0 where id < 4; }
step c1 { commit; }

session s2
step count { update t set x = 'u' where g < any (select count(*) from m where m.id = t.id); }
step delete { delete from t where g < any (select sum(g) from m where m.id = t.id); }
step having { delete from t where g < any (select max(g) from m where m.id = t.id having count(*) > 1); }
step fewer { update t set x = 'v' where g > any (select count(*) - 10 from m where m.id = t.id); }
step distinct { update t set x = 'w' where g <= any (select count(*) from (select distinct g from m where m.id = t.id) d); }
step rows { select * from t order by id; }

permutation b1 count c1 rows
permutation b1 delete c1 rows
permutation b1 having c1 rows
permutation b1 fewer c1 rows
permutation b1 distinct c1 rows
