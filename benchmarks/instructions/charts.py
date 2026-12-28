#!/usr/bin/env python3
"""charts.py RESULT.json: the README's charts, each light and dark (summary-*.svg, instructions-*.svg, memory-*.svg
beside the result), and the table of every figure on stdout. The servers in the result: PostgreSQL first, this repository last.
A family of queries is one row, by the geometric mean of its ratios and by its highest memory; a query in which this
repository takes more instructions than PostgreSQL has a row of its own too."""
import json
import math
import sys
from html import escape
from pathlib import Path

RESULT = Path(sys.argv[1])
SERVERS = json.loads(RESULT.read_text())["servers"]
NAMES = list(SERVERS)
ITEMS = {n: s["items"] for n, s in SERVERS.items()}
THEMES = {
    "light": {"surface": "#ffffff", "ink": "#191919", "soft": "#666666", "grid": "#e3e3e3", "series": ["#00b894", "#f47230", "#257de0"]},
    "dark": {"surface": "#0d1117", "ink": "#efefef", "soft": "#9c9c9c", "grid": "#30363d", "series": ["#00a888", "#e76624", "#338ced"]},
}
W, LEFT, RIGHT, ROW = 900, 390, 70, 22


def label(key):
    return key.split(": ", 1)[-1]


def groups(keys):
    named = (("Kinds of SQL", "family"), ("Single queries that take more here", "loss"), ("All queries, first run", "first"), ("Bulk work", "bulk"), ("Transactions", "oltp"), ("Idle, freshly started", "idle"))
    return [(title, [k for k in keys if k.split(": ")[0] == start]) for title, start in named if any(k.split(": ")[0] == start for k in keys)]


def chart(theme, title, subtitle, keys, dots, scale, ticks, reference, value):
    """Rows of dots. dots(key): [(series, x value)], scale(v): 0..1, value(key): the text at the row's end."""
    c = THEMES[theme]
    x = lambda v: LEFT + scale(v) * (W - LEFT - RIGHT)
    shown = sorted({i for k in keys for i, _ in dots(k)})
    top = 104
    body, y = [], top
    for name, rows in groups(keys):
        y += 26
        body.append(f'<text x="16" y="{y - 6}" class="h">{escape(name)}</text>')
        for k in rows:
            mid = y + ROW / 2
            ds = dots(k)
            xs = [x(v) for _, v in ds]
            body.append(f'<text x="{LEFT - 14}" y="{mid + 4}" class="r">{escape(label(k))}</text>')
            body.append(f'<line x1="{min(xs):.1f}" x2="{max(xs):.1f}" y1="{mid}" y2="{mid}" stroke="{c["grid"]}" stroke-width="2"/>')
            for i, v in ds:
                body.append(f'<circle cx="{x(v):.1f}" cy="{mid}" r="5" fill="{c["series"][i]}" stroke="{c["surface"]}" stroke-width="2"/>')
            body.append(f'<text x="{W - 12}" y="{mid + 4}" class="v">{value(k)}</text>')
            y += ROW
    bottom = y + 6
    grid = "".join(f'<line x1="{x(v):.1f}" x2="{x(v):.1f}" y1="{top}" y2="{bottom}" stroke="{c["grid"]}"/>'
                   f'<text x="{x(v):.1f}" y="{top - 6}" class="t">{t}</text>' for v, t in ticks)
    grid += f'<text x="{W - 12}" y="{top - 24}" class="v s">this repository</text>'
    if reference:
        grid += f'<line x1="{x(1):.1f}" x2="{x(1):.1f}" y1="{top}" y2="{bottom}" stroke="{c["soft"]}" stroke-width="1.5" stroke-dasharray="6 4"/>'
    legend, at = "", 16
    for i in shown:
        legend += f'<circle cx="{at + 5}" cy="67" r="5" fill="{c["series"][i]}"/><text x="{at + 16}" y="71" class="l">{escape(NAMES[i])}</text>'
        at += 34 + 7.2 * len(NAMES[i])
    return f'''<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {W} {bottom + 14}" width="100%" role="img" aria-label="{escape(title)}">
<style>text{{font:13px system-ui,-apple-system,"Segoe UI",Helvetica,Arial,sans-serif;fill:{c["ink"]}}}.r,.v{{text-anchor:end}}.v,.t{{font-variant-numeric:tabular-nums}}.h{{font-weight:600}}.t{{text-anchor:middle;fill:{c["soft"]};font-size:12px}}.s{{fill:{c["soft"]}}}.b{{font-size:17px;font-weight:600}}</style>
<rect width="{W}" height="{bottom + 14}" fill="{c["surface"]}"/>
<text x="16" y="26" class="b">{escape(title)}</text><text x="16" y="47" class="s">{escape(subtitle)}</text>
{legend}{grid}
{chr(10).join(body)}
</svg>
'''


def summary(theme):
    """One bar a server: its instructions for a query in percent of PostgreSQL's, the geometric mean of all queries."""
    c, total = THEMES[theme], [100 / mean(i, queries) for i in range(len(NAMES))]
    wide, bars = W - 32 - 190, ""
    for i, (n, t) in enumerate(zip(NAMES, total)):
        y, w = 88 + i * 62, max(6, t / max(total) * wide)
        note = "" if i == 0 else f", {times(total[0], t)}\u00d7 fewer"
        bars += (f'<text x="16" y="{y}">{escape(n)}</text><path d="M16 {y + 9}h{w - 4:.1f}a4 4 0 0 1 4 4v14a4 4 0 0 1 -4 4h-{w - 4:.1f}z" fill="{c["series"][i]}"/>'
                 f'<text x="{16 + w + 10:.1f}" y="{y + 25}" class="n">{t:.0f}%{note}</text>')
    return f'''<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {W} {88 + len(NAMES) * 62}" width="100%" role="img" aria-label="Instructions for a query">
<style>text{{font:14px system-ui,-apple-system,"Segoe UI",Helvetica,Arial,sans-serif;fill:{c["ink"]}}}.s{{fill:{c["soft"]}}}.n{{font-weight:600}}.b{{font-size:20px;font-weight:600}}</style>
<rect width="{W}" height="{88 + len(NAMES) * 62}" fill="{c["surface"]}"/>
<text x="16" y="28" class="b">{len(queries)} queries of every kind, the same answers</text><text x="16" y="52" class="s">Instructions the server retires for a query, user and kernel, geometric mean. Less is better.</text>
{bars}
</svg>
'''


def times(a, b):
    r = a / b
    return f"{r:.2f}" if r < 2 else f"{r:.1f}" if r < 10 else f"{r:.0f}"


def less(i, k):
    """How many times fewer instructions than PostgreSQL server `i` takes for item `k`; None where it refuses it."""
    mine = ITEMS[NAMES[i]][k].get("instructions")
    return mine and pg[k]["instructions"] / mine


def mean(i, keys):
    known = [math.log(r) for r in (less(i, k) for k in keys) if r]
    return math.exp(sum(known) / len(known)) if known else None


pg, last = ITEMS[NAMES[0]], ITEMS[NAMES[-1]]
SINGLE = ("idle", "first", "bulk", "oltp")
queries = [k for k in pg if k.split(": ")[0] not in SINGLE]
families = {}
for k in queries:
    families.setdefault(k.split(": ")[0], []).append(k)
lost = sorted((k for k in queries if less(len(NAMES) - 1, k) < 1), key=lambda k: less(len(NAMES) - 1, k))
# a row of the charts: the items it stands for
ROWS = {**{f"family: {f}": ks for f, ks in families.items()}, **{f"loss: {k}": [k] for k in lost}, **{k: [k] for k in pg if k not in queries}}
fewer = {r: [(i, m) for i in range(len(NAMES)) if (m := mean(i, ks))] for r, ks in ROWS.items() if r != "idle"}
peak = {r: [(i, max(ITEMS[n][k].get("peak_mib", 0) for k in ks)) for i, n in enumerate(NAMES)] for r, ks in ROWS.items() if not r.startswith("loss")}
ratios = [v for r in fewer.values() for _, v in r]
lo, hi = min(0.5, min(ratios) / 1.15), max(ratios) * 1.15
span = lambda v: (math.log(v) - math.log(lo)) / (math.log(hi) - math.log(lo))
steps = [(v, f"{v:g}\u00d7") for v in (0.1, 0.2, 0.5, 1, 2, 5, 10, 20, 50, 100, 200) if lo <= v <= hi]
most = max(v for r in peak.values() for _, v in r) * 1.04
unit = next(u for u in (50, 100, 200, 250, 500, 1000) if most / u <= 8)
mem = [(v, f"{v:,}") for v in range(0, int(most) + 1, unit)]
for theme in THEMES:
    (RESULT.parent / f"summary-{theme}.svg").write_text(summary(theme))
    (RESULT.parent / f"instructions-{theme}.svg").write_text(chart(
        theme, "How many times fewer instructions than PostgreSQL 18.7", "Right of the dashed line the server does the work in fewer instructions than PostgreSQL, left of it in more. Logarithmic scale.",
        list(fewer), fewer.get, span, steps, True, lambda r: times(fewer[r][-1][1], 1) + "\u00d7"))
    (RESULT.parent / f"memory-{theme}.svg").write_text(chart(
        theme, "Peak memory of the server, MiB", "Anonymous and shared memory of all its processes, without the page cache; of a kind of SQL, its highest query. Further left is less.",
        list(peak), peak.get, lambda v: v / most, mem, False, lambda r: f"{peak[r][-1][1]:,}"))

print("| | " + " | ".join(f"{n}, 10⁹ instructions" for n in NAMES) + " | " + " | ".join(f"{n}, peak MiB" for n in NAMES) + " |")
print("|---|" + "---:|" * (2 * len(NAMES)))
for k in pg:
    def count(item):
        return "refused" if "error" in item else f'{item["instructions"]:,.2f}' if "instructions" in item else ""
    name = "Idle, freshly started" if k == "idle" else k if k in queries else label(k)
    print(f"| {name} | " + " | ".join(count(ITEMS[s][k]) for s in NAMES) + " | " + " | ".join(f'{ITEMS[s][k]["peak_mib"]:,}' if "peak_mib" in ITEMS[s][k] else "" for s in NAMES) + " |")
