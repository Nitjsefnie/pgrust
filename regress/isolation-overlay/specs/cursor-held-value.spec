# A volatile value of a join's outer row is evaluated once and read by all its matches, also when the reader stops between
# them (a cursor's FETCH, a loop over a query): a value of a by-reference type keeps its bytes until the row is through.

setup
{
  create sequence sq;
  create table few (id int primary key, g int);
  insert into few select i, i from generate_series(1, 3) i;
  create table many (id int primary key, g int, k text, t text);
  insert into many select i, i % 5, 'k' || i % 5, 'm' || i from generate_series(1, 30) i;
  create index on many (g);
  create table wide (id int primary key, g int);
  insert into wide select i, i % 5 from generate_series(1, 1000) i;
  analyze;
  create function walk(q text) returns table (x text, n bigint) language plpgsql as $$
  declare r record; seen text[] := array[]::text[];
  begin
    perform setval('sq', 1);
    for r in execute q loop seen := seen || md5(r::text); end loop;
    return query select u, count(*) from unnest(seen) u group by u order by u;
  end $$;
}

teardown
{
  drop function walk;
  drop table few, many, wide;
  drop sequence sq;
}

session s1
setup { select setval('sq', 1); begin; }
step numeric { declare c cursor for select q.id, q.x, m.id from (select id, g, nextval('sq') * 1.5 x from few offset 0) q cross join lateral (select * from many m where m.g = q.g and m.t <> q.x::text offset 0) m; }
step text { declare c cursor for select q.id, q.x, q.x || m.t from (select id, g, 'c' || nextval('sq') x from few offset 0) q join many m on m.g = q.g; }
step span { declare c cursor for select q.id, q.x, q.x || m.t from (select id, g, nextval('sq') * interval '1 minute' x from few offset 0) q join many m on m.g = q.g; }
step null { declare c cursor for select q.id, q.x, q.x || m.t from (select id, g, nullif(nextval('sq'), 3) * 1.5 x from few offset 0) q join many m on m.g = q.g; }
step key { declare c cursor for select q.id, q.k, q.k || m.t from (select id, 'k' || nextval('sq') k from few offset 0) q join many m on m.k = q.k; }
step set { declare c cursor for select id, x || '.', unnest(string_to_array(x || ',b,c,d,e,f', ',')) from (select id, 'a' || nextval('sq') x from few offset 0) q; }
step fetch { fetch 4 from c; }
step rest { fetch all from c; }
step end { rollback; }
step loop1 { select * from walk($$select q.x from (select id, g, nextval('sq') * 1.5 x from few offset 0) q cross join lateral (select * from wide m where m.g = q.g and m.id::text <> q.x::text offset 0) m$$); }
step loop2 { select * from walk($$select q.x from (select id, g, repeat('x', 5000 * nextval('sq')::int) x from few offset 0) q join wide m on m.g = q.g and m.id::text || 'y' <> q.x$$); }
step loop3 { select * from walk($$select q.x from (select id, g, array[id::text, 'n' || nextval('sq')] x from few offset 0) q join wide m on m.g = q.g and array[m.id::text] <> q.x$$); }

permutation numeric fetch fetch fetch rest end
permutation text fetch fetch fetch rest end
permutation span fetch fetch rest end
permutation null fetch fetch fetch rest end
permutation key fetch fetch fetch rest end
permutation set fetch fetch fetch rest end
permutation loop1 loop2 loop3 end
