#!/usr/bin/env python3
"""Kill a server container at random moments under mixed load; hold what it then shows against a model of the acknowledged rows kept here.

  crash-loop.py --image IMAGE --dir DIR [--rounds 50] [--modes kill,child,power,immediate,twice,standby?] [--seed 1] [--port 18510]
                       [--name pgrust-crash-loop] [--columnar] [--settle 1.0,6.0] [-c GUC=VALUE ...]

kill      SIGKILL to every process of the container        child      SIGKILL to the process that holds the sessions; the server restarts itself
twice     kill, start, kill again inside the recovery     immediate  pg_ctl stop -m immediate
power     the data lie on an ext4 loop mount (--power): the file system is shut down without flushing its log, as when the machine loses power. Only with GITHUB_ACTIONS=true.
          Every round of a --power run can use any mode.
full      (--power) the file system is filled up to a few MiB, the load goes on, then there is room again; fullkill: killed and started while it is full
          Needs root, docker, psycopg 3.
Exit 1 with the lines "WRONG ..." when a check fails; DIR keeps the data and the log of the failing round."""
import argparse
import collections
import ctypes
import fcntl
import hashlib
import os
import random
import re
import subprocess
import sys
import threading
import time
import traceback
from typing import Any
import psycopg  # pyright: ignore[reportMissingImports]  # pylint: disable=import-error
from psycopg import errors as E  # pyright: ignore[reportMissingImports]  # pylint: disable=import-error

A = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
A.add_argument('--image', default='ghcr.io/nitjsefnie/pgrust:latest'); A.add_argument('--dir', required=True)
A.add_argument('--rounds', type=int, default=50); A.add_argument('--modes', default='kill,child,twice,immediate')
A.add_argument('--seed', type=int, default=1); A.add_argument('--port', type=int, default=18510)
A.add_argument('--name', default='pgrust-crash-loop'); A.add_argument('--columnar', action='store_true')
A.add_argument('--power', action='store_true'); A.add_argument('--size', default='1400M'); A.add_argument('--settle', default='0.5,6')
A.add_argument('--keep-before', action='store_true', help='copies the data as the crash left them, before the restart, of the last two rounds'); A.add_argument('--workers', type=int, default=5); A.add_argument('--keep-going', action='store_true'); A.add_argument('--no-maint', action='store_true')
A.add_argument('-c', dest='guc', action='append', default=[])
a = A.parse_args(); a.dir = os.path.abspath(a.dir)


def throwaway():
    if os.environ.get('GITHUB_ACTIONS') != 'true': sys.exit('refused: a forced file system shutdown or a loop mount belongs on a throwaway machine (GITHUB_ACTIONS=true), never on a server')


if a.power or re.search('power|full', a.modes): throwaway()
R = random.Random(a.seed)
DSN = f'host=127.0.0.1 port={a.port} user=postgres password=x dbname=postgres connect_timeout=5'
DATA = os.path.join(a.dir, 'mnt' if a.power else 'data'); IMG = os.path.join(a.dir, 'disk.img')
T0 = time.time(); wrong = []; stats = collections.Counter(); errs = collections.Counter(); loglines = collections.Counter()


def say(*x): print(f'{time.time()-T0:7.1f}', *x, flush=True)
def bad(*x): wrong.append(' '.join(map(str, x))); say('WRONG', *x)


def sh(*c, check=True, **k):
    p = subprocess.run(c, capture_output=True, text=True, **k)
    if check and p.returncode: raise RuntimeError(f'{c}: {p.stderr[-400:]}')
    return p.stdout + p.stderr


def connect(dsn, **options) -> Any:
    return psycopg.connect(dsn, **options)


def text(seed):
    """the value a seed stands for; its size is part of the seed"""
    n = (10, 10, 40, 300, 3000, 9000, 60000, 300000)[seed % 8]
    h = hashlib.sha512(str(seed).encode()).hexdigest()
    if seed % 3 == 0: return (h * (n // 128 + 1))[:n]           # compresses
    r = random.Random(seed); return ''.join(f'{r.getrandbits(256):064x}' for _ in range(n // 64 + 1))[:n]


MD5 = {}


def md5(seed):
    if seed not in MD5: MD5[seed] = hashlib.md5(text(seed).encode()).hexdigest()
    return MD5[seed]


GUC = ['max_prepared_transactions=20', 'checkpoint_timeout=30s', 'max_wal_size=96MB', 'min_wal_size=32MB', 'wal_level=logical', 'autovacuum_naptime=1s',
       'log_checkpoints=off', 'lock_timeout=3s', 'max_connections=50', 'log_min_messages=warning', 'autovacuum_vacuum_cost_delay=0'] + a.guc


def up(first=False):
    if first:
        sh('docker', 'rm', '-fv', a.name, check=False)
        if a.power:
            throwaway(); sh('umount', DATA, check=False); os.makedirs(DATA, exist_ok=True)
            sh('truncate', '-s', a.size, IMG); sh('mkfs.ext4', '-q', '-F', IMG); sh('mount', '-o', 'loop', IMG, DATA)
        else: sh('rm', '-rf', DATA); os.makedirs(DATA)
        sh('docker', 'run', '-d', '--name', a.name, '--memory', '2g', '--memory-swap', '2g', '--cpus', '1.5', '--log-opt', 'max-size=50m', '--log-opt', 'max-file=2',
           '--ulimit', 'core=0', '--no-healthcheck', '-e', 'POSTGRES_PASSWORD=x', '-e', 'PGDATA=/crash/pg', '-e', 'TZ=UTC', '-p', f'127.0.0.1:{a.port}:5432', '-v', f'{DATA}:/crash',
           a.image, 'postgres', *[x for g in GUC for x in ('-c', g)])
    else: sh('docker', 'start', a.name)


def wait(limit=180):
    t = time.time(); last = ''
    while time.time() - t < limit:
        try:
            with connect(DSN, autocommit=True) as c: c.execute('select 1'); return time.time() - t
        except psycopg.Error as e: last = str(e)
        if sh('docker', 'inspect', '-f', '{{.State.Running}}', a.name).strip() != 'true':
            time.sleep(1); break
        time.sleep(.1)
    bad('server does not come back:', last.strip()[-200:], '| log:', sh('docker', 'logs', '--tail', '15', a.name)[-1800:]); return None


def server_pid():
    top = int(sh('docker', 'inspect', '-f', '{{.State.Pid}}', a.name)); kids = sh('ps', '-o', 'pid=', '--ppid', str(top), check=False).split() if top else []; return top, [int(k) for k in kids]


def goingdown(path):
    throwaway()
    if not os.path.ismount(path) or os.stat(path).st_dev == os.stat('/').st_dev: sys.exit(f'refused: {path} is not a mount of its own; the shutdown would hit the file system under it')
    fd = os.open(path, os.O_RDONLY); fcntl.ioctl(fd, 0x8004587d, ctypes.c_uint32(2)); os.close(fd)   # EXT4_IOC_SHUTDOWN, NOLOGFLUSH


def fill(left):
    sh('rm', '-f', DATA + '/ballast'); v = os.statvfs(DATA); n = v.f_bavail * v.f_frsize - left
    if n > 0: sh('fallocate', '-l', str(n), DATA + '/ballast', check=False)


def crash(mode):
    if mode == 'full':
        top, kids = server_pid(); say('disk full for a while; processes', top, kids, 'running', sh('docker', 'inspect', '-f', '{{.State.Running}}', a.name).strip())
        sh('rm', '-f', DATA + '/ballast'); return sh('docker', 'inspect', '-f', '{{.State.Running}}', a.name).strip() != 'true'
    if mode == 'fullkill':
        sh('docker', 'kill', a.name, check=False); sh('docker', 'start', a.name); time.sleep(4); sh('docker', 'kill', a.name, check=False); sh('rm', '-f', DATA + '/ballast'); return True
    if mode == 'child':
        top, kids = server_pid()
        if kids: os.kill(R.choice(kids), 9); stats['child'] += 1; return False
        mode = 'kill'
    if mode == 'immediate':
        sh('docker', 'exec', '-u', 'postgres', a.name, 'bash', '-c', 'PATH=$PATH:/usr/lib/postgresql/18/bin; pg_ctl stop -m immediate -D $PGDATA', check=False)
        sh('docker', 'kill', a.name, check=False); return True
    if mode == 'power':
        throwaway(); goingdown(DATA); sh('docker', 'kill', a.name, check=False); sh('docker', 'wait', a.name, check=False)
        for _ in range(50):
            if subprocess.run(['umount', DATA], capture_output=True).returncode == 0: break
            time.sleep(.2)
        else: raise RuntimeError('umount')
        sh('mount', '-o', 'loop', IMG, DATA); return True
    sh('docker', 'kill', a.name, check=False); return True


SCHEMA = '''
create extension if not exists amcheck; create extension if not exists pg_trgm; create extension if not exists btree_gist;
create table kv(w int, k int, v int, t text, sq bigint default null, primary key(w,k)) with (autovacuum_vacuum_scale_factor=0.02, autovacuum_analyze_scale_factor=0.02);
create index kv_v on kv(v); create index kv_h on kv using hash(v); create index kv_b on kv using brin(v) with (pages_per_range=4, autosummarize=on);
create index kv_g on kv using gist(v); create index kv_gin on kv using gin(left(t,24) gin_trgm_ops); create index kv_sp on kv using spgist(left(t,40)); create index kv_part on kv(k) include (v) where v%2=0;
create table pt(w int, k int, v int, t text, primary key(w,k)) partition by hash(w,k); create table pt0 partition of pt for values with (modulus 2, remainder 0);
create table pt1 partition of pt for values with (modulus 2, remainder 1); create index on pt(v);
create table ext(w int, k int, v int, t text, primary key(w,k)) with (fillfactor=60); alter table ext alter t set storage external;
create unlogged table ul(a int primary key, b text); create sequence s1; create sequence s2 cache 20;
create materialized view mv as select v%10 as g, count(*) c from kv group by 1;
'''
TABS = ['kv', 'pt', 'ext']


class Worker:
    """keys of one worker are its own: cur is what the server acknowledged, pend the other state a broken COMMIT may have left"""

    def __init__(self, w): self.w = w; self.cur = {}; self.pend = None; self.gid = None; self.seq = 0; self.r = random.Random(a.seed * 1000 + w); self.n = 0; self.hist = collections.deque(maxlen=6)

    def one(self, c):
        r = self.r; new = dict(self.cur); seqs = 0; self.n += 1; log = []; stage = 'body'
        def ex(q, *p): log.append(f'{q[:90]} {str(p)[:60]}'); return c.execute(q, p, prepare=r.random() < .5)

        def op():
            nonlocal seqs
            t = r.choice(TABS); mine = [k for (tt, k) in new if tt == t]; x = r.random(); sd = r.getrandbits(40); v = r.randrange(1000)
            if x < .3 or not mine:
                k = r.randrange(4000)
                if (t, k) in new: return
                if t == 'kv': seqs = max(seqs, ex("insert into kv values(%s,%s,%s,%s,nextval('s1')) returning sq", self.w, k, v, text(sd)).fetchone()[0])
                else: ex(f'insert into {t}(w,k,v,t) values(%s,%s,%s,%s)', self.w, k, v, text(sd))
                new[t, k] = (v, sd)
            elif x < .42:
                k = r.choice(mine); n = ex(f'update {t} set v=%s where w=%s and k=%s', v, self.w, k).rowcount; new[t, k] = (v, new[t, k][1])
                if n != 1: bad(f'update of an own row of {t} hit {n} rows: w={self.w} k={k}')
            elif x < .5: k = r.choice(mine); ex(f'update {t} set v=%s, t=%s where w=%s and k=%s', v, text(sd), self.w, k); new[t, k] = (v, sd)
            elif x < .58:
                lo = r.randrange(1000); hi = lo + 40; ex(f'update {t} set v=v+1 where w=%s and v between %s and %s', self.w, lo, hi)
                for k in mine:
                    if lo <= new[t, k][0] <= hi: new[t, k] = (new[t, k][0] + 1, new[t, k][1])
            elif x < .7:
                k = r.choice(mine); n = ex(f'delete from {t} where w=%s and k=%s', self.w, k).rowcount; del new[t, k]
                if n != 1: bad(f'delete of an own row of {t} hit {n} rows: w={self.w} k={k}')
            elif x < .74:
                lo = r.randrange(4000); ex(f'delete from {t} where w=%s and k between %s and %s', self.w, lo, lo + 300)
                for k in mine:
                    if lo <= k <= lo + 300: del new[t, k]
            elif x < .84 and t != 'col':
                k = r.randrange(4000); ex(f'insert into {t}(w,k,v,t) values(%s,%s,%s,%s) on conflict(w,k) do update set v=excluded.v,t=excluded.t', self.w, k, v, text(sd)); new[t, k] = (v, sd)
            elif x < .88:
                for k in r.sample(mine, min(3, len(mine))): ex(f'select v from {t} where w=%s and k=%s for update', self.w, k)
            else:
                ks = [k for k in r.sample(range(4000), r.choice((5, 50, 200))) if (t, k) not in new]
                with c.cursor().copy(f'copy {t}(w,k,v,t) from stdin') as cp:
                    for k in ks: q = r.getrandbits(40) & ~7 | r.randrange(5); cp.write_row((self.w, k, v, text(q))); new[t, k] = (v, q)
                log.append(f'copy {t} {len(ks)}')
        try:
            single = r.random() < .25
            if single:
                c.autocommit = True; stage = 'commit'; self.pend = None
                # the new state is known only after op(); a broken connection leaves the one or the other
                try: op()
                except psycopg.OperationalError: self.pend = new; raise
                # an INSERT's or COPY's own commit
            else:
                c.autocommit = False
                for _ in range(r.choice((1, 2, 4, 8))): op()
                if r.random() < .3:
                    keep = dict(new); ex('savepoint a')
                    for _ in range(2): op()
                    if r.random() < .6: ex('rollback to a'); new.clear(); new.update(keep)
                x = r.random()
                if x < .12: stage = 'rollback'; c.rollback(); stats['rollback'] += 1; return
                if x < .27:
                    gid = f'g{self.w}_{self.n}'; self.gid = (gid, 'preparing', new); ex(f"prepare transaction '{gid}'"); c.rollback(); self.gid = (gid, 'prepared', new); c.autocommit = True; stats['prepared'] += 1
                    if r.random() < .5: time.sleep(r.random())
                    if r.random() < .7: self.gid = (gid, 'committing', new); ex(f"commit prepared '{gid}'"); self.gid = None; self.cur = new; self.seq = max(self.seq, seqs)
                    else: self.gid = (gid, 'rolling', new); ex(f"rollback prepared '{gid}'"); self.gid = None
                    return
                stage = 'commit'; self.pend = new; c.commit()
            self.pend = None; self.cur = new; self.seq = max(self.seq, seqs); stats['commits'] += 1
        finally: self.hist.append((stage, log))

    def run(self, stop):
        c = None
        while not stop.is_set():
            try:
                if c is None or c.closed: c = connect(DSN, autocommit=True)
                self.one(c)
            except (psycopg.OperationalError, psycopg.InterfaceError, E.AdminShutdown, E.CrashShutdown, E.CannotConnectNow) as e:
                if c is None or c.closed or c.broken or isinstance(e, (E.AdminShutdown, E.CrashShutdown)): return
                self.failed(e, c)
            except psycopg.Error as e: self.failed(e, c)
            except Exception: bad('harness', traceback.format_exc()[-600:]); return

    def failed(self, e, c):
        """an error the server told about: nothing of the transaction may stay"""
        errs[f'{e.sqlstate} {str(e).splitlines()[0][:110]}'] += 1; self.pend = None
        try: c.rollback()
        except psycopg.Error: return
        if self.gid and self.gid[1] in ('preparing',): self.gid = None
        elif self.gid:
            c.autocommit = True
            try: c.execute(f"rollback prepared '{self.gid[0]}'"); self.gid = None
            except psycopg.Error as x: errs[f'again {x.sqlstate} {str(x)[:90]}'] += 1


class Ddl:
    """tables, databases made and dropped; each statement its own transaction or several in one"""

    def __init__(self): self.cur = {}; self.pend = None; self.dbs = set(); self.dbpend = None; self.n = 0; self.r = random.Random(a.seed * 77)

    def one(self, c):
        r = self.r; new = dict(self.cur); self.n += 1
        if r.random() < .06:
            c.autocommit = True
            if self.dbs: d = r.choice(sorted(self.dbs)); self.dbpend = self.dbs - {d}; c.execute(f'drop database {d} with (force)')
            else: d = f'd{self.n}'; self.dbpend = self.dbs | {d}; c.execute(f"create database {d} strategy {r.choice(('wal_log', 'file_copy'))}")
            self.dbs = self.dbpend; self.dbpend = None; return
        c.autocommit = False
        for _ in range(r.choice((1, 1, 3))):
            x = r.random(); t = r.choice(sorted(new)) if new else None
            if t is None or x < .35:
                t = f'x{self.n}_{r.randrange(99)}'; n = r.choice((0, 10, 2000)); am = ' using pgrcolumnar' if a.columnar and r.random() < .4 else ''
                if t in new: continue
                c.execute(f"create table {t}{am} as select g a, repeat(md5(g::text),{r.choice((1, 30))}) b from generate_series(1,{n}) g"); new[t] = n
            elif x < .5: c.execute(f'drop table {t}'); del new[t]
            elif x < .58: c.execute(f'truncate {t}'); new[t] = 0
            elif x < .68: c.execute(f"create index on {t}(a)")
            elif x < .74: u = f'y{self.n}'; c.execute(f'alter table {t} rename to {u}'); new[u] = new.pop(t)
            elif x < .8: c.execute(f'alter table {t} alter a type bigint')
            elif x < .86: c.execute(f'alter table {t} add c{self.n} int default 7')
            elif x < .9 and a.columnar: c.execute(f"alter table {t} set access method {r.choice(('heap', 'pgrcolumnar'))}")
            else: c.execute(f"insert into {t}(a,b) select g,'z' from generate_series(1,500) g"); new[t] += 500
        while len(new) > 12: t = r.choice(sorted(new)); c.execute(f'drop table {t}'); del new[t]
        if r.random() < .15: c.rollback(); return
        self.pend = new; c.commit(); self.cur = new; self.pend = None; stats['ddl'] += 1

    def run(self, stop):
        c = None
        while not stop.is_set():
            try:
                if c is None or c.closed: c = connect(DSN, autocommit=True)
                self.one(c)
            except psycopg.Error as e:
                if c is None or c.closed or c.broken: return
                errs[f'ddl {e.sqlstate} {str(e).splitlines()[0][:110]}'] += 1; self.pend = self.dbpend = None; c.rollback()
            except Exception: bad('harness', traceback.format_exc()[-600:]); return


def maintenance(stop):
    r = random.Random(R.random()); c = None
    while not stop.is_set():
        t = r.choice(TABS + ['kv', 'kv'])
        q = r.choice([f'vacuum {t}', f'vacuum (freeze, analyze) {t}', f'vacuum full {t}', f'analyze {t}', 'checkpoint', 'checkpoint', 'reindex table concurrently kv', 'reindex index concurrently kv_v', 'reindex table kv', 'cluster kv using kv_v',
                      'create index concurrently tmp_i on kv(v,k)', 'drop index concurrently if exists tmp_i', 'drop index if exists tmp_i', 'create index tmp_i on kv(k,v)', 'refresh materialized view mv', 'vacuum', 'select pg_switch_wal()',
                      'alter table ext set (fillfactor=70)', "insert into ul select g,md5(g::text) from generate_series(1,3000) g on conflict do nothing", 'delete from ul where a%3=0', "select nextval('s2')", 'select brin_summarize_new_values(\'kv_b\')', 'select gin_clean_pending_list(\'kv_gin\')'])
        try:
            if c is None or c.closed: c = connect(DSN, autocommit=True)
            c.execute(q); stats['maint'] += 1
            if r.random() < .3: time.sleep(.2)
        except psycopg.Error as e:
            if c is None or c.closed or c.broken: return
            errs[f'maint {e.sqlstate} {str(e).splitlines()[0][:110]}'] += 1


def rows(c, t, w, idx):
    c.execute(f"set enable_seqscan={'off' if idx else 'on'}"); c.execute(f"set enable_indexscan={'on' if idx else 'off'}"); c.execute(f"set enable_bitmapscan={'on' if idx else 'off'}"); c.execute("set enable_indexonlyscan=" + ('on' if idx else 'off'))
    q = f'select k,v,md5(t),length(t) from {t} where w=%s' + (' order by k' if idx else '')
    return {(t, k): (v, m) for k, v, m, n in c.execute(q, (w,))}


def diff(a_, b_):
    d = [(k, a_.get(k), b_.get(k)) for k in sorted(set(a_) | set(b_)) if a_.get(k) != b_.get(k)]; return f'{len(d)} differ, (key, server, model): {d[:4]}'


def verify(workers, ddl, seqmax):
    with connect(DSN, autocommit=True) as c:
        prep = {g for g, in c.execute('select gid from pg_prepared_xacts')}
        for w in workers:
            if w.gid:
                g, st, new = w.gid; there = g in prep
                if st == 'prepared' and not there: bad(f'PREPARE TRANSACTION {g} was acknowledged and is gone')
                if st in ('prepared', 'preparing') and there:
                    k = w.r.random() < .5; c.execute(f"{'commit' if k else 'rollback'} prepared '{g}'"); prep.discard(g)
                    if k: w.cur = new
                elif st == 'committing':
                    if there: c.execute(f"commit prepared '{g}'"); prep.discard(g)
                    w.cur = new
                elif st == 'rolling' and there: c.execute(f"rollback prepared '{g}'"); prep.discard(g)
                w.gid = None
        if prep: bad('prepared transactions nobody left open:', prep)
        for w in workers:
            got = {t: rows(c, t, w.w, False) for t in TABS}; seq = {k: v for t in TABS for k, v in got[t].items()}
            as_rows = lambda m: {k: (v, md5(sd)) for k, (v, sd) in m.items()}
            if seq == as_rows(w.cur): pass
            elif w.pend is not None and seq == as_rows(w.pend): w.cur = w.pend; stats['unknown commit was done'] += 1
            else: bad(f'rows of worker {w.w}:', diff(seq, as_rows(w.cur)), '; against the unacknowledged state:', diff(seq, as_rows(w.pend)) if w.pend is not None else None, '; last:', list(w.hist)[-1:])
            w.pend = None
            for t in TABS:
                i = rows(c, t, w.w, True)
                if i != got[t]: bad(f'index and heap disagree in {t} worker {w.w}:', diff(i, got[t]))
        # every other index against the heap
        probe = {'kv_v': 'select count(*),sum(k::bigint) from kv where v between {} and {}', 'kv_h': 'select count(*),sum(k::bigint) from kv where v={}', 'gin': "select count(*),sum(k::bigint) from kv where left(t,24) like '%{:x}%'", 'sp': "select count(*),sum(k::bigint) from kv where left(t,40) >= '{:x}' and left(t,40) < 'f'", 'pt': 'select count(*),sum(k::bigint) from pt where v between {} and {}', 'part': 'select count(*), sum(v) from kv where v%2=0 and k between {} and {}'}
        for n, q in probe.items():
            lo = R.randrange(300, 900); q = q.format(lo, lo + 60); got = []
            for on in ('on', 'off'):
                for g in ('indexscan', 'bitmapscan', 'indexonlyscan'): c.execute(f'set enable_{g}={on}')
                c.execute(f"set enable_seqscan={'off' if on == 'on' else 'on'}"); got.append(c.execute(q).fetchone())
            if got[0] != got[1]: bad(f'probe {n}: index {got[0]} heap {got[1]}: {q}')
        for i in ('kv_g', 'kv_h', 'kv_b', 'kv_v'):   # one index at a time
            c.execute('begin'); others = [x for x, in c.execute("select indexrelid::regclass::text from pg_index where indrelid='kv'::regclass and indexrelid<>%s::regclass and not indisprimary", (i,))]
            for o in others: c.execute(f'drop index {o}')
            lo = R.randrange(900); q = f'select count(*),sum(k::bigint) from kv where v={lo}'; c.execute('set local enable_indexscan=on'); c.execute('set local enable_bitmapscan=on'); c.execute('set local enable_seqscan=off'); x = c.execute(q).fetchone()
            c.execute(f'drop index {i}'); c.execute('set local enable_seqscan=on'); y = c.execute(q).fetchone(); c.execute('rollback')
            if x != y: bad(f'index {i}: {x} heap {y}: v={lo}')
        for o, in c.execute("select indexrelid::regclass::text from pg_index where not indisvalid").fetchall(): c.execute(f'drop index if exists {o}'); stats['invalid index left'] += 1
        for q in ("select c.oid::regclass::text, (bt_index_parent_check(c.oid,true,true)) from pg_class c join pg_am a on a.oid=c.relam join pg_index i on i.indexrelid=c.oid where a.amname='btree' and c.relkind='i' and c.relpersistence<>'t' and i.indisvalid",
                  "select gin_index_check('kv_gin')"):
            try: c.execute(q).fetchall()
            except psycopg.Error as e: bad('amcheck:', e.sqlstate, str(e)[:500])
        for t, am, in c.execute("select c.oid::regclass::text, a.amname from pg_class c join pg_am a on a.oid=c.relam where c.relkind in ('r','t','m') and c.relpersistence<>'t'").fetchall():
            if am != 'heap': continue
            x = c.execute('select * from verify_heapam(%s::regclass, check_toast=>true)', (t,)).fetchmany(3)
            if x: bad(f'verify_heapam {t}:', x)
        s1 = c.execute("select nextval('s1')").fetchone()[0]; c.execute("select nextval('s2')"); m = max([w.seq for w in workers] + [seqmax[0]])
        if s1 <= m: bad(f'sequence s1 went back: nextval {s1}, a committed row has {m}')
        seqmax[0] = s1; mx = c.execute('select max(sq) from kv').fetchone()[0]
        if mx and mx >= s1: bad(f'sequence s1 {s1} behind a row {mx}')
        try: c.execute('select count(*) from ul'); c.execute("insert into ul values(-1,'x') on conflict do nothing")
        except psycopg.Error as e: bad('unlogged table:', str(e)[:200])
        have = {t for t, in c.execute("select relname from pg_class where relkind='r' and relname ~ '^[xy][0-9]'")}; ok = None
        for st in (ddl.cur, ddl.pend):
            if st is not None and have == set(st):
                cnt = {t: c.execute(f'select count(*) from {t}').fetchone()[0] for t in st}
                if cnt == st: ok = st; break
        if ok is None: bad('tables:', sorted(have), {t: c.execute(f'select count(*) from {t}').fetchone()[0] for t in have}, 'model', ddl.cur, 'or', ddl.pend); ok = {t: c.execute(f'select count(*) from {t}').fetchone()[0] for t in have}
        ddl.cur = ok; ddl.pend = None
        dbs = {d for d, in c.execute("select datname from pg_database where datname ~ '^d[0-9]'")}
        if dbs not in (ddl.dbs, ddl.dbpend): bad('databases', dbs, 'model', ddl.dbs, ddl.dbpend)
        ddl.dbs = dbs; ddl.dbpend = None
        for d in dbs:
            try:
                with connect(DSN.replace('dbname=postgres', f'dbname={d}')) as x: x.execute('select count(*) from pg_class')
            except psycopg.Error as e:
                v = c.execute('select datconnlimit from pg_database where datname=%s', (d,)).fetchone()
                if v != (-2,): bad(f'database {d} cannot be opened:', str(e)[:200])
                c.execute(f'drop database {d}'); ddl.dbs = ddl.dbs - {d}


def main():
    os.makedirs(a.dir, exist_ok=True); up(True)
    end = time.time() + 120
    while 'ready for start up' not in sh('docker', 'logs', a.name) and time.time() < end: time.sleep(.5)
    wait(); sh('sync', '-f', DATA)   # the entrypoint appends to pg_hba.conf without a sync, in the official image too
    with connect(DSN, autocommit=True) as c:
        for q in SCHEMA.split(';'):
            if q.strip(): c.execute(q)
        if a.columnar:
            c.execute('create access method pgrcolumnar type table handler heap_tableam_handler'); c.execute('create table col(w int, k int, v int, t text) using pgrcolumnar'); TABS.append('col')
    workers = [Worker(i) for i in range(a.workers)]; ddl = Ddl(); seqmax = [0]; lo, hi = map(float, a.settle.split(',')); modes = a.modes.split(','); per = collections.Counter()
    for n in range(a.rounds):
        mode = R.choice(modes) if n >= len(modes) else modes[n]; stop = threading.Event(); since = str(int(time.time()))
        ts = [threading.Thread(target=w.run, args=(stop,), daemon=True) for w in workers] + [threading.Thread(target=ddl.run, args=(stop,), daemon=True)] + ([] if a.no_maint else [threading.Thread(target=maintenance, args=(stop,), daemon=True) for _ in range(2)])
        for t in ts: t.start()
        if mode.startswith('full'): time.sleep(1); fill(R.choice((0, 3 << 20, 20 << 20)))
        time.sleep(R.uniform(lo, hi)); dead = [t for t in ts if not t.is_alive()]
        if dead and mode.startswith('full'): stats['sessions lost at a full disk'] += len(dead)
        elif dead: bad(f'{len(dead)} sessions lost their connection before the kill; log:', sh('docker', 'logs', '--since', since, a.name)[-1500:])
        again = crash('kill' if mode == 'twice' else mode); stop.set()
        for t in ts: t.join(60)
        if any(t.is_alive() for t in ts): bad('a session hangs after the crash')
        if again and a.keep_before: sh('rm', '-rf', f'{a.dir}/before-{n-2}'); sh('cp', '-a', DATA + '/pg', f'{a.dir}/before-{n}')
        if again: up()
        if mode == 'twice':
            for _ in range(R.choice((1, 2))): time.sleep(R.uniform(.05, 1.5)); crash('power' if a.power and R.random() < .5 else 'kill'); up()
        took = wait(); per[mode] += 1
        if took is None: break
        w0 = len(wrong)
        try: verify(workers, ddl, seqmax)
        except psycopg.Error as e: bad('verify failed:', e.sqlstate, str(e)[:400], traceback.format_exc()[-500:])
        for l in sh('docker', 'logs', '--since', since, a.name).splitlines():
            if re.search(r'PANIC|panicked|WARNING|FATAL|crash handler|signal|invalid page|corrupt|could not', l): loglines[re.sub(r'\d+', 'N', re.sub(r'^.*?\] ', '', l))[:170]] += 1
        say(f'round {n} {mode}: up after {took:.1f} s, {sum(len(w.cur) for w in workers)} rows, {len(ddl.cur)} tables, {dict(stats)}', '' if len(wrong) == w0 else '<<<<')
        if len(wrong) > w0 and not a.keep_going: break
    print('rounds', dict(per), 'wrong', len(wrong)); print('ERRORS', *[f'{v:6} {k}' for k, v in errs.most_common(60)], sep='\n'); print('LOG', *[f'{v:6} {k}' for k, v in loglines.most_common(40)], sep='\n')
    if not wrong:
        sh('docker', 'rm', '-fv', a.name, check=False)
        if a.power: sh('umount', DATA, check=False)
    return bool(wrong)


if __name__ == '__main__': sys.exit(main())
