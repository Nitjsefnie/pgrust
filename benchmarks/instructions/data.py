#!/usr/bin/env python3
"""data.py DIR [SCALE]: the data and the 22 queries of the benchmark, by DuckDB's TPC-H generator (pip install duckdb)."""
import os
import sys

import duckdb

out, scale = sys.argv[1], sys.argv[2] if len(sys.argv) > 2 else "1"
os.makedirs(out, exist_ok=True)
db = duckdb.connect()
db.execute(f"install tpch; load tpch; call dbgen(sf={scale})")
for (table,) in db.execute("show tables").fetchall():
    db.execute(f"copy {table} to '{out}/{table}.csv' (header false)")
for number, query in db.execute("select query_nr, query from tpch_queries()").fetchall():
    with open(f"{out}/q{number:02}.sql", "w") as f:
        f.write(query.strip() + "\n")
