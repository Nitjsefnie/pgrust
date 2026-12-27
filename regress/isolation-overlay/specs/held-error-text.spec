# An error raised behind rows its statement already completed is given to the client after them, with its own text and SQLSTATE: it read
# "program reported an error without a message (raise code 7)", which no exception block could name.

setup
{
 CREATE TABLE he_z (s text);
 INSERT INTO he_z VALUES ('1'), ('x');
 CREATE FUNCTION he_f() RETURNS SETOF int LANGUAGE sql AS 'SELECT s::int FROM he_z';
}

teardown	{ DROP FUNCTION he_f(); DROP TABLE he_z; }

session s1
setup		{ SET client_min_messages = notice; }
step plain	{ SELECT he_f(); }
step caught
{
 DO $$
 BEGIN
  PERFORM he_f();
 EXCEPTION WHEN invalid_text_representation THEN
  RAISE NOTICE 'caught: %', sqlerrm;
 END $$;
}

permutation plain caught
