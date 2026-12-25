#!/usr/bin/env python3
"""Summarises live-ab.sh results: pass counts, medians, paired per-seed wins, feature use and error texts.
Usage: live-ab-report.py <results.jsonl>...   Runs the provider refused (quota) are left out and counted."""
import json, re, statistics as st, sys
from collections import Counter, defaultdict
from math import comb

every = [json.loads(l) for f in sys.argv[1:] for l in open(f)]


def refused(r):
    return not r.get("toolCalls") and re.search(r"quota reached|usage limit|rate limit|hit your limit", r.get("reply") or "", re.I)


rows = [r for r in every if not refused(r)]
print("runs", len(rows), "crashed", sum(bool(r.get("crashed")) for r in rows), "timed out", sum(bool(r.get("timedOut")) for r in rows))
print("stopped to ask the user:", dict(Counter(r["arm"] for r in rows if r.get("asked"))) or "none")
shared = [r for r in rows if re.search(r"(?<![\w/])/(?:private/)?tmp/(?!claude-)", " ".join(r.get("tools", [])))]
print("used shared /tmp (other trials may have leaked in):", dict(Counter(r["arm"] for r in shared)) or "none")
print("not run (provider quota):", dict(Counter(r["harness"] for r in every if refused(r))) or "none")
METRICS = [("ms", "sec", 1000), ("context", "context", 1), ("toolCalls", "calls", 1), ("toolErrors", "errors", 1)]


def table(key):
    groups = defaultdict(lambda: defaultdict(list))
    for r in rows:
        groups[key(r)][r["arm"]].append(r)
    for g, arms in sorted(groups.items()):
        line = f"{g:28}"
        for arm in ("old", "new"):
            rs = arms[arm]
            line += f" | {arm} {sum(r['passed'] for r in rs)}/{len(rs)}"
            for m, name, div in METRICS:
                vals = [r[m] / div for r in rs if r.get(m) is not None]
                line += f" {name}={st.median(vals):.1f}" if vals else f" {name}=-"
        print(line)


table(lambda r: "ALL")
table(lambda r: r["harness"])
table(lambda r: r["task"])
table(lambda r: r["harness"] + "/" + r["task"])


def sign_test(wins, losses):
    n = wins + losses
    return min(1.0, 2 * sum(comb(n, k) for k in range(min(wins, losses) + 1)) / 2**n) if n else 1.0


pairs = defaultdict(dict)
for r in rows:
    pairs[r["harness"], r["task"], r["seed"]][r["arm"]] = r
pairs = {k: p for k, p in pairs.items() if len(p) == 2}
print(f"\n{len(pairs)} pairs")
only_new = sum(p["new"]["passed"] and not p["old"]["passed"] for p in pairs.values())
only_old = sum(p["old"]["passed"] and not p["new"]["passed"] for p in pairs.values())
print(f"passed: only new {only_new}, only old {only_old}, sign test p={sign_test(only_new, only_old):.3f}")
for m, name, _ in METRICS:
    ds = [(p["new"][m], p["old"][m]) for p in pairs.values() if all(p[a].get(m) is not None for a in ("old", "new"))]
    ratios = [n / o for n, o in ds if o]
    low, high = sum(n < o for n, o in ds), sum(n > o for n, o in ds)
    ratio = f"{st.median(ratios):.2f}" if ratios else "-"
    print(f"{name}: new lower {low}, higher {high}, tied {len(ds) - low - high}, p={sign_test(low, high):.3f}; median new/old {ratio}")

TOOL = re.compile(r"pacific (?:--\S+ )*tool call\s+([a-z_]+)|(?:mcp__pacific__|mcp pacific\.)([a-z_]+)|(pacific exec)\b")
print("\nruns using each feature")
for arm in ("old", "new"):
    used, n = Counter(), 0
    for r in rows:
        if r["arm"] != arm:
            continue
        n += 1
        text = "\n".join(r.get("tools", []))
        found = {next(g for g in m if g) for m in TOOL.findall(text)}
        found |= {f"read_thread:{k}" for k in ("question", "pattern") if "read_thread" in text and re.search(rf"\b{k}\b\\*\"?\s*:", text)}
        used.update(found)
    print(f"  {arm} ({n}):", ", ".join(f"{k} {v}" for k, v in used.most_common()))
print("\nerrors")
for arm in ("old", "new"):
    seen = Counter(re.sub(r"\s+", " ", e)[-220:] for r in rows if r["arm"] == arm for e in r.get("errors", []))
    print(f"  {arm}: {sum(seen.values())}")
    for e, n in seen.most_common(12):
        print(f"    {n}x {e}")
