# Rows locked where a subquery finds a match that no equality names, so the semi join is a nested loop: a waiter reads
# the locked row's newest version again, against the inner row its first match named.

setup
{
  CREATE TABLE job (id int PRIMARY KEY, need int, state text);
  INSERT INTO job SELECT g, g * 10, 'new' FROM generate_series(1, 6) g;
  CREATE TABLE worker (id int PRIMARY KEY, room int, busy bool);
  INSERT INTO worker SELECT g, g, false FROM generate_series(1, 45) g;
  CREATE INDEX worker_room ON worker (room);
}

setup { VACUUM ANALYZE job, worker; }

teardown { DROP TABLE job, worker; }

session s1
step b1      { BEGIN; }
step grow    { UPDATE job SET need = 100 WHERE id = 1; }
step touch   { UPDATE job SET state = 'seen' WHERE id = 1; }
step shift   { UPDATE worker SET busy = true; }
step gone    { DELETE FROM job WHERE id = 1; }
step c1      { COMMIT; }

session s2
setup        { SET enable_seqscan = off; SET enable_bitmapscan = off; }
step b2      { BEGIN; }
step all     { SELECT id, need, state FROM job j WHERE EXISTS (SELECT FROM worker w WHERE w.room > j.need AND NOT w.busy) FOR UPDATE; }
step first   { SELECT id, need, state FROM job j WHERE EXISTS (SELECT FROM worker w WHERE w.room > j.need) ORDER BY id LIMIT 1 FOR UPDATE; }
step skip    { SELECT id, need, state FROM job j WHERE EXISTS (SELECT FROM worker w WHERE w.room > j.need) ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED; }
step sorted  { SELECT id, need, state FROM job j WHERE EXISTS (SELECT FROM worker w WHERE w.room > j.need) ORDER BY state, id LIMIT 2 FOR UPDATE; }
step twice   { SELECT id, need, state FROM job j WHERE EXISTS (SELECT FROM worker w WHERE w.room > j.need) AND EXISTS (SELECT FROM worker v WHERE v.room < j.need) FOR UPDATE; }
step c2      { COMMIT; }

session s3
step nowait  { SELECT id FROM job WHERE id < 6 ORDER BY id FOR UPDATE SKIP LOCKED; }

permutation b2 all nowait c2
permutation b1 grow all c1
permutation b1 touch all c1
permutation b1 touch shift all c1
permutation b1 gone all c1
permutation b1 grow first c1
permutation b1 touch first c1
permutation b1 grow b2 skip nowait c1 c2
permutation b1 grow sorted c1
permutation b1 touch sorted c1
permutation b1 grow twice c1
permutation b1 touch twice c1
