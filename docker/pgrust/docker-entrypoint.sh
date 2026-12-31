#!/usr/bin/env bash
# Entrypoint of the pgrust image, compatible with the official postgres image's main env vars:
#   POSTGRES_PASSWORD (required unless POSTGRES_HOST_AUTH_METHOD=trust)
#   POSTGRES_USER (default postgres), POSTGRES_DB (default $POSTGRES_USER)
#   POSTGRES_INITDB_ARGS, POSTGRES_HOST_AUTH_METHOD (default scram-sha-256), PGDATA
#   POSTGRES_PASSWORD_FILE, POSTGRES_USER_FILE, POSTGRES_DB_FILE, POSTGRES_INITDB_ARGS_FILE: the value read from a file
#   /docker-entrypoint-initdb.d/*.sh|*.sql|*.sql.gz run once on first init.
set -Eeo pipefail

PGBIN=/usr/local/pgrust/bin

# VAR from the file VAR_FILE names (a Docker or Compose secret), as the official image reads it
file_env() {
	local var="$1" file="$1_FILE"
	if [ -n "${!var:-}" ] && [ -n "${!file:-}" ]; then
		echo >&2 "error: both $var and $file are set (but are exclusive)"
		exit 1
	fi
	if [ -n "${!file:-}" ]; then
		local val
		val="$(< "${!file}")"
		export "$var"="$val"
	fi
	unset "$file"
}

# before the script runs again as the postgres user, who may not read the files
if [ "${1:-}" = postgres ] || [ "${1:0:1}" = '-' ]; then
	for v in POSTGRES_PASSWORD POSTGRES_USER POSTGRES_DB POSTGRES_INITDB_ARGS; do file_env "$v"; done
fi

: "${PGDATA:=/var/lib/postgresql/data}"
: "${POSTGRES_USER:=postgres}"
: "${POSTGRES_DB:=$POSTGRES_USER}"
: "${POSTGRES_HOST_AUTH_METHOD:=scram-sha-256}"
export PGDATA POSTGRES_USER POSTGRES_DB
# Init scripts call plain `psql` (like with the official image); point it at our socket.
export PGHOST="${PGHOST:-/var/run/postgresql}"

# `docker run img -c foo=bar` -> postgres -c foo=bar
if [ "${1:0:1}" = '-' ]; then
	set -- postgres "$@"
fi

if [ "$1" != 'postgres' ]; then
	exec "$@"
fi

# Re-exec as the postgres user after fixing ownership.
if [ "$(id -u)" = '0' ]; then
	mkdir -p "$PGDATA" /var/run/postgresql
	chown -R postgres:postgres "$PGDATA" /var/run/postgresql
	chmod 700 "$PGDATA"
	exec gosu postgres "${BASH_SOURCE[0]}" "$@"
fi

# Deep-recursion headroom (README: ulimit -s 65520 KiB). Kubernetes has no
# per-pod ulimit knob, so raise the soft limit as far as the hard limit allows
# and say so when that is short of what pgrust wants.
want_stack=65520
hard_stack="$(ulimit -Hs)"
if [ "$hard_stack" = unlimited ] || [ "$hard_stack" -ge "$want_stack" ]; then
	ulimit -s "$want_stack"
else
	ulimit -s "$hard_stack"
	echo >&2 "warning: stack hard limit is ${hard_stack} KiB (< ${want_stack} KiB); deep recursion may hit max_stack_depth"
fi
cur_stack="$(ulimit -s)"
[ "$cur_stack" = unlimited ] && cur_stack=$want_stack
max_depth=$(( cur_stack - 1024 < 60000 ? cur_stack - 1024 : 60000 ))
echo "pgrust entrypoint: main-thread stack $(ulimit -s) KiB"

if [ ! -s "$PGDATA/PG_VERSION" ]; then
	if [ -z "${POSTGRES_PASSWORD:-}" ] && [ "$POSTGRES_HOST_AUTH_METHOD" != trust ]; then
		echo >&2 'error: database is uninitialized and POSTGRES_PASSWORD is not set.'
		echo >&2 '       Set POSTGRES_PASSWORD, or POSTGRES_HOST_AUTH_METHOD=trust (testing only).'
		exit 1
	fi

	# md5 tells initdb to store passwords as MD5; the md5 line below takes SCRAM ones too, as in the official image
	auth_host="$POSTGRES_HOST_AUTH_METHOD"
	if [ "$auth_host" = md5 ]; then auth_host=scram-sha-256; fi
	run_initdb() {
		# shellcheck disable=SC2086
		"$PGBIN/initdb" -D "$PGDATA" -U "$POSTGRES_USER" --encoding UTF8 \
			--auth-local=trust --auth-host="$auth_host" "$@" $POSTGRES_INITDB_ARGS
	}
	# the password goes through a pipe: a file would stay behind when initdb fails
	if [ -n "${POSTGRES_PASSWORD:-}" ]; then
		run_initdb --pwfile=<(printf '%s\n' "$POSTGRES_PASSWORD")
	else
		run_initdb
	fi

	{
		echo
		echo "host all all all $POSTGRES_HOST_AUTH_METHOD"
	} >> "$PGDATA/pg_hba.conf"

	# Temporary socket-only server for POSTGRES_DB + init scripts.
	"$PGBIN/postgres" -D "$PGDATA" -k /var/run/postgresql -c listen_addresses= \
		-c io_method=sync -c max_stack_depth="$max_depth" &
	tmp_pid=$!
	for _ in $(seq 1 60); do
		"$PGBIN/psql" -h /var/run/postgresql -U "$POSTGRES_USER" -d postgres -Atqc 'select 1' >/dev/null 2>&1 && break
		sleep 1
	done

	psql_init=("$PGBIN/psql" -v ON_ERROR_STOP=1 -h /var/run/postgresql -U "$POSTGRES_USER" -d postgres -q)
	if [ "$POSTGRES_DB" != postgres ]; then
		"${psql_init[@]}" -c "CREATE DATABASE \"$POSTGRES_DB\""
	fi
	for f in /docker-entrypoint-initdb.d/*; do
		[ -e "$f" ] || continue
		# shellcheck source=/dev/null
		case "$f" in
			# an executable script is a program of its own: its `exit 0` ends it alone
			*.sh)
				if [ -x "$f" ]; then
					echo "running $f"; "$f"
				else
					echo "sourcing $f"; . "$f"
				fi ;;
			*.sql)    echo "running $f"; "${psql_init[@]}" -d "$POSTGRES_DB" -f "$f" ;;
			*.sql.gz) echo "running $f"; gunzip -c "$f" | "${psql_init[@]}" -d "$POSTGRES_DB" ;;
			*)        echo "ignoring $f" ;;
		esac
	done

	kill -INT "$tmp_pid"
	wait "$tmp_pid" || true
	echo 'pgrust init process complete; ready for start up.'
fi

# roles that run programs or read files can read the server's environment
unset "${!POSTGRES_@}"
shift
# A cluster of an older image has no listen_addresses in its file: it goes on listening everywhere, by a first line that
# every other setting outranks (on the command line when the file cannot be written).
conf="$PGDATA/postgresql.conf"
if ! grep -Eiqs "^[[:space:]]*(listen_addresses|#listen_addresses = '\*')" "$conf"; then
	sed -i --follow-symlinks "1i listen_addresses = '*'" "$conf" || set -- -c listen_addresses='*' "$@"
fi
exec "$PGBIN/postgres" -D "$PGDATA" -k /var/run/postgresql \
	-c io_method=sync -c max_stack_depth="$max_depth" "$@"
