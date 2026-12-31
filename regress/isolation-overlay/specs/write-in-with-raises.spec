# A write in WITH that raises while the statement around it meets no row: the write runs on to its end after the statement, and
# its own error is the statement's.

setup
{
  create table wr_t(id int primary key, v int);
  insert into wr_t values (12, 1);
  create table wr_e(id int, v int);
}

teardown
{
  drop table wr_t, wr_e;
}

session s1
step upd { with x as (insert into wr_t values (12, 3) returning id) update wr_e t set v = 1 from x where t.id = x.id; }
step del { with x as (insert into wr_t values (12, 3) returning id) delete from wr_e t using x where t.id = x.id; }
step sel { with x as (insert into wr_t values (13, 3), (12, 3) returning id) select * from wr_e t join x on t.id = x.id; }
step chk { with x as (update wr_t set v = v / (v - 1) returning id) update wr_e t set v = 1 from x where t.id = x.id; }
step see { select * from wr_t order by id; }

permutation upd del sel chk see
