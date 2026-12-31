# A recheck of a changed row whose join reads a grouped, sorted or hashed inner side that the statement keeps between outer
# rows: the recheck makes it anew and the statement goes on over its own.
# The tables stay without statistics: the plans under test come from the default estimates.

setup
{
  create table ek_t (id int primary key, k int, n int default 0);
  create table ek_c (k int, z int);
  create table ek_d (k int, v int);
  insert into ek_t select g, g % 4 from generate_series(1, 8) g;
  insert into ek_c select g % 4, g from generate_series(1, 12) g;
  insert into ek_d select g % 4, g from generate_series(1, 12) g;
}

teardown { drop table ek_t, ek_c, ek_d; }

session s1
setup { begin; }
step change { update ek_t set k = (k + 1) % 4 where id in (1, 2, 3); }
step c1 { commit; }

session s2
step nohash { set enable_hashjoin = off; set enable_mergejoin = off; }
step nomat { set enable_material = off; set enable_memoize = off; }
step agg { with u as (update ek_t set n = ek_t.n + s.v from (select max(z) v from ek_c where k = 1) s where ek_t.k in (select k from ek_d where v < 3) returning ek_t.*) select * from u order by id; }
step plain { with u as (update ek_t set n = ek_t.n + 1 from (select max(z) v from ek_c where k = 1) s where ek_t.k in (select k from ek_d where v < 3) returning ek_t.*) select * from u order by id; }
step del { with u as (delete from ek_t using (select max(z) v from ek_c where k = 1) s where ek_t.k in (select k from ek_d where v < 3) returning ek_t.*) select * from u order by id; }
step rows { with u as (update ek_t set n = ek_t.n + s.v from (select v from ek_c, (select k g, sum(v) v from ek_d group by k) x where ek_c.z = 3 and x.g = 3) s where ek_t.k in (select k from ek_d where v < 4) returning ek_t.*) select * from u order by id; }
step lock { select t.* from ek_t t, (select max(z) v from ek_c where k = 1) s where t.k in (select k from ek_d where v < 3) order by id for update of t; }
step see { select * from ek_t order by id; }

permutation change agg c1 see
permutation change plain c1 see
permutation change del c1 see
permutation change rows c1 see
permutation change lock c1 see
permutation nohash change agg c1 see
permutation nohash change del c1 see
permutation nohash nomat change agg c1 see
permutation nohash nomat change rows c1 see
permutation nohash nomat change lock c1 see
