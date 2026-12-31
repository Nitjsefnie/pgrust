# PostgreSQL's planner finds no join order for this statement and says so. That is an error of the statement: the session, its
# settings and its open transaction's savepoint stay.

setup
{
  CREATE TABLE pe_t (id int PRIMARY KEY, a int, b text, d date, p int);
  INSERT INTO pe_t SELECT g, g%5, 'b'||g, date '2024-01-01'+g, g%4 FROM generate_series(1,20) g;
  CREATE FUNCTION pe_f(int) RETURNS TABLE(k int) LANGUAGE sql STABLE AS 'SELECT id FROM pe_t WHERE a=$1';
  ANALYZE pe_t;
}

teardown
{
  DROP FUNCTION pe_f; DROP TABLE pe_t;
}

session s1
step begin	{ SET application_name = 'kept'; BEGIN; INSERT INTO pe_t VALUES (21); SAVEPOINT s; }
step fails
{
  SELECT count(*) FROM (SELECT FROM pe_f(1) x1(a) LEFT JOIN (SELECT id, CASE WHEN d IS DISTINCT FROM d THEN d END FROM pe_t) x2 ON x1.a=id
    CROSS JOIN LATERAL (SELECT x2 a, x6 d FROM pe_t x5 JOIN pe_t x6 ON x5.id=x6.p JOIN pe_t x7 ON true JOIN pe_t x8 ON x5.id=x8.a) x4
    GROUP BY ROLLUP(d, x4.a)) s;
}
step back	{ ROLLBACK TO s; SELECT count(*), current_setting('application_name') AS name FROM pe_t; COMMIT; }

permutation begin fails back
