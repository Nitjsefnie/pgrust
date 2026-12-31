# A row changed meanwhile is read again (EvalPlanQual) while a statement runs by rows (pgrust.gravity_admit = shape): the
# subplans of the recheck are its own, those of the statement keep their place, and so do the parameters of its joins.

setup
{
  create table ea (id int, k int, value text);
  create table eb (id int, k int, value text);
  insert into ea values (1, 1, 'a'), (2, 2, 'b');
  insert into eb values (1, 1, 'x'), (2, 1, 'y'), (3, 1, 'z'), (4, 2, 'w');
}

teardown
{
  drop table ea, eb;
}

session s1
step b1 { begin; }
step u1 { update ea set value = value || '2', k = 2 where id = 1; }
step ua { update ea set value = value || '2'; }
step c1 { commit; }

session s2
setup { set pgrust.gravity_admit = shape; set enable_hashjoin = off; set enable_mergejoin = off; }
step cte { with c1 as materialized (select id from eb where value = 'x'), c2 as (select * from ea where id = (select id from c1) for update) select * from c2; }
step sub { with c2 as (select * from ea where id = (select min(id) from eb) for update) select * from c2; }
step deep { with c2 as (select * from ea where id = (select min(id) from eb where k = (select min(k) from eb)) for update) select * from c2; }
step corr { with c2 as (select * from ea where exists (select from eb where eb.k = ea.k and eb.id >= (select max(id) from eb)) for update) select * from c2 order by id; }
step own { select * from ea where length(value) = 1 or (select count(*) from eb where eb.k = ea.k and (select max(id) from eb) is not null) = 0 for update; }
step outer { select v.k, s.* from (values (1), (2)) v(k), lateral (select id, value from ea where ea.k = v.k and (length(value) = 1 or id < (select max(id) from eb where eb.k = v.k)) for update) s; }
step none { select v.k, s.* from (values (1), (2)) v(k), lateral (select id, value from ea where ea.k = v.k and (length(value) = 1 or (select max(id) from eb where eb.k = v.k) is null) for update) s; }
step join { select a.id, a.k, a.value, b.id, b.value from ea a cross join lateral (select * from eb where eb.k = a.k offset 0) b for update of a; }
step writes { with w as (update ea set value = value || 'w' where id = 1 returning id) insert into ea select 9, 9, 'n' where not exists (select from w); }
step written { with w as (update ea set value = value || 'w' where id = (select min(id) from eb) returning *) select * from w; }
step seen { select * from ea order by id; }

permutation b1 u1 cte c1
permutation b1 u1 sub c1
permutation b1 u1 deep c1
permutation b1 u1 corr c1
permutation b1 ua own c1
permutation b1 ua outer c1
permutation b1 ua none c1
permutation b1 u1 join c1
permutation b1 u1 writes c1 seen
permutation b1 u1 written c1 seen
