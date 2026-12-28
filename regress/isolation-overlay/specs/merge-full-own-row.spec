# A MERGE over a merge full join, whose target row without a source row waited for another session: the recheck joins that row with no
# source row, never with the last one the join had read.  money has no hash operators, so the plan is a merge join.

setup
{
    CREATE TABLE mfo_t (id int, j money, h int);
    CREATE TABLE mfo_s (k money PRIMARY KEY, v int);
    INSERT INTO mfo_s SELECT i, i FROM generate_series(1, 2000) i;
    INSERT INTO mfo_t SELECT i, CASE WHEN i <= 4 THEN i ELSE 5000 + i END, 0 FROM generate_series(1, 12) i;
    ANALYZE mfo_s, mfo_t;
}

teardown
{
    DROP TABLE mfo_t, mfo_s;
}

session a
setup         { BEGIN; }
step touch    { UPDATE mfo_t SET h = 3 WHERE id = 7; }
step rekey    { UPDATE mfo_t SET j = 2000 WHERE id = 12; }
step commit   { COMMIT; }

session b
step delete   { MERGE INTO mfo_t USING mfo_s ON j = k
                WHEN NOT MATCHED BY SOURCE THEN DELETE
                WHEN NOT MATCHED AND k > 1998::money THEN INSERT VALUES (v + 200, k, 7); }
step update   { MERGE INTO mfo_t USING mfo_s ON j = k
                WHEN NOT MATCHED BY SOURCE THEN UPDATE SET h = -1
                WHEN NOT MATCHED AND k > 1999::money THEN INSERT VALUES (v + 200, k, 7)
                WHEN MATCHED THEN UPDATE SET h = v + 10; }
step show     { SELECT * FROM mfo_t ORDER BY id, h; }

permutation touch delete commit show
permutation touch update commit show
permutation rekey update commit show
