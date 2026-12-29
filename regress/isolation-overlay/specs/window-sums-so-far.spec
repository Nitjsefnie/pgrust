# A window's sums, averages and extremes over the rows so far go on row by row where no two rows are equal in the
# window's keys, and take in a row's equals where some are; a number of another scale than its column's is met on the way.

setup
{
  create table wsf (id int primary key, g int, h int, n numeric(8,2), v int, b bigint);
  insert into wsf select i, nullif(i % 3, 2), i / 3, nullif(i, 7) * 1.25, nullif(i * 7 % 11, 4) - 5, i * 700000000000000000 from generate_series(1, 12) i;
  create type wsf_text as (v text);
  create function wsf_num(wsf_text, int4, bool) returns numeric language sql immutable as 'select ($1).v::numeric';
  create cast (wsf_text as numeric) with function wsf_num(wsf_text, int4, bool) as assignment;
  create table wsx (id int primary key, p numeric(5,2));
  insert into wsx select i, i / 4.0 from generate_series(1, 4) i;
  insert into wsx values (5, row('1.23456')::wsf_text::numeric(5,2)), (6, 2);
  analyze wsf; analyze wsx;
}

teardown
{
  drop table wsf, wsx;
  drop type wsf_text cascade;
}

session s
setup { set client_min_messages = warning; }
step sums { select id, sum(n) over w, avg(n) over w, sum(v) over w, avg(v) over w, count(v) over w from wsf window w as (partition by g order by id) order by id; }
step ends { select id, min(n) over w, max(v) over w, sum(b) over w, sum(v) filter (where v > 0) over w, bit_or(v) over w from wsf window w as (partition by g order by id) order by id; }
step equals { select id, sum(n) over (order by h), sum(v) over (partition by g order by h), sum(n) over (order by h, id rows unbounded preceding) from wsf order by id; }
step joined { select f.id, x.id, sum(f.n) over (order by f.id) from wsf f join wsx x on x.id <= f.id and f.id < 4 order by 1, 2; }
step scale { select id, sum(p) over (order by id), max(p) over (order by id) from wsx order by id; }
step wide { select sum(p) over (order by id) + 1 from wsx; }
step begin { begin; declare c scroll cursor for select id, sum(n) over (partition by g order by id) from wsf; }
step two { fetch 2 from c; }
step rest { fetch all from c; }
step back { fetch backward 3 from c; commit; }
step write { insert into wsx select 10 + id, sum(p) over (order by id) from wsx returning *; }

permutation sums ends equals joined scale wide begin two rest back write
