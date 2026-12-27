#!/usr/bin/env python3
"""run.py DATA_DIR OUT.json NAME=IMAGE..: what each server image retires in instructions and holds in memory for the same work.

One container an image, one after the other, all with the same settings. For every item:
- instructions: `perf stat` on the container's cgroup, so every process and thread of the server, user and kernel, and
  nothing of the client;
- peak memory: the largest sum of anonymous and shared memory of that cgroup, read every 5 ms. The page cache is left out;
- answer: a digest of the rows, sorted, so that a query that answers differently shows.
The queries come in families of five, each an equal part of the whole: 15 of TPC-H (REPORTS; the other seven repeat a
shape) and those of shapes.sql. A query runs three times: the first runs, where a server compiles what it keeps, are
summed as an item of their own, and the lower count of the other two stands for the query. One that a server other than
the first refuses is kept as its error. Needs Linux with cgroup v2 and systemd's docker driver, root, perf,
psql and pgbench. DATA_DIR is what data.py wrote.
"""
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

DATA, PORT, NAME = Path(sys.argv[1]).resolve(), "55490", "pgrust-bench"
SCRATCH = tempfile.TemporaryDirectory(prefix="pgrust-bench-")
SETTINGS = ["work_mem=64MB", "max_wal_size=8GB", "checkpoint_timeout=1h", "autovacuum=off"]
ENV = {**os.environ, "PGPASSWORD": "bench", "PGHOST": "127.0.0.1", "PGPORT": PORT, "PGUSER": "postgres", "PGDATABASE": "postgres"}
PSQL = ["psql", "-XAtq", "-v", "ON_ERROR_STOP=1"]
REPORTS = {"Reports over joins": (1, 9, 10, 12, 13), "Reports against a total": (2, 11, 15, 17, 18), "Reports with conditions": (16, 19, 20, 21, 22)}
TABLES = {
    "region": "r_regionkey int primary key, r_name char(25) not null, r_comment varchar(152)",
    "nation": "n_nationkey int primary key, n_name char(25) not null, n_regionkey int not null, n_comment varchar(152)",
    "supplier": "s_suppkey int primary key, s_name char(25) not null, s_address varchar(40) not null, s_nationkey int not null, s_phone char(15) not null, s_acctbal numeric(15,2) not null, s_comment varchar(101) not null",
    "customer": "c_custkey int primary key, c_name varchar(25) not null, c_address varchar(40) not null, c_nationkey int not null, c_phone char(15) not null, c_acctbal numeric(15,2) not null, c_mktsegment char(10) not null, c_comment varchar(117) not null",
    "part": "p_partkey int primary key, p_name varchar(55) not null, p_mfgr char(25) not null, p_brand char(10) not null, p_type varchar(25) not null, p_size int not null, p_container char(10) not null, p_retailprice numeric(15,2) not null, p_comment varchar(23) not null",
    "partsupp": "ps_partkey int not null, ps_suppkey int not null, ps_availqty int not null, ps_supplycost numeric(15,2) not null, ps_comment varchar(199) not null",
    "orders": "o_orderkey bigint not null, o_custkey int not null, o_orderstatus char(1) not null, o_totalprice numeric(15,2) not null, o_orderdate date not null, o_orderpriority char(15) not null, o_clerk char(15) not null, o_shippriority int not null, o_comment varchar(79) not null",
    "lineitem": "l_orderkey bigint not null, l_partkey int not null, l_suppkey int not null, l_linenumber int not null, l_quantity numeric(15,2) not null, l_extendedprice numeric(15,2) not null, l_discount numeric(15,2) not null, l_tax numeric(15,2) not null, l_returnflag char(1) not null, l_linestatus char(1) not null, l_shipdate date not null, l_commitdate date not null, l_receiptdate date not null, l_shipinstruct char(25) not null, l_shipmode char(10) not null, l_comment varchar(44) not null",
}
INDEXES = """alter table partsupp add primary key (ps_partkey, ps_suppkey); alter table orders add primary key (o_orderkey);
alter table lineitem add primary key (l_orderkey, l_linenumber); create index on lineitem (l_partkey, l_suppkey);
create index on orders (o_custkey); create index on partsupp (ps_suppkey)"""


class Refused(Exception):
    pass


def run(args, **kw):
    r = subprocess.run(args, env=ENV, capture_output=True, text=True, **kw)
    if r.returncode:
        raise Refused(f"{args}: {r.stderr[-2000:]}")
    return r.stdout


def sql(text):
    return run(PSQL + ["-c", text])


def script(text):
    """The arguments that run `text` as a script, statement by statement, each answering its rows or its tag."""
    with tempfile.NamedTemporaryFile("w", suffix=".sql", delete=False, dir=SCRATCH.name) as f:
        f.write(text)
    return ["psql", "-XAt", "-v", "ON_ERROR_STOP=1", "-f", f.name]


def shapes():
    """The families: [(name, set-up, [(query's name, what runs before it, query)])]."""
    out = [(name, "", [(f"query {n}", "", (DATA / f"q{n:02}.sql").read_text()) for n in ns]) for name, ns in REPORTS.items()]
    for part in re.split(r"^--- ", Path(__file__).with_name("shapes.sql").read_text(), flags=re.M)[1:]:
        name, _, body = part.partition("\n")
        setup, *queries = re.split(r"^-- (?!before$|run$)", body, flags=re.M)
        split = lambda q: re.fullmatch(r"([^\n]*)\n(?:-- before\n(.*?)-- run\n)?(.*)", q, re.S).groups("")
        out.append((name, setup.strip(), [split(q) for q in queries]))
    return out


class Server:
    def __init__(self, image):
        subprocess.run(["docker", "rm", "-fv", NAME], capture_output=True)
        run(["docker", "run", "-d", "--name", NAME, "--cpus=4", "--memory=6g", "--memory-swap=6g", "--shm-size=1g",
             "--log-opt", "max-size=50m", "--log-opt", "max-file=2", "-e", "POSTGRES_PASSWORD=bench",
             "-p", f"127.0.0.1:{PORT}:5432", image, "postgres", *(x for s in SETTINGS for x in ("-c", s))])
        ident = run(["docker", "inspect", "-f", "{{.Id}}", NAME]).strip()
        self.cgroup = f"system.slice/docker-{ident}.scope"
        self.stat = Path("/sys/fs/cgroup") / self.cgroup / "memory.stat"
        # ready over TCP: the entrypoint's first server answers on the socket alone
        while subprocess.run(PSQL + ["-c", "select 1"], env=ENV, capture_output=True).returncode:
            time.sleep(0.5)
        time.sleep(3)

    def memory(self):
        fields = dict(line.split() for line in self.stat.read_text().splitlines())
        return (int(fields["anon"]) + int(fields["shmem"])) / 2**20

    def count(self, args, **kw):
        """The command's output, the server's instructions in 10^9 and its peak memory in MiB meanwhile."""
        time.sleep(0.3)
        peak, done = [self.memory()], threading.Event()

        def sample():
            while not done.wait(0.005):
                peak[0] = max(peak[0], self.memory())

        t = threading.Thread(target=sample)
        t.start()
        out = "/tmp/pgrust-bench.perf"
        try:
            text = run(["perf", "stat", "-a", "-x", ";", "-o", out, "-e", "instructions:u,instructions:k", "-G",
                        f"{self.cgroup},{self.cgroup}", "--", *args], **kw)
        finally:
            done.set()
            t.join()
        counts = [int(x.split(";")[0]) for x in Path(out).read_text().splitlines() if "instructions" in x]
        assert len(counts) == 2, Path(out).read_text()
        return text, {"instructions": round(sum(counts) / 1e9, 4), "peak_mib": round(peak[0])}


def query(s, before, text):
    """The first run of a query and the item its next two make."""
    args, runs = script(text), []
    for _ in range(3):
        if before:
            run(script(before + "\ncheckpoint;"))
        runs.append(s.count(args))
    (_, once), (rows, a), (_, b) = runs
    return once, {"instructions": min(a["instructions"], b["instructions"]), "peak_mib": max(a["peak_mib"], b["peak_mib"]),
                  "answer": hashlib.md5("\n".join(sorted(rows.splitlines())).encode()).hexdigest()}


def measure(image, must):
    s, items = Server(image), {}
    version = sql("select version()").strip()
    items["idle"] = {"peak_mib": round(s.memory())}
    sql("; ".join(f"create table {t} ({c})" for t, c in TABLES.items()))
    for t in TABLES:
        with open(DATA / f"{t}.csv") as f:
            _, r = s.count(PSQL + ["-c", f"copy {t} from stdin (format csv)"], stdin=f)
        if t == "lineitem":
            items["bulk: COPY lineitem"] = r
    _, items["bulk: build 6 indexes"] = s.count(PSQL + ["-c", INDEXES])
    _, items["bulk: VACUUM ANALYZE"] = s.count(PSQL + ["-c", "vacuum analyze"])
    first = items["first: every query"] = {"instructions": 0, "peak_mib": 0}
    for family, setup, queries in shapes():
        try:
            run(script(setup))
        except Refused as e:
            if must:
                raise
            print(family, e, flush=True)
        for name, before, text in queries:
            try:
                once, items[f"{family}: {name}"] = query(s, before, text)
            except Refused as e:
                if must:
                    raise
                items[f"{family}: {name}"] = {"error": str(e)[-300:]}
                continue
            first["instructions"] = round(first["instructions"] + once["instructions"], 4)
            first["peak_mib"] = max(first["peak_mib"], once["peak_mib"])
    for name, text in (("bulk: INSERT .. SELECT all orders", "create table o2 (like orders including all); insert into o2 select * from orders"),
                       ("bulk: UPDATE all orders", "update o2 set o_totalprice = o_totalprice * 1.1"),
                       ("bulk: DELETE half the orders", "delete from o2 where o_orderkey % 2 = 0")):
        _, items[name] = s.count(PSQL + ["-c", text])
    run(["pgbench", "-i", "-q", "-s", "10"])
    sql("vacuum analyze")
    for name, clients, each, kind in (("oltp: point reads", 1, 20000, ["-S"]), ("oltp: read-write", 1, 5000, []),
                                        ("oltp: point reads, 50 connections", 50, 1000, ["-S"])):
        args = ["pgbench", "-n", "-c", str(clients), "-j", "2", "-t", str(each), *kind]
        run(args)
        _, r = s.count(args)
        items[name] = {**r, "transactions": clients * each}
    run(["docker", "rm", "-fv", NAME])
    return {"image": image, "version": version, "items": items}


if __name__ == "__main__":
    result = {"settings": SETTINGS, "servers": {}}
    for arg in sys.argv[3:]:
        name, image = arg.split("=", 1)
        result["servers"][name] = measure(image, must=not result["servers"])
        Path(sys.argv[2]).write_text(json.dumps(result, indent=1) + "\n")
        print(name, "done", time.strftime("%H:%M:%S"), flush=True)
