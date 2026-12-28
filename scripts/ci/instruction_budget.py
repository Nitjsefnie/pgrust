#!/usr/bin/env python3
"""instruction_budget.py COUNTS_DIR [BASE]: holds the counts of benchmarks/instructions/budget/measure.sh to budget.json.

A workload fails when it costs more than its budget and the tolerance, when it has no budget, and when a budget has no count.
With BASE, a commit, a budget above the one at BASE also fails unless a commit since names it on a line of its message:

    Budget-Raise: <workload> <from> -> <to>

>>> table, bad = judge({"join": 105, "load": 90, "new": 1}, {"join": 100, "load": 100, "gone": 5}, 0.02)
>>> [row[0] + ": " + row[3] for row in table]
['gone: not measured', 'join: over budget', 'load: ok, lower its budget', 'new: no budget']
>>> bad
True
>>> undeclared({"join": 120, "load": 90, "new": 7}, {"join": 100, "load": 100}, "x\\nBudget-Raise: join 100 -> 120\\n")
['new none -> 7']
"""
import json
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
FILE = "benchmarks/instructions/budget/budget.json"


def judge(counts, budgets, tolerance):
    """-> ([(workload, count, budget, verdict)], whether one fails)."""
    table, bad = [], False
    for name in sorted({*counts, *budgets}):
        count, budget = counts.get(name), budgets.get(name)
        if count is None or budget is None:
            verdict = "not measured" if count is None else "no budget"
        elif count > budget * (1 + tolerance):
            verdict = "over budget"
        else:
            verdict = "ok, lower its budget" if count < budget * (1 - tolerance) else "ok"
        bad |= not verdict.startswith("ok")
        table.append((name, count, budget, verdict))
    return table, bad


def undeclared(budgets, base, messages):
    """The budgets above those of `base` that no Budget-Raise line of `messages` names."""
    named = set(re.findall(r"^Budget-Raise: (\S+ \S+ -> \d+)\s*$", messages, re.M))
    raised = [f"{name} {base.get(name, 'none')} -> {budget}" for name, budget in sorted(budgets.items())
              if budget > base.get(name, 0)]
    return [entry for entry in raised if entry not in named]


def git(*args):
    return subprocess.run(["git", "-C", str(ROOT), *args], check=True, capture_output=True, text=True).stdout


def main(directory, base=None):
    document = json.loads((ROOT / FILE).read_text(encoding="utf-8"))
    counts = {path.stem: int(path.read_text(encoding="utf-8") or 0) for path in Path(directory).glob("*.count")}
    table, bad = judge({name: count for name, count in counts.items() if count}, document["workloads"], document["tolerance"])
    lines = ["| Workload | Instructions | Budget | |", "|---|---:|---:|---|"]
    lines += [f"| {name} | {count or '-'} | {budget or '-'} | {verdict} |" for name, count, budget, verdict in table]
    if base and git("ls-tree", base, "--", FILE):
        before = json.loads(git("show", f"{base}:{FILE}"))
        messages = git("log", "--format=%B", f"{base}..HEAD")
        raised = undeclared(document["workloads"], before["workloads"], messages)
        if document["tolerance"] > before["tolerance"]:
            raised.append(f"tolerance {before['tolerance']} -> {document['tolerance']}")
        lines += ["", *(f"Raised without a `Budget-Raise:` line: {entry}" for entry in raised)]
        bad |= bool(raised)
    text = "\n".join(lines)
    print(text)
    if "GITHUB_STEP_SUMMARY" in os.environ:
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as summary:
            summary.write(f"### Instruction budget\n\n{text}\n")
    return int(bad)


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:]))
