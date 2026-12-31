# A join works through its partitions on disk while a row of it is the first to read a subquery or a WITH query: the rest of the
# partition's rows are joined as before.

setup
{
  create table sj_a as select g id, g % 100 a, 'b' || g % 7 b, nullif(g % 160, 0) p from generate_series(1, 800) g;
  create table sj_b as select g id, g % 100 a, 'b' || g % 7 b, g * 1.25 c, date '2024-01-01' + g % 365 d, nullif(g % 160, 0) p from generate_series(1, 800) g;
  analyze sj_a;
  analyze sj_b;
}

teardown
{
  drop table sj_a, sj_b;
}

session s1
setup { set hash_mem_multiplier = 1; set work_mem = '64kB'; set random_page_cost = 4; set cpu_index_tuple_cost = 0.005; }
step sub { select y.id from sj_a x join sj_b y on x.a = y.a and y.p < x.p % 3 order by y.d, x.p % 3, (select max(id) from sj_b), y.id, y.a, y.p, y.b, y.c; }
step cte { with m as materialized (select max(id) v from sj_b) select y.id from sj_a x join sj_b y on x.a = y.a and y.p < x.p % 3 order by y.d, x.p % 3, (select v from m), y.id, y.a, y.p, y.b, y.c; }
step cnt { select count(*), sum(y.id), max((select max(id) from sj_b)) from sj_a x join sj_b y on x.a = y.a where y.p < x.p % 3 or y.id = (select min(id) from sj_a); }

permutation sub sub cte cnt
