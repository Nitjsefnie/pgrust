# A statement that writes meets a value of another scale than its column's which the casts of now do not tell of: the cast
# was dropped since, it was one to an array, or another session made it while this one's transaction held its locks.

setup
{
  create type wng_text as (v text);
  create function wng_num(wng_text, int4, bool) returns numeric language sql immutable as 'select ($1).v::numeric';
  create function wng_arr(wng_text, int4, bool) returns numeric[] language sql immutable as 'select array[($1).v::numeric]';
  create table wng(p numeric(5,2) not null);
  insert into wng select g / 8.0 from generate_series(1, 40) g;
  create table wngr(s numeric);
}

teardown
{
  drop table wng, wngr;
  drop type wng_text cascade;
}

session s
setup { set client_min_messages = warning; prepare w as insert into wngr select sum(p) from wng returning s; }
step cast { create cast (wng_text as numeric) with function wng_num(wng_text, int4, bool) as assignment; }
step store { insert into wng select row('1.23456')::wng_text::numeric(5,2); }
step uncast { drop cast (wng_text as numeric); }
step read { select sum(p) from wng; }
step write { insert into wngr select sum(p) from wng returning s; }
step array { create cast (wng_text as numeric[]) with function wng_arr(wng_text, int4, bool); create table wnga(a numeric(5,2)[]); insert into wnga select row('1.23456')::wng_text::numeric(5,2)[]; insert into wng select a[1] from wnga; drop table wnga; }
step held { begin; execute w; }
step again { execute w; commit; }
teardown { deallocate w; }

session o
step other { create cast (wng_text as numeric) with function wng_num(wng_text, int4, bool) as assignment; insert into wng select row('1.23456')::wng_text::numeric(5,2); }

permutation array write
permutation held other again
permutation cast store uncast read write
