#!/usr/bin/env python3
"""Holds what a change since the commit BASE adds to rustfmt and clippy: most of the tree was written without either.

    rust_changed.py fmt BASE                 a .rs file that is new, or was formatted at BASE, is formatted
    rust_changed.py clippy BASE [MESSAGES]   no finding of clippy or rustc lies on an added line, and there is no error;
                                             MESSAGES is what `cargo clippy --message-format=json` printed, and without it
                                             clippy runs here, over the crates with added lines
    rust_changed.py scans                    sites without row or tag
    rust_changed.py sizes BASE               no changed file has more lines than its record, or than 500
    rust_changed.py locks                    each Cargo.lock outside the workspace is in step with its manifests
    rust_changed.py pre-commit               mends them for a commit
    rust_changed.py pre-push                 all of them, for what a push adds to main: .githooks/pre-push hands over git's lines

Vendored sources are left out.
"""
import json
import re
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
LINTS = "crates/_support/seams_init/tests/"
# every test that reads other crates' sources: a change to those crates does not run it
# seams_init's and catalog_index's tests run the scripts, but build the workspace first
SCANS = (["bash", LINTS + "lint-determinism.sh"], ["bash", LINTS + "lint-alloc.sh"], ["bash", LINTS + "lint-seam-installs.sh"],
         ["bash", "crates/backend/catalog/catalog_index/tests/lint-inplace-locks.sh"],
         ["cargo", "test", "--locked", "-p=gravity_lint"],
         ["cargo", "test", "--locked", "-p=session", "-p=gravity_hosts", "-p=fd", "--lib", "--", "census", "zero_raw_fs_sites"],
         ["cargo", "test", "--locked", "-p=pagegive", "-p=gravity_dict", "-p=gravity_expr", "-p=pgrc_ingest_par",
          *(f"--test={t}" for t in ("no_raw_dontneed", "pinned_spawn_lint", "fp_strength", "emit", "runtime_binding")),
          "--", "no_raw_madv", "every_production_spawn", "every_fp128_producer", "nullable_byval", "rtpool_only"])
RECORDS = ".github/size-baseline.json"
MANIFESTS = ("*Cargo.toml", "*Cargo.lock")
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


def holders(files, crates):
    """The crates, {folder: name}, that hold the files: of nested ones the innermost.

    >>> holders(["a/src/x.rs", "a/b/src/y.rs", "c/z.rs"], {"a": "outer", "a/b": "inner"})
    ['inner', 'outer']
    """
    found = (next(([crates[str(p)]] for p in Path(f).parents if str(p) in crates), []) for f in files)
    return sorted({name for names in found for name in names})


def messages_of(files):
    """What clippy says of the workspace's crates that hold the files."""
    asked = subprocess.run(["cargo", "metadata", "--no-deps", "--locked", "--format-version", "1"],
                           cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True).stdout
    crates = {str(Path(p["manifest_path"]).parent.relative_to(ROOT)): p["name"] for p in json.loads(asked)["packages"]}
    names = holders(files, crates)
    if not names:
        return ""
    # as rust-checks.yml runs it
    done = subprocess.run(["cargo", "clippy", *(f"-p={n}" for n in names), "--all-targets", "--locked", "--message-format=json",
                           "--", "-W", "clippy::correctness"], cwd=ROOT, check=False, stdout=subprocess.PIPE, text=True)
    if done.returncode and '"level":"error"' not in done.stdout:
        sys.exit(f"cargo clippy could not run (exit {done.returncode})")
    return done.stdout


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


def clippy(base, report=None):
    added = added_lines(git("diff", "-U0", "-M", base, "HEAD", "--", *SOURCES))
    messages = (Path(report).read_text(encoding="utf-8") if report else messages_of(f for f in added if added[f])).splitlines()
    found = findings(messages, added)
    print("\n".join(found))
    print(f"{len(found)} findings on the lines this change adds, {sum('"compiler-message"' in line for line in messages)} messages in all")
    return int(bool(found))


def scans(commands=SCANS):
    """Side by side, with what a failed one said.

    >>> scans([["true"], ["sh", "-c", "echo a new site; exit 1"]])
    a new site
    failed: sh -c echo a new site; exit 1
    1

    One that waits for another's lock does not keep the other's output from being read:
    >>> import tempfile
    >>> with tempfile.TemporaryDirectory() as d:
    ...     scans([["timeout", "5", "sh", "-c", f"until [ -e {d}/x ]; do sleep .01; done"], ["sh", "-c", f"seq 99999; touch {d}/x"]])
    0
    """
    with ThreadPoolExecutor(len(commands)) as pool:
        done = list(pool.map(lambda c: subprocess.run(c, cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True), commands))
    bad = 0
    for command, process in zip(commands, done):
        if process.returncode:
            print(f"{process.stdout}failed: {' '.join(command)}")
            bad = 1
    return bad


def grown(lines, records):
    """The files over their record, or 500 lines, as in size-baseline.yml.

    >>> grown({"a.rs": 701, "b.rs": 700, "c.rs": 501, "d.rs": 500}, {"a.rs": 700, "b.rs": 700})
    [('a.rs', 701, 700), ('c.rs', 501, 500)]
    """
    return [(path, n, records.get(path, 500)) for path, n in lines.items() if n > records.get(path, 500)]


def sizes(base):
    changed = git("diff", "--name-only", "--no-renames", "--diff-filter=AM", base, "HEAD", "--", *SOURCES).splitlines()
    texts = ((path, (ROOT / path).read_bytes()) for path in changed)
    lines = {path: text.count(b"\n") for path, text in texts if b"\0" not in text}  # a binary has no record
    over = grown(lines, json.loads((ROOT / RECORDS).read_text(encoding="utf-8"))["baseline"])
    for path, n, record in over:
        print(f"{path} has {n} lines, {n - record} over the {record} it may have ({RECORDS}): move code to a file of its own")
    return int(bool(over))


def locks(files=None, cargo="cargo", how="--locked"):
    """What audit.yml asks of each lock file but the workspace's own: proofs/ depends on its crates.

    >>> locks(["a/Cargo.lock"], "false")
    a/Cargo.lock: `cargo update --workspace --manifest-path a/Cargo.toml` mends it
    1
    """
    files = files or git("ls-files", "*/Cargo.lock").splitlines()
    update = ["update", "--workspace", "--manifest-path"]
    manifests = [f.removesuffix("lock") + "toml" for f in files]
    with ThreadPoolExecutor(8) as pool:
        done = list(pool.map(lambda m: subprocess.run([cargo, *update, m, how], cwd=ROOT, stdout=subprocess.PIPE,
                                                      stderr=subprocess.STDOUT, text=True, check=False), manifests))
    bad = 0
    for file, manifest, process in zip(files, manifests, done):
        if process.returncode:
            print(f"{process.stdout}{file}: `cargo {' '.join(update)} {manifest}` mends it")
            bad = 1
    return bad


def pre_commit():
    """Puts the lock files in step with a manifest, for a push that skips its hook."""
    if not git("diff", "--cached", "--name-only", "--", *MANIFESTS):
        return 0
    bad = locks(how="--offline")
    left = git("diff", "--name-only", "--", "*/Cargo.lock").split()
    if left:
        print(f"the manifests put lock files out of step; mended in the work tree, for this commit: git add {' '.join(left)}")
    return int(bool(bad or left))


def pre_push():
    """Each of git's lines is `<local ref> <local commit> <remote ref> <remote commit>`."""
    bad = 0
    for _, commit, ref, base in map(str.split, sys.stdin):
        if ref != "refs/heads/main":
            continue
        sources, manifests = (git("diff", "--name-only", base, commit, "--", *paths) for paths in (SOURCES, MANIFESTS))
        if not sources and not manifests:
            continue
        if commit != git("rev-parse", "HEAD").strip() or git("status", "--porcelain", "--untracked-files=no"):
            print("these checks read the work tree: push to main from one that has the pushed commit checked out, unchanged")
            return 1
        if manifests:
            bad |= locks()
        if sources:
            bad |= fmt(base) | sizes(base) | clippy(base) | scans()
    return bad


if __name__ == "__main__":
    sys.exit({"fmt": fmt, "clippy": clippy, "scans": scans, "sizes": sizes, "locks": locks,
              "pre-commit": pre_commit, "pre-push": pre_push}[sys.argv[1]](*sys.argv[2:]))
