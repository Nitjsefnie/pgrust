# An Append in a second InitPlan reuses the slot the arms of a MergeAppend fed in the first: the two extremes of a partitioned
# table by two indexes, either way round, and over partitions of one InitPlan's own.

setup
{
  create table aam (id int, v int) partition by range (id);
  create table aam1 partition of aam for values from (0) to (500);
  create table aam2 partition of aam for values from (500) to (5000);
  insert into aam select g, (g * 7919) % 1000 from generate_series(1, 3000) g;
  create index on aam (id);
  create index on aam (v, id);
  analyze aam;
}

teardown
{
  drop table aam;
}

session s
step plan { explain (costs off) select max(v), min(id) from aam; }
step two { select max(v), min(id) from aam; }
step turned { select min(id), max(v) from aam; }
step last { select min(v), max(id) from aam where id > 700; }
step four { select max(v), min(id), min(v), max(id) from aam; }
step rows { select (select max(v) + min(id) from aam where id > g * 400) from generate_series(1, 3) g; }

permutation plan two turned last four rows
