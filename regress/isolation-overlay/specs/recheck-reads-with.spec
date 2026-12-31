# A row changed meanwhile is read again (EvalPlanQual) where the condition's subquery reads a WITH query, whose rows the
# statement may not have asked for before.

setup
{
  create table rw_t (id int primary key, v int);
  create table rw_o as select g id, g * 10 v from generate_series(1, 5) g;
  insert into rw_t select id, v from rw_o;
}

teardown
{
  drop table rw_t, rw_o;
}

session s1
step b1 { begin; }
step u1 { update rw_t set v = v + 1 where id < 3; }
step c1 { commit; }

session s2
step lock { with c as materialized (select v + 1 v from rw_o) select * from rw_t x where x.v % 10 = 0 or x.v in (select v from c) for update; }
step rec { with recursive c(v) as (select 11 union all select v + 10 from c where v < 50) select * from rw_t x where x.v % 10 = 0 or x.v in (select v from c) for update; }
step upd { with c as materialized (select v + 1 v from rw_o) update rw_t x set v = v + 1000 where x.v % 10 = 0 or x.v in (select v from c) returning *; }
step del { with c as materialized (select v + 1 v from rw_o) delete from rw_t x where x.v % 10 = 0 or x.v not in (select v from c) returning *; }
step ini { with c as materialized (select v from rw_o), u as (update rw_t set v = v + (select count(*) from c) where id < 4 returning *) select * from u; }
step unread { with c as materialized (select id % 2 k, max(v) m from rw_o group by 1), u as (delete from rw_t using c where rw_t.id = c.k returning rw_t.id) select count(*) from rw_o; }
step rr { begin isolation level repeatable read; select count(*) from rw_o; }
step c2 { commit; }
step seen { select * from rw_t order by id; }

permutation b1 u1 lock c1
permutation b1 u1 rec c1
permutation b1 u1 upd c1 seen
permutation b1 u1 del c1 seen
permutation b1 u1 rr upd c1 c2 seen
permutation b1 u1 ini c1 seen
permutation unread seen
