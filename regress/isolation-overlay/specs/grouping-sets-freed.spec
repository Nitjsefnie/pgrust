# Grouping sets over sorted rows keep the states of the groups that are open, not of those handed on.

setup
{
  create table gf_t as select g id, g / 4 a, g / 2 b, g % 5 c from generate_series(1, 24000) g;
  analyze gf_t;
  create function gf_held() returns boolean language sql volatile as $$ select sum(used_bytes) < 30000000 from pg_backend_memory_contexts $$;
  create aggregate gf_text(text) (sfunc = textcat, stype = text, initcond = '');
}

teardown
{
  drop table gf_t;
  drop function gf_held;
  drop aggregate gf_text(text);
}

session s1
setup { set enable_hashagg = off; set max_parallel_workers_per_gather = 0; }
step rows { set pgrust.gravity_admit = shape; }
step disc { select count(*), sum(n), bool_and(held) from (select percentile_disc(0.5) within group (order by id) n, case when grouping(a, b) = 3 then gf_held() end held from gf_t group by rollup (a, b)) q; }
step arr { select count(*), sum(n), bool_and(held) from (select array_length(array_agg(repeat('x', 2000) || id order by id desc), 1) n, case when grouping(a, b) = 3 then gf_held() end held from gf_t where id <= 2000 or c = 0 group by rollup (a, b)) q; }
step text { select count(*), sum(length(s)), bool_and(held) from (select gf_text(repeat('x', 1500)) s, case when grouping(a, b) = 1 and a = 5999 then gf_held() end held from gf_t where a > 100 group by grouping sets ((a, b), (a))) q; }
step chain { select count(*), sum(n), bool_or(held) from (select percentile_disc(0.5) within group (order by id) n, case when grouping(a, b) = 1 and a = 6000 then gf_held() end held from gf_t group by grouping sets ((a), (b))) q; }
step few { select a, b, c, percentile_disc(array[0, 0.5, 1]) within group (order by id) p, string_agg(id::text, ',' order by id desc) s, mode() within group (order by c) m, max(id::text) x from gf_t where id < 12 group by rollup (a, b), c order by a, b, c; }
step again { select o, n, p from generate_series(1, 3) o, lateral (select grouping(a, b) n, percentile_disc(0.5) within group (order by id + o) p from gf_t where id < 6 * o group by rollup (a, b) having count(*) > 3) q order by o, n, p; }

permutation disc arr chain few again
permutation rows disc arr text chain few again
