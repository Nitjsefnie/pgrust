# A numeric(p, s) column holds a value of another scale, which a user's cast function put there against its typmod. A
# sort that keeps such columns as whole numbers meets it and runs again with copies: every row comes back as it is
# stored, in PostgreSQL's order, also in a union's later arm, whose sort starts when rows have already left. The
# second run keeps every other form of the statement: an average of intervals in an order of its own has no other.

setup
{
  create type spn_text as (v text);
  create function spn_num(spn_text, int4, bool) returns numeric language sql immutable as 'select ($1).v::numeric';
  create cast (spn_text as numeric) with function spn_num(spn_text, int4, bool) as assignment;
  create table spn(id int4 not null, p numeric(5,2) not null);
  insert into spn select g, g / 8.0 from generate_series(1, 40) g;
  insert into spn select 100 + n, row(v)::spn_text::numeric(5,2)
    from unnest(array['1.23456', '123456789012345678901234567890.5', '-3.3333', 'Infinity']) with ordinality u(v, n);
}

teardown
{
  drop table spn;
  drop type spn_text cascade;
}

session s
setup { set client_min_messages = warning; }
step sorted { select p, id from spn order by p desc, id offset 30; }
step summed { select id, sum(p) over (partition by id % 2 order by id) from spn where id > 98 and p < 'Infinity' order by id offset 1; }
step arms { (select 1.5 p, 0 id) union all (select p, id from spn order by p, id offset 40); }
step beside { select avg(id % 5 * interval '1 day' order by id % 5 desc), md5(string_agg(id::text, ',' order by p desc, id)) from spn; }
step grouped { select id % 2 g, avg(id % 5 * interval '1 day' order by id % 5 desc), md5(string_agg(id::text, ',' order by p desc, id)) from spn group by 1 order by 1; }
step filled { create temp table spf as select avg(id % 5 * interval '1 day' order by id % 5 desc) a, md5(string_agg(id::text, ',' order by p desc, id)) m from spn; select * from spf; }
step cursor { begin; declare c cursor for select p, id from spn order by p, id; fetch 3 from c; fetch last from c; commit; }

permutation sorted summed arms beside grouped filled cursor
