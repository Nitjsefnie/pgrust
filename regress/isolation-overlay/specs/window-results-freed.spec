# A running aggregate of a window keeps its last result alone, and its state once; a view's INSTEAD OF trigger takes an
# INSERT .. ON CONFLICT DO NOTHING; a sequence is no target of a write; a version among a column's options is ignored.
# An aggregate whose transition is VOLATILE may stand twice in one window.

setup
{
  create table wr_t as select g id from generate_series(1, 3000) g;
  create function wr_held() returns boolean language sql volatile as $$ select sum(used_bytes) < 20000000 from pg_backend_memory_contexts $$;
  create aggregate wr_text(text) (sfunc = textcat, stype = text, initcond = '');
  create function wr_add(int, int) returns int language plpgsql volatile as $$ begin return $1 + $2; end $$;
  create aggregate wr_sum(int) (sfunc = wr_add, stype = int, initcond = '0');
  create domain wr_pos as int check (value > 0);
  create table wr_b (id int primary key, v text);
  create view wr_v as select * from wr_b;
  create function wr_row() returns trigger language plpgsql as $$ begin insert into wr_b values (new.id, new.v || '!') on conflict do nothing; return new; end $$;
  create trigger wr_in instead of insert on wr_v for each row execute function wr_row();
  create sequence wr_s;
}

teardown
{
  drop view wr_v;
  drop table wr_t, wr_b;
  drop function wr_held, wr_row;
  drop aggregate wr_text(text);
  drop aggregate wr_sum(int);
  drop function wr_add;
  drop domain wr_pos;
  drop sequence wr_s;
}

session s1
step rows { set pgrust.gravity_admit = shape; }
step agg { select length(s), held from (select id, string_agg('xxxxxxxxxxxxxxxxxxxx', ',') over (order by id) s, case when id = 3000 then wr_held() end held from wr_t) q where id = 3000; }
step state { select length(s), held from (select id, wr_text('xxxxxxxxxxxxxxxxxxxx') over (order by id) s, case when id = 3000 then wr_held() end held from wr_t) q where id = 3000; }
step framed { select length(s), held from (select id, wr_text('xxxxxxxxxxxxxxxxxxxx') over (order by id rows unbounded preceding) s, case when id = 3000 then wr_held() end held from wr_t) q where id = 3000; }
step twice { select id, wr_sum(id) over w a, sum(id) over w b, wr_sum(id) over w c from wr_t where id < 5 window w as (order by id); }
step pos { select id, sum(id::wr_pos) over w a, sum(id::wr_pos) over w b from wr_t where id < 5 window w as (order by id); }
step view { insert into wr_v values (1, 'a'), (2, 'b') on conflict do nothing returning *; }
step again { insert into wr_v values (2, 'c'), (3, 'c') on conflict do nothing; }
step seen { select * from wr_b order by id; }
step seq { update wr_s set last_value = 5; }
step opts { alter table wr_b alter v set (pg_attver = 3); }
step both { alter table wr_b alter v set (n_distinct = 5, pg_attver = 3); }
step opt { select o from pg_attribute, unnest(attoptions) o where attrelid = 'wr_b'::regclass and o not like 'pg_attver%'; }

permutation agg state framed twice pos view again seen seq opts both opt
permutation rows agg state framed twice pos view again seen seq
