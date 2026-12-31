# A SELECT the lowering refuses runs row by row (crate rowexec), whoever reads it, and so does one that meets its refusal
# in the run before a row went out (jr: a join whose build outgrows its estimate under a comparator in PL/pgSQL). With
# pgrust.gravity_admit = shape every SELECT runs so.

setup
{
  create table t (id int primary key, k int, s text);
  insert into t select g, g % 7, 'x' || g from generate_series(1, 200) g;
  create table u (id int, k int);
  insert into u select g, g % 5 from generate_series(1, 50) g;
  create function rlt(a int, b int) returns bool language sql immutable as 'select a > b';
  create function rcmp(a int, b int) returns int language plpgsql immutable as 'begin return case when a > b then -1 when a < b then 1 else 0 end; end';
  create operator <# (leftarg = int, rightarg = int, function = rlt);
  create operator class rint for type int using btree as operator 1 <#, operator 3 pg_catalog.=, function 1 rcmp(int, int);
  create table pr (id int, v int) with (autovacuum_enabled = off);
  create table bu (id int primary key, pad text) with (autovacuum_enabled = off);
  insert into bu select i, 'p' || i from generate_series(1, 100) i;
  insert into pr select i, (i * 7919) % 5003 from generate_series(1, 5000) i;
  create table gi (a inet, r numrange);
  insert into gi values ('::1', numrange(repeat('7', 200)::numeric, repeat('8', 200)::numeric));
  create index on gi using gist (a inet_ops, r);
}
setup { analyze t; analyze u; analyze pr; analyze bu; }
setup
{
  insert into bu select i, repeat('x', 40) || i from generate_series(101, 60000) i;
  create view jr as select pr.v, bu.pad from pr join bu on bu.id = pr.id where bu.id % 2 < 2 and bu.id % 3 < 3 and bu.id % 4 < 4 and bu.id % 5 < 5 and bu.id % 6 < 6 order by pr.v using <#;
  create function jf(int) returns setof int language sql stable as 'select v from jr where v < $1';
}

teardown
{
  drop function jf(int);
  drop view jr;
  drop table t, u, pr, bu, gi;
  drop operator class rint using btree;
  drop operator family rint using btree;
  drop operator <# (int, int);
  drop function rlt(int, int), rcmp(int, int);
}

session s1
setup { set enable_mergejoin = off; set enable_nestloop = off; set work_mem = '64kB'; set hash_mem_multiplier = 1; set max_parallel_workers_per_gather = 0; }
step first { select * from jr limit 3; }
step all { select count(*), min(v), max(length(pad)) from (select * from jr) s; }
step loop { do $$ declare r record; n int := 0; s bigint := 0; begin for r in select * from jr loop n := n + 1; s := s + r.v * n; end loop; raise warning '% %', n, s; end $$; }
step into { do $$ declare a int; begin select v into a from jr; raise warning '%', a; end $$; }
step function { select * from jf(5000) limit 3; select jf(10) limit 2; }
step cursor { begin; declare c cursor for select * from jr; fetch 2 from c; move 100 in c; fetch 1 from c; commit; }
step scroll { begin; declare c scroll cursor for select * from jr; fetch 2 from c; fetch backward 1 from c; fetch absolute 100 from c; commit; }
step hold { begin; declare c cursor with hold for select * from jr; fetch 2 from c; commit; fetch 2 from c; close c; }
step kept { create temp table r as select * from jr; select count(*), sum(v) from r; drop table r; }
step prepared { prepare q(int) as select * from jr where v < $1 limit 2; execute q(100); execute q(50); deallocate q; }
step volatile { select v, random() < 2 from jr limit 2; }
step locks { select pr.v from pr join bu on bu.id = pr.id where bu.id % 2 < 2 and bu.id % 3 < 3 and bu.id % 4 < 4 and bu.id % 5 < 5 and bu.id % 6 < 6 order by pr.v using <# limit 2 for update of pr; }
step shape { reset all; set pgrust.gravity_admit = shape; }
step group { select k, count(*), sum(id) filter (where id > 50), array_agg(id order by id desc) filter (where id < 20) from t group by grouping sets ((k), ()) order by 1; }
step join { select t.id, u.k, (select max(x.id) from u x where x.k = t.k) from t left join u on u.id = t.id where t.id between 48 and 53 order by 1; }
step window { with w as materialized (select k, id from u) select k, row_number() over (order by k, id), sum(id) over (partition by k order by id rows 2 preceding) from w order by 1, 2 limit 6; }
step recursive { with recursive r(n) as (select 1 union all select n + 1 from r where n < 9) select sum(n) from r; }
step setop { select k from u except select k from t where k > 2 union all select 9 order by 1; }
step sets { select g, unnest(array[g, g * 2]) from generate_series(1, 2) g, lateral (values (g)) v(x); }
step explain { explain (analyze, costs off, timing off, summary off, buffers off) with w as materialized (select k from u) select k, row_number() over (order by k) from w limit 5; }
step current { begin; declare c cursor for select id, k from t where id > 3; fetch 2 from c; reset pgrust.gravity_admit; update t set k = 100 where current of c returning id; fetch 1 from c; delete from t where current of c returning id; rollback; }
step marked { begin; set local pgrust.gravity_admit = shape; declare c cursor for select id, k from t where id > 3 for update; fetch 2 from c; set local pgrust.gravity_admit = graph; update t set k = 100 where current of c returning id; rollback; }
step joined { begin; set local pgrust.gravity_admit = shape; declare c cursor for select id, (select count(*) from u where u.id = t.id) from t where id < 30; fetch 2 from c; set local pgrust.gravity_admit = graph; update t set k = 100 where current of c returning id; fetch 1 from c; delete from t where current of c returning id; rollback; }
step folds { create aggregate cat(text) (sfunc = textcat, stype = text); select k % 2 as k, sum(distinct id % 4), cat(s order by id) from t where id < 9 group by grouping sets ((k % 2), ()); drop aggregate cat(text); }
step memo { set enable_hashjoin = off; set enable_mergejoin = off; select count(b.pad), sum(b.id) from t x join bu b on b.id = (select min(u.id) from u where u.k = x.k); reset enable_hashjoin; reset enable_mergejoin; }
step scrolled { begin; set local pgrust.gravity_admit = shape; declare c scroll cursor for select id, (select count(*) from u where u.id = t.id) from t where id < 30; fetch 5 from c; fetch backward 2 from c; set local pgrust.gravity_admit = graph; update t set k = 100 where current of c returning id; rollback; }
step gist { set enable_seqscan = off; set enable_bitmapscan = off; select lower(r) = repeat('7', 200)::numeric, upper(r) = repeat('8', 200)::numeric from gi where r && numrange(null, null); reset enable_seqscan; reset enable_bitmapscan; }
step error { select 1 / (k - 3) from t order by id; }

permutation first all loop into function cursor scroll hold kept prepared volatile locks folds shape group join window recursive setop sets gist explain error current marked joined memo scrolled
