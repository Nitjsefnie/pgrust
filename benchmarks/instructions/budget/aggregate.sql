select branch, count(*), sum(balance), avg(balance), min(opened) from account group by branch order by branch;
select note, count(*), sum(amount) from entry where at >= '2024-03-01' group by note order by 3 desc, 1 limit 10;
select count(distinct account), count(distinct note) from entry;
select date_trunc('month', at), sum(amount) filter (where amount > 0) from entry group by 1 order by 1;
