# A write the lowering refuses runs row by row (crate rowexec, src/modify). With pgrust.gravity_admit = shape every write
# runs so: the plain ones, triggers with transition tables, INSTEAD OF, partitions and rows that move between them, ON
# CONFLICT, MERGE, checks of policies and views, writing WITH queries, EXPLAIN ANALYZE's counts, and what a concurrent
# change makes of each.

setup
{
  create table t (id int primary key, k int, s text default 'd', g int generated always as (k * 2) stored, constraint small check (k < 1000));
  create index on t (k);
  insert into t select g, g % 4, 'x' || g from generate_series(1, 12) g;
  create table lg (n serial, m text);
  create function rowt() returns trigger language plpgsql as $$ begin
    insert into lg (m) values (tg_when || ' ' || tg_op || ' ' || tg_table_name || ' ' || coalesce(old::text, '-') || ' ' || coalesce(new::text, '-'));
    if tg_when = 'AFTER' then return null; end if;
    if tg_op = 'DELETE' then if old.k = 77 then return null; end if; return old; end if;
    if new.k = 66 then return null; end if;
    if new.k = 55 then new.k := 56; end if;
    return new; end $$;
  create function stmtt() returns trigger language plpgsql as $$ begin
    insert into lg (m) values (tg_when || ' ' || tg_op || ' ' || tg_table_name || ' ' || tg_level); return null; end $$;
  create function tabt() returns trigger language plpgsql as $$ declare o text; n text; begin
    if tg_op <> 'INSERT' then select string_agg(x::text, ' ' order by x::text) into o from ot x; end if;
    if tg_op <> 'DELETE' then select string_agg(x::text, ' ' order by x::text) into n from nt x; end if;
    insert into lg (m) values (tg_op || ' ' || tg_table_name || ' old ' || coalesce(o, '-') || ' new ' || coalesce(n, '-')); return null; end $$;
  create table tr (id int primary key, k int);
  create trigger a1 before insert or update or delete on tr for each row execute function rowt();
  create trigger a2 after insert or update or delete on tr for each row execute function rowt();
  create trigger a3 before insert or update or delete on tr for each statement execute function stmtt();
  create trigger b1 after insert on tr referencing new table as nt for each statement execute function tabt();
  create trigger b2 after update on tr referencing old table as ot new table as nt for each statement execute function tabt();
  create trigger b3 after delete on tr referencing old table as ot for each statement execute function tabt();
  create table p (id int, k int, s text, primary key (id, k)) partition by range (k);
  create table p1 partition of p for values from (0) to (10);
  create table p2 (s text, k int not null, x int, id int not null);
  alter table p2 drop column x;
  alter table p attach partition p2 for values from (10) to (20);
  create table p3 partition of p for values from (20) to (40) partition by list (k);
  create table p31 partition of p3 for values in (20, 21);
  create table p3d partition of p3 default;
  insert into p select g, g * 3, 's' || g from generate_series(1, 9) g;
  create trigger c1 before insert or update or delete on p for each row execute function rowt();
  create trigger c2 after insert or update or delete on p for each row execute function rowt();
  create trigger c3 after insert on p referencing new table as nt for each statement execute function tabt();
  create trigger c4 after update on p referencing old table as ot new table as nt for each statement execute function tabt();
  create trigger c5 after delete on p referencing old table as ot for each statement execute function tabt();
  create table fk (id int, k int, foreign key (id, k) references p on update cascade on delete cascade);
  insert into fk values (1, 3), (5, 15);
  create view v as select id, k from t where k < 100 with check option;
  create view vi as select id, k from t;
  create function viewt() returns trigger language plpgsql as $$ begin
    insert into lg (m) values (tg_op || ' ' || coalesce(old::text, '-') || ' ' || coalesce(new::text, '-'));
    if tg_op = 'DELETE' then return old; end if; if new.k = 66 then return null; end if; new.k := new.k + 1; return new; end $$;
  create trigger i1 instead of insert or update or delete on vi for each row execute function viewt();
  create table pol (id int primary key, o text);
  insert into pol values (1, 'a'), (2, 'b'), (3, 'a');
  alter table pol enable row level security;
  create policy r on pol for select using (true);
  create policy i on pol for insert with check (o = 'a');
  create policy u on pol for update using (o = 'a') with check (o = 'a');
  create policy d on pol for delete using (o = 'a');
  create role wbr;
  grant all on pol to wbr;
  create table ex (r int4range, exclude using gist (r with &&));
  create table df (id int primary key deferrable initially deferred);
  insert into df values (1), (2);
  create table src (id int, k int);
  insert into src values (1, 100), (2, 66), (20, 7), (21, 66), (3, 55), (22, 55);
}
setup { vacuum analyze t; }
setup { analyze tr; }
setup { analyze p; }

teardown
{
  drop view v, vi;
  drop table t, lg, tr, fk, p, pol, ex, df, src;
  drop function rowt(), stmtt(), tabt(), viewt();
  drop role wbr;
}

session s1
setup { set pgrust.gravity_admit = shape; set max_parallel_workers_per_gather = 0; set enable_hashjoin = off; set enable_mergejoin = off; set enable_material = off; }
step log { select m from lg order by n; truncate lg; }
step rows { select * from t order by id; }
step ins { insert into t (id, k) values (100, 5) returning *, tableoid::regclass, xmin <> 0 as x; insert into t (id, k, s) select g, g, 'n' || g from generate_series(101, 105) g returning id, old.id, new.k, g; }
step ins2 { insert into t (id, k) values (106, 1000); }
step ins3 { insert into t (id, k) values (1, 1); }
step ins4 { insert into t default values; }
step upd { update t set k = k + 10, s = s || '!' where id <= 3 returning id, old.k, new.k, g, s; update t set k = src.k from src where src.id = t.id returning t.id, src.*, t.k; update t set (k, s) = (select id, 'sub' from src where src.id = t.id) where id = 2 returning *; }
step upd2 { update t set k = 2000 where id = 1; }
step twice { update t set k = x.k from (values (1, 7), (1, 8)) x(id, k) where x.id = t.id returning t.k in (7, 8) as either; }
step del { delete from t where id > 10 returning id, old.k, new.k; delete from t using src where src.id = t.id returning t.id, src.k; delete from t where false; }
step none { update t set k = 1 where false returning *; insert into t (id) select id from t where false; }
step trins { insert into tr values (1, 1), (2, 2), (3, 66), (4, 55), (5, 77) returning *; }
step trupd { update tr set k = k + 1 where id < 3 returning old.*, new.*; update tr set k = 66 where id = 1 returning *; update tr set k = 55 where id = 2 returning *; }
step trdel { delete from tr where id = 1 returning *; delete from tr where id = 5 returning *; }
step pins { insert into p values (20, 1, 'a'), (21, 11, 'b'), (22, 21, 'c'), (23, 31, 'd'), (24, 66, 'e') returning *, tableoid::regclass; }
step pins2 { insert into p values (20, 1, 'a'), (21, 11, 'b'), (22, 21, 'c'), (23, 31, 'd') returning *, tableoid::regclass; }
step pmove { update p set k = k + 10 where id in (1, 2, 4) returning old.*, new.*, tableoid::regclass, old.tableoid::regclass; update p set k = k + 1, s = 'same' where id = 5 returning *; }
step pfk { update p set k = 25 where id = 5; delete from p where id = 1; select * from fk order by 1, 2; }
step pleaf { update p1 set k = 15 where id = 1; }
step pleaf2 { insert into p1 values (30, 15, 'z'); }
step pleaf3 { insert into p2 (id, k, s) values (31, 15, 'z') returning *; }
step pdel { delete from p where id > 6 returning *, tableoid::regclass; }
step prows { select *, tableoid::regclass from p order by id, k; }
step ocn { insert into t (id, k) values (1, 5), (200, 5), (200, 6) on conflict do nothing returning id, k; insert into t (id, k) values (2, 5) on conflict (id) do nothing; }
step ocu { insert into t (id, k, s) values (1, 5, 'e'), (201, 5, 'f') on conflict (id) do update set k = excluded.k + t.k, s = t.s || excluded.s returning id, k, g, s, old.k as ok, new.k as nk; insert into t (id, k) values (2, 5) on conflict (id) do update set k = 9 where t.k = 0 returning *; }
step ocu2 { insert into t (id, k) values (202, 1), (202, 2) on conflict (id) do update set k = 3; }
step ocp { insert into p values (1, 3, 'new'), (6, 18, 'new'), (40, 12, 'new') on conflict (id, k) do update set s = p.s || '+' || excluded.s where p.id < 9 returning *, tableoid::regclass; }
step occ { insert into t (id, k) values (1, 5) on conflict on constraint t_pkey do update set id = 2; }
step ocx { insert into ex values ('[1,5)'), ('[7,9)'); insert into ex values ('[4,6)') on conflict do nothing; }
step ocx2 { insert into ex values ('[4,6)'); }
step octr { insert into tr values (1, 5), (9, 5) on conflict (id) do update set k = tr.k + excluded.k returning *; }
step mrg { merge into t using src on t.id = src.id when matched and src.k = 66 then delete when matched and t.k = 1 then update set k = src.k, s = 'm' when matched then do nothing when not matched and src.k = 66 then do nothing when not matched then insert (id, k) values (src.id, src.k) when not matched by source and t.id > 10 then update set s = 'by source' when not matched by source and t.id = 10 then delete returning merge_action(), src.*, old.id as o, new.id as n, t.s; }
step mrgtr { merge into tr using src on tr.id = src.id when matched and src.k = 100 then update set k = 200 when matched then delete when not matched then insert values (src.id, src.k) returning merge_action(), tr.*; }
step mrgp { merge into p using (values (1, 13), (2, 6), (3, 29), (50, 35)) x(id, k) on p.id = x.id when matched and x.id = 2 then delete when matched then update set k = x.k when not matched then insert values (x.id, x.k, 'mi') returning merge_action(), old.*, new.*; }
step mrg2 { merge into t using (values (1), (1)) x(id) on t.id = x.id when matched then update set k = 1; }
step view { insert into v values (300, 5) returning *; update v set k = 7 where id = 1 returning *; delete from v where id = 1 returning *; }
step view2 { insert into v values (301, 500); }
step view3 { update v set k = 500 where id = 2; }
step instead { insert into vi values (400, 5), (401, 66) returning *; update vi set k = 9 where id = 2 returning old.*, new.*; delete from vi where id = 3 returning *; merge into vi using (values (4), (402)) x(id) on x.id = vi.id when matched then update set k = 20 when not matched then insert values (x.id, 30) returning merge_action(), vi.*; }
step wbr { set role wbr; }
step pol1 { insert into pol values (4, 'b'); }
step pol2 { insert into pol values (5, 'a') returning *; update pol set o = 'a' where id in (1, 2) returning *; delete from pol where id = 3 or id = 2 returning *; }
step pol3 { update pol set o = 'b' where id = 1; }
step pol4 { insert into pol values (2, 'a') on conflict (id) do update set o = 'a'; }
step pol5 { insert into pol values (1, 'a') on conflict (id) do update set o = 'b'; }
step pol6 { merge into pol using (values (2)) x(id) on x.id = pol.id when matched then update set o = 'a'; }
step pol7 { merge into pol using (values (7, 'b')) x(id, o) on x.id = pol.id when not matched then insert values (x.id, x.o); }
step nobody { reset role; select * from pol order by id; }
step df1 { update df set id = id + 1 returning *; }
step df2 { insert into df values (3); }
step df { select * from df order by 1; }
step cte { with d as (delete from t where id < 4 returning *), i as (insert into lg (m) select 'cte ' || id from d returning n > 0 as ok) select count(*) from d; with u as (update t set k = 1 where id = 5 returning id), x as (insert into t (id, k) values (500, 1)) update t set k = 3 where id = 6 returning (select id from u); with i as (insert into tr values (30, 1) returning *) insert into tr select 31, k from i returning *; }
step fun { do $$ declare a int; b int; n int; begin update t set k = 8 where id = 4 returning k, g into a, b; get diagnostics n = row_count; raise notice '% % %', a, b, n; for a in delete from t where id in (5, 6) returning id loop raise notice 'gone %', a; end loop; end $$; prepare q(int, int) as update t set k = $2 where id = $1 returning id, k; execute q(7, 1); execute q(8, 2); deallocate q; }
step exp { explain (analyze, costs off, timing off, summary off, buffers off) update t set k = k where id < 4; explain (analyze, costs off, timing off, summary off, buffers off) insert into tr values (60, 1), (61, 66); explain (analyze, costs off, timing off, summary off, buffers off) insert into p values (60, 1, 'a'), (61, 11, 'b'); explain (analyze, costs off, timing off, summary off, buffers off) insert into t (id, k) values (1, 1), (600, 1) on conflict (id) do nothing; explain (analyze, costs off, timing off, summary off, buffers off) merge into t using src on t.id = src.id when matched and src.k = 66 then delete when matched then update set k = 0 when not matched then insert (id, k) values (src.id, 1); }
step exp2 { explain (analyze, costs off, timing off, summary off, buffers off) with i as (insert into tr values (70, 1) returning *) insert into tr select 71, k from i; explain (analyze, costs off, timing off, summary off, buffers off) update p set k = k + 10 where id = 1; explain (costs off) update p set k = k + 10 where id = 1; }
step err { insert into t (id, k) select 700 + g, 10 / (3 - g) from generate_series(1, 5) g; }
step err2 { insert into p values (1, 90, 'x'); }
step err3 { insert into p2 (id, k, s) values (null, 12, 'x'); }
step b { begin; }
step brr { begin isolation level repeatable read; select 1 as one; }
step c { commit; }
step u1 { update t set k = k + 100 where id = 1 returning *; }
step u1k { update t set k = k + 100 where k = 1 and id < 6 returning id, k; }
step u1j { update t set k = src.id from src where src.id = t.id and src.id = 1 and t.k < 50 returning t.*, src.*; }
step d1 { delete from t where id = 1 and k < 50 returning *; }
step oc1 { insert into t (id, k) values (1, 900) on conflict (id) do update set s = t.s || ' ' || t.k returning id, s; }
step ocn1 { insert into t (id, k) values (1, 900) on conflict (id) do nothing returning id; }
step m1 { merge into t using (values (1)) x(id) on x.id = t.id when matched and t.k > 50 then update set s = 'big' when matched then update set s = 'small' when not matched then insert (id, k) values (x.id, 0) returning merge_action(), t.id, t.s; }
step m1s { merge into t using (values (1)) x(id) on x.id = t.id and t.k < 50 when matched then delete when not matched then insert (id, k) values (900, 0) when not matched by source and t.id = 1 then update set s = 'no source' returning merge_action(), t.id, t.s; }
step tr1 { update tr set k = k + 1 where id = 1 returning *; }
step trd1 { delete from tr where id = 1 and k < 50 returning *; }
step mp1 { update p set k = k + 10 where id = 1 returning *; }

session s2
setup { set pgrust.gravity_admit = shape; insert into tr values (1, 1); }
step b2 { begin; }
step w2 { update t set k = k + 60 where id = 1; }
step x2 { delete from t where id = 1; }
step wt2 { update tr set k = k + 60 where id = 1; }
step wp2 { update p set s = 'two' where id = 1; }
step mv2 { update p set k = k + 10 where id = 1; }
step c2 { commit; }
step a2 { rollback; }

permutation ins ins2 ins3 ins4 rows none twice
permutation upd upd2 rows
permutation del rows
permutation x2 trd1 log trins trupd trdel log
permutation log pins pins2 log pmove log pfk log pdel log prows
permutation pleaf pleaf2 log pleaf3 log prows
permutation ocn ocu ocu2 occ rows ocx ocx2
permutation ocp log prows
permutation octr log
permutation mrg rows
permutation mrgtr log
permutation mrgp log prows
permutation mrg2 rows
permutation view view2 view3 rows
permutation instead log rows
permutation wbr pol1 pol2 pol3 pol4 pol5 pol6 pol7 nobody
permutation df1 df2 df
permutation cte log rows
permutation fun rows
permutation exp
permutation exp2
permutation err err2 err3 rows
permutation b2 w2 u1 c2 rows
permutation b2 w2 u1k c2 rows
permutation b2 w2 u1j c2 rows
permutation b2 w2 d1 c2 rows
permutation b2 w2 oc1 c2 rows
permutation b2 w2 m1 c2 rows
permutation b2 w2 m1s c2 rows
permutation b2 x2 u1 c2 rows
permutation b2 x2 d1 c2 rows
permutation b2 x2 oc1 c2 rows
permutation b2 x2 ocn1 c2 rows
permutation b2 x2 m1 c2 rows
permutation b2 x2 m1s a2 rows
permutation brr b2 w2 c2 u1 c
permutation brr b2 x2 c2 d1 c
permutation brr b2 w2 c2 oc1 c
permutation brr b2 w2 c2 m1 c
permutation b2 wt2 tr1 c2 log
permutation b2 wt2 trd1 c2 log
permutation b2 wp2 mp1 c2 log prows
permutation b2 mv2 mp1 c2 log prows
