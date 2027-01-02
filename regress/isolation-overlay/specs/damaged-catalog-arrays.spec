# A superuser's UPDATE leaves an array of a catalog row with a NULL, two dimensions or too few elements: what reads it gives
# PostgreSQL's error, or does not read it, and the session goes on

setup
{
    CREATE TABLE dca (a int NOT NULL, b int, UNIQUE (a, b));
    CREATE TABLE dcf (x int, y int, FOREIGN KEY (x, y) REFERENCES dca (a, b));
    CREATE STATISTICS dcs (ndistinct) ON a, b FROM dca;
    CREATE FUNCTION dcq(a int, OUT b int, INOUT c text) LANGUAGE sql SET work_mem = '1MB' AS 'SELECT 1, $2';
    CREATE FUNCTION dcp(a int, OUT b int) LANGUAGE plpgsql AS 'BEGIN b := a; END';
}

teardown { DROP TABLE dcf, dca; DROP FUNCTION dcq, dcp; }

session s
step b      { BEGIN; }
step r      { ROLLBACK; }
step types  { UPDATE pg_proc SET proallargtypes = ARRAY[23,NULL,25]::oid[] WHERE proname IN ('dcq', 'dcp'); }
step modes  { UPDATE pg_proc SET proargmodes = ARRAY['i']::"char"[] WHERE proname IN ('dcq', 'dcp'); }
step names  { UPDATE pg_proc SET proargnames = ARRAY['a'] WHERE proname IN ('dcq', 'dcp'); }
step noname { UPDATE pg_proc SET proargnames = ARRAY['a',NULL,'c'] WHERE proname = 'dcq'; }
step trf    { UPDATE pg_proc SET protrftypes = ARRAY[23,NULL]::oid[] WHERE proname IN ('dcq', 'dcp'); }
step config { UPDATE pg_proc SET proconfig = ARRAY[ARRAY['a=1','b=2']] WHERE proname = 'dcq'; }
step def    { SELECT pg_get_functiondef('dcq'::regproc); }
step args   { SELECT pg_get_function_arguments('dcq'::regproc); }
step result { SELECT pg_get_function_result('dcq'::regproc); }
step call   { SELECT * FROM dcq(1, 'x'); }
step plcall { SELECT dcp(1); }
step keys   { UPDATE pg_constraint SET conkey = ARRAY[1,NULL]::int2[] WHERE conrelid = 'dcf'::regclass; }
step ops    { UPDATE pg_constraint SET conpfeqop = ARRAY[96]::oid[] WHERE conrelid = 'dcf'::regclass; }
step one    { UPDATE pg_constraint SET conkey = ARRAY[1,2]::int2[] WHERE conrelid = 'dca'::regclass AND contype = 'n'; }
step condef { SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid IN ('dca'::regclass, 'dcf'::regclass) ORDER BY conname; }
step fill   { INSERT INTO dca VALUES (1, 2); INSERT INTO dcf VALUES (1, 2); }
step kind   { UPDATE pg_statistic_ext SET stxkind = ARRAY[ARRAY['d','f']]::"char"[] WHERE stxname = 'dcs'; }
step stat   { SELECT pg_get_statisticsobjdef(oid) FROM pg_statistic_ext WHERE stxname = 'dcs'; }

permutation b types def r b types args r b types result r
permutation b modes def r b modes call r b modes plcall r
permutation b names args r b names result r b names plcall r b noname args r
permutation b trf def r b trf args r b config def r
permutation b keys condef r b keys fill r b ops fill r b one condef r
permutation b kind stat r def condef stat
