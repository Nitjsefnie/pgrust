# A statement that writes, or that has sent rows, cannot run again without a column's scale when it meets a value of another
# one, which a user's cast function put there against the column's typmod: it starts without the scale.

setup
{
  create type wup_text as (v text);
  create function wup_num(wup_text, int4, bool) returns numeric language sql immutable as 'select ($1).v::numeric';
  create cast (wup_text as numeric) with function wup_num(wup_text, int4, bool) as assignment;
  create table wup(g int4 not null, p numeric(5,2) not null);
  insert into wup select g % 3, g / 8.0 from generate_series(1, 40) g;
  insert into wup select n % 3, row(v)::wup_text::numeric(5,2) from unnest(array['1.23456', '123456789.5', '-3.3', '7']) with ordinality u(v, n);
  create table wur(g int4, s numeric);
  create sequence wuq;
}

teardown
{
  drop table wup, wur;
  drop sequence wuq;
  drop type wup_text cascade;
}

session s
setup { set client_min_messages = warning; }
step insert { insert into wur select 9, sum(p) from wup; select * from wur; }
step grouped { insert into wur select g, avg(p) from wup group by g returning *; }
step update { update wur set s = (select max(p) from wup where wup.g = wur.g) where g < 9; select * from wur order by g; }
step with { with w as (insert into wur select 7, min(p) from wup returning s) select s, (select sum(p) from wup) from w; }
step next { select nextval('wuq'), sum(p) from wup; }
step sent { select 'first' union all select sum(p)::text from wup; }
step prepared { prepare w(int4) as insert into wur select $1, sum(p) from wup where g < $1 returning *; execute w(1); execute w(2); deallocate w; }
step function { create function pg_temp.f() returns numeric language plpgsql as 'declare r numeric; begin insert into wur select 5, sum(p) from wup returning s into r; return r; end'; select pg_temp.f(), pg_temp.f(); }
step into { create temp table wut as select g, sum(p) from wup group by g; select * from wut order by g; drop table wut; }

permutation insert grouped update with next sent prepared function into
