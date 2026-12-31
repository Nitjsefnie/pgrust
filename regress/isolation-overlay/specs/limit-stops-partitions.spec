# A LIMIT over a partitioned table with a lookup beside each row reads what PostgreSQL's Append reads: the partitions it does
# not reach never start, and what would raise in them stays unseen.

setup
{
  create table ls_p (id int, k int, t text) partition by range (id);
  create table ls_p1 partition of ls_p for values from (0) to (2000);
  create table ls_p2 partition of ls_p for values from (2000) to (4000);
  create table ls_p3 partition of ls_p for values from (4000) to (6001);
  insert into ls_p select g, g % 500, 'x' || g from generate_series(1, 6000) g;
  create index on ls_p (id);
  create table ls_d as select g id, 'n' || g n from generate_series(0, 500) g;
  create unique index on ls_d (id);
  create table ls_b as select 4010 b;
}
setup { vacuum analyze ls_p; }
setup { vacuum analyze ls_d; }
setup { analyze ls_b; }

teardown { drop table ls_p, ls_d, ls_b; }

session s1
setup { set enable_seqscan = off; set enable_hashjoin = off; set enable_mergejoin = off; set enable_memoize = off; set max_parallel_workers_per_gather = 0; }
step plans {
  explain (analyze, costs off, timing off, summary off, buffers off) select p.id, d.n from ls_p p join ls_d d on d.id = p.k order by p.id desc limit 3;
  explain (analyze, costs off, timing off, summary off, buffers off) select p.id, d.n from ls_p p left join ls_d d on d.id = p.k where p.id < 5000 order by p.id desc limit 3 offset 2;
  explain (analyze, costs off, timing off, summary off, buffers off) select id, (select n from ls_d d where d.id = p.k) from ls_p p order by p.id limit 3;
  explain (analyze, costs off, timing off, summary off, buffers off) select id from ls_p p where exists (select from ls_d d where d.id = p.k and d.n <> p.t) order by p.id desc limit 3;
}
step rows {
  select p.id, p.t, d.n from ls_p p join ls_d d on d.id = p.k order by p.id desc limit 3;
  select p.id, p.t, d.n from ls_p p join ls_d d on d.id = p.k order by p.id limit 4 offset 1997;
  select count(*), min(id), max(id), md5(string_agg(t || n, ',')) from (select p.id, p.t, d.n from ls_p p join ls_d d on d.id = p.k order by p.id desc limit 4500) s;
  select p.id, d.n from ls_p p join ls_d d on d.id = p.k order by p.id limit 0;
  select p.id, d.n from ls_p p join ls_d d on d.id = p.k where p.id >= (select b from ls_b) order by p.id limit 2;
  select p.id, (select n from ls_d d where d.id = p.k) from ls_p p order by p.id desc limit 2;
}
step raise {
  select p.id, d.n from ls_p p join ls_d d on d.id = p.k where 10 / (p.id - 3000) is not null order by p.id desc limit 2;
  select p.id, d.n from ls_p p join ls_d d on d.id = p.k where 10 / (p.id - 3000) is not null order by p.id desc limit 3200;
}
step bound {
  prepare q(int) as select p.id, d.n from ls_p p join ls_d d on d.id = p.k order by p.id limit $1;
  set plan_cache_mode = force_generic_plan;
  execute q(2); execute q(0); select count(*) from ls_p; execute q(1);
}

permutation plans rows raise bound
