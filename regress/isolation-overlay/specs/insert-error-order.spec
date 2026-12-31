# The rows of one INSERT fail in their order: an earlier row's duplicate key comes before a later row's policy, check option,
# NOT NULL or computed value, and after an earlier row's.

setup
{
  create table io_t (id int primary key, n int not null);
  insert into io_t values (1, 1);
  alter table io_t enable row level security;
  create policy io_p on io_t using (true) with check (n < 100);
  create view io_v as select * from io_t where n < 100 with check option;
  grant all on io_t, io_v to public;
}

teardown { drop view io_v; drop table io_t; }

session s1
setup { set role pg_monitor; }
step dup1 { insert into io_t values (1, 5), (2, 100); }
step dup2 { insert into io_t select g, g * 30 from generate_series(1, 5) g; }
step dup3 { insert into io_t values (3, 5), (1, 5), (2, 100); }
step dup4 { insert into io_t values (1, 5), (2, null); }
step dup5 { insert into io_t select g, 10 / (3 - g) from generate_series(1, 5) g; }
step later1 { insert into io_t values (3, 5), (4, 100), (1, 5); }
step later2 { insert into io_t values (3, null), (1, 5); }
step view1 { reset role; }
step view2 { insert into io_v values (1, 5), (2, 100); }
step view3 { insert into io_v values (2, 100), (1, 5); }
step see1 { select * from io_t order by id; }

permutation dup1 dup2 dup3 dup4 dup5 later1 later2 view1 view2 view3 see1
