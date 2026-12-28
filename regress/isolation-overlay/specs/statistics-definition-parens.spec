# The definition of extended statistics is parsed again, by ALTER TABLE and by a dump, so its expressions keep every parenthesis
# (PostgreSQL 79f1f2346abc, branch 18, after 18.7).  The list of columns that psql shows stays as it was.

setup
{
    CREATE OPERATOR < (FUNCTION = repeat, LEFTARG = text, RIGHTARG = int);
    CREATE TABLE sdp (a text, b int, c int);
    CREATE STATISTICS sdp_similar ON b, (substring((a < 1) SIMILAR a ESCAPE '#')) FROM sdp;
    CREATE STATISTICS sdp_sum ON (b * 2 + c), c FROM sdp;
}

teardown
{
    DROP TABLE sdp;
    DROP OPERATOR < (text, int);
}

session s
step show  { SELECT stxname, pg_get_statisticsobjdef(oid), pg_get_statisticsobjdef_columns(oid)
             FROM pg_statistic_ext WHERE stxrelid = 'sdp'::regclass ORDER BY stxname; }
step alter { ALTER TABLE sdp ALTER COLUMN b TYPE bigint; }

permutation show alter show
