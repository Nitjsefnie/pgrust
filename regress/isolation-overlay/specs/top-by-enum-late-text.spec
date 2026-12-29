# The first rows of a table ordered by an enum, with texts beside it that are worth reading late: an enum orders by its
# comparator (a label added before the others has the highest oid), which the row that waits for its texts must keep.

setup
{
  create type tel_c as enum ('red', 'green', 'blue');
}
setup
{
  alter type tel_c add value 'amber' before 'red';
}
setup
{
  create table tel as select i id, (array['red', 'amber', 'green', 'blue'])[1 + i % 4]::tel_c c, md5(i::text) a, i::text b, i::text d, i::text f,
      i::text g, i::text h, i::text j, i::text k, i::text l from generate_series(1, 5000) i;
  analyze tel;
}

teardown
{
  drop table tel;
  drop type tel_c;
}

session s
step up { select * from tel order by c, id limit 2; }
step down { select id, c, a from tel order by c desc, id desc limit 2 offset 1; }
step first { select id, a, c from (select * from tel order by c nulls first, id limit 3) x; }

permutation up down first
