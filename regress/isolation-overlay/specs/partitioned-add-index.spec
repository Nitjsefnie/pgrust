# ALTER TABLE adds a primary key and an index to a partitioned table, which has no storage of its own: one without an
# access method, one that names the column store for its partitions, its index built anew under a changed type

setup
{
    CREATE TABLE pai_h (k int, d int, c text COLLATE "C") PARTITION BY RANGE (d);
    CREATE TABLE pai_h1 PARTITION OF pai_h FOR VALUES FROM (0) TO (400);
    CREATE TABLE pai_c (k int, d int, c text COLLATE "C") PARTITION BY RANGE (d) USING pgrcolumnar;
    CREATE TABLE pai_c1 PARTITION OF pai_c FOR VALUES FROM (0) TO (400) USING pgrcolumnar;
    INSERT INTO pai_h SELECT g, g % 400, 'c' || g FROM generate_series(1, 2000) g;
    INSERT INTO pai_c SELECT * FROM pai_h;
}

teardown { DROP TABLE pai_h, pai_c; }

session s
step pk   { ALTER TABLE pai_h ADD PRIMARY KEY (k, d); CREATE INDEX ON pai_h (c); CREATE INDEX ON pai_c (k); }
step type { ALTER TABLE pai_h ALTER k TYPE bigint, ALTER c TYPE text; ALTER TABLE pai_c ALTER k TYPE bigint; }
step add  { ALTER TABLE pai_h ADD z int DEFAULT 3, ADD UNIQUE (z, k, d); ALTER TABLE pai_c ADD z int DEFAULT 3; }
step sel  { SET enable_seqscan = off; SELECT count(*), max(c), sum(z) FROM pai_h WHERE c > 'c9'; SELECT count(*), max(c), sum(z) FROM pai_c WHERE k > 1990; }
step idx  { SELECT indexrelid::regclass, indisvalid FROM pg_index WHERE indrelid IN ('pai_h'::regclass, 'pai_h1'::regclass, 'pai_c'::regclass, 'pai_c1'::regclass) ORDER BY indexrelid::regclass::text COLLATE "C"; }

permutation pk type add sel idx
