select count(*), sum(amount), min(at), max(at) from entry_columns where amount between 10 and 500;
select account % 100, count(*), sum(amount) from entry_columns group by 1 order by 3 desc limit 10;
select note, count(*) from entry_columns where note like 'note 1%' group by note order by 2 desc, 1 limit 10;
