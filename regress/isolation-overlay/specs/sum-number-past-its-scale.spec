# A numeric(p, s) column holds values of another scale, which a user's cast function put there against its typmod. Sums,
# averages and extremes that read the column's values as whole numbers at its scale meet one and run again without it.

setup
{
  create type sup_text as (v text);
  create function sup_num(sup_text, int4, bool) returns numeric language sql immutable as 'select ($1).v::numeric';
  create cast (sup_text as numeric) with function sup_num(sup_text, int4, bool) as assignment;
  create table sup(g int4 not null, p numeric(5,2) not null, w numeric(30,4));
  insert into sup select g % 3, g / 8.0, g / 16.0 from generate_series(1, 40) g;
  insert into sup select n % 3, row(v)::sup_text::numeric(5,2), row(v)::sup_text::numeric(30,4)
    from unnest(array['1.23456', '123456789.5', '-3.3', '7']) with ordinality u(v, n);
}

teardown
{
  drop table sup;
  drop type sup_text cascade;
}

session s
setup { set client_min_messages = warning; }
step plain { select sum(p), avg(p), min(p), max(p), sum(w), avg(w), min(w), max(w) from sup; }
step trees { select sum(p * 2), sum(p * w), sum(p * (1 - p) * (1 + p)), avg(p - w), sum(case when g = 1 then p end) from sup; }
step hashed { select g, sum(p), avg(w), min(p), max(p) from sup group by g order by g; }
step sorted { set enable_hashagg = off; select g, sum(p), avg(w), min(p), max(p) from sup group by g order by g; reset enable_hashagg; }
step sets { select g, sum(p), sum(distinct p) from sup group by rollup (g) order by g; }
step nested { select id, (select sum(p) from sup where g < id) from generate_series(1, 3) id; }
step cursor { begin; declare c cursor for select g, sum(p) from sup group by g order by g; fetch 1 from c; fetch all from c; commit; }

permutation plain trees hashed sorted sets nested cursor
