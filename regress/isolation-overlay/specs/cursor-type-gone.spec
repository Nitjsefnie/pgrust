# A cursor whose own transaction drops the type of a column it reads, before its first fetch: it goes on, the column's
# storage is what it was when the cursor was opened.

setup
{
  create domain ctg_d as uuid;
  create type ctg_e as enum ('a', 'b', 'c');
  create table ctg(a int, d ctg_d, e ctg_e);
  insert into ctg select g, md5(g::text)::uuid, (array['a', 'b', 'c'])[1 + g % 3]::ctg_e from generate_series(1, 12) g;
}

teardown { drop table if exists ctg; }

session s
setup { set client_min_messages = warning; begin; }
step number { declare k cursor for select a, d::text, row_number() over (order by a) from ctg where a < 5 order by a; }
step sum { declare k cursor for select a, sum(a) over (partition by a % 3 order by a), d::text from ctg order by a; }
step rank { declare k cursor for select a, rank() over (order by d) from ctg order by a; }
step part { declare k cursor for select a, count(*) over (partition by e) from ctg order by a; }
step gone { drop type ctg_d cascade; drop type ctg_e cascade; }
step read { fetch 2 from k; fetch all from k; }
step back { rollback; }
teardown { drop type if exists ctg_d cascade; drop type if exists ctg_e cascade; }

permutation number gone read back
permutation sum gone read back
permutation rank gone read back
permutation part gone read back
