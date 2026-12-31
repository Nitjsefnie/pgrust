# The columnar tables' access method names a handler no PostgreSQL has, so that one cannot take such a table for an empty
# heap. A database whose row names the heap's, as earlier releases wrote it, is mended by the maintenance worker.

setup
{
  DO $$ BEGIN CREATE ACCESS METHOD pgrcolumnar TYPE TABLE HANDLER heap_tableam_handler;
  EXCEPTION WHEN duplicate_object THEN NULL; END $$;
  CREATE TABLE ownh(id int) USING pgrcolumnar;
  INSERT INTO ownh SELECT generate_series(1, 5000);
  CREATE PROCEDURE ownh_wait() LANGUAGE plpgsql AS $$ BEGIN
    FOR i IN 1 .. 300 LOOP
      EXIT WHEN (SELECT amhandler <> 'heap_tableam_handler'::regproc FROM pg_am WHERE amname = 'pgrcolumnar');
      COMMIT;
      PERFORM pg_sleep(0.1);
    END LOOP;
  END $$;
}

teardown
{
  DROP TABLE ownh;
  DROP PROCEDURE ownh_wait;
}

session s1
step named	{ SELECT amhandler, prosrc, pronamespace::regnamespace FROM pg_am JOIN pg_proc p ON p.oid = amhandler WHERE amname = 'pgrcolumnar'; }
step older	{ UPDATE pg_am SET amhandler = 'heap_tableam_handler'::regproc WHERE amname = 'pgrcolumnar'; }
step wait	{ CALL ownh_wait(); }
step rows	{ SELECT count(*), sum(id) FROM ownh; }
step again	{ CREATE ACCESS METHOD pgrcolumnar TYPE TABLE HANDLER pg_catalog.pgrcolumnar_handler; }
step other	{ CREATE ACCESS METHOD othercol TYPE TABLE HANDLER pgrcolumnar_handler; }

permutation named rows older wait named rows again other
