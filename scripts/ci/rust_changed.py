#!/usr/bin/env python3
"""Holds what a change since the commit BASE adds to rustfmt and clippy: most of the tree was written without either.

    rust_changed.py fmt BASE                 a .rs file that is new, or was formatted at BASE, is formatted
    rust_changed.py clippy BASE MESSAGES     no finding of clippy or rustc lies on an added line, and there is no error;
                                             MESSAGES is what `cargo clippy --message-format=json` printed

Vendored sources are left out.
"""
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SOURCES = ("*.rs", ":!third_party", ":!crates/postgres-*-reference/*")


def git(*args):
    return subprocess.run(["git", "-C", str(ROOT), *args], check=True, capture_output=True, text=True).stdout


def added_lines(diff):
    """{file: the numbers of its added lines} of a `git diff -U0`.

    >>> added_lines("--- a/x.rs\\n+++ b/x.rs\\n@@ -3 +3,2 @@ fn f\\n-a\\n+b\\n+c\\n@@ -9,2 +11,0 @@\\n-d\\n-e\\n@@ -20,0 +20 @@\\n+f\\n")
    {'x.rs': {3, 4, 20}}
    """
    out, lines = {}, set()
    for line in diff.splitlines():
        if line.startswith("+++ b/"):
            lines = out.setdefault(line[6:], set())
        elif hunk := re.match(r"@@ -\S+ \+(\d+)(?:,(\d+))? @@", line):
            first = int(hunk[1])
            lines.update(range(first, first + int(hunk[2] or 1)))
    return out


def findings(messages, added):
    """What to report: each finding whose place is an added line, and each error, as the compiler prints it.

    >>> def message(level, line):
    ...     spans = [{"is_primary": True, "file_name": "x.rs", "line_start": line, "line_end": line + 1}]
    ...     found = {"level": level, "rendered": f"{level} at {line}", "spans": spans}
    ...     return json.dumps({"reason": "compiler-message", "message": found})
    >>> lines = [message("warning", 3), message("warning", 7), message("error", 7), message("warning", 3), "Checking x"]
    >>> findings(lines, {"x.rs": {4}})
    ['warning at 3', 'error at 7']
    """
    found = {}
    for line in messages:
        entry = json.loads(line) if line.startswith("{") else {}
        if entry.get("reason") != "compiler-message":
            continue
        message = entry["message"]
        touched = any(not added.get(span["file_name"], set()).isdisjoint(range(span["line_start"], span["line_end"] + 1))
                      for span in message["spans"] if span["is_primary"])
        if touched or message["level"].startswith("error"):
            found[message["rendered"]] = None
    return list(found)


def edition(path):
    """The edition of the crate that holds the file."""
    for folder in (ROOT / path).parents:
        manifest = folder / "Cargo.toml"
        if manifest.is_file() and (year := re.search(r'^edition\s*=\s*"(\d+)"', manifest.read_text(encoding="utf-8"), re.M)):
            return year[1]
    return "2021"


def formatted(text, year):
    done = subprocess.run(["rustfmt", "--edition", year], input=text, capture_output=True, text=True, check=False)
    return done.returncode == 0 and done.stdout == text


def fmt(base):
    bad = 0
    for line in git("diff", "-M", "--name-status", "--diff-filter=AMR", base, "HEAD", "--", *SOURCES).splitlines():
        status, *paths = line.split("\t")
        path, year = paths[-1], edition(paths[-1])
        if formatted(git("show", f"HEAD:{path}"), year):
            continue
        if status == "A" or formatted(git("show", f"{base}:{paths[0]}"), year):
            print(f"::error file={path}::{path} is not formatted: `rustfmt --edition {year} < {path}` prints it as it should be")
            bad = 1
        else:
            print(f"{path}: not formatted, as before this change")
    return bad


def clippy(base, report):
    added = added_lines(git("diff", "-U0", "-M", base, "HEAD", "--", *SOURCES))
    messages = Path(report).read_text(encoding="utf-8").splitlines()
    found = findings(messages, added)
    print("\n".join(found))
    print(f"{len(found)} findings on the lines this change adds, {sum('"compiler-message"' in line for line in messages)} messages in all")
    return int(bool(found))


if __name__ == "__main__":
    sys.exit({"fmt": fmt, "clippy": clippy}[sys.argv[1]](*sys.argv[2:]))
