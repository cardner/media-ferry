#!/usr/bin/env python3
"""Summarise a Media Ferry trace log (MEDIA_FERRY_TRACE=1).

Groups spans under the user action or task that started them, and lists
each span name with its call count, total and max milliseconds, and rows
read. See docs/shared-context-plan.md, Phase 1.

    python3 scripts/trace_summary.py [trace.log] [--min-ms 5]
"""

import argparse
import os
import sys
from collections import OrderedDict


def default_path():
    root = os.environ.get("MEDIA_FERRY_TRACE_FILE")
    if root:
        return root
    return os.path.join(os.getcwd(), ".sony-sync", "trace.log")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("path", nargs="?", default=default_path())
    ap.add_argument("--min-ms", type=float, default=0.0,
                    help="hide span names whose total is below this")
    args = ap.parse_args()

    groups = OrderedDict()
    current = "(before first action)"
    misses = {}
    with open(args.path, encoding="utf-8") as f:
        for line in f:
            parts = line.rstrip("\n").split("\t")
            if len(parts) < 4:
                continue
            _, _, name, ms = parts[:4]
            rows = parts[4] if len(parts) > 4 else ""
            if ms == "-":
                if name.startswith("action ") or name.startswith("task.start "):
                    current = name
                    groups.setdefault(current, {})
                else:
                    misses.setdefault(current, {}).setdefault(name, 0)
                    misses[current][name] += 1
                continue
            g = groups.setdefault(current, {})
            s = g.setdefault(name, [0, 0.0, 0.0, 0])
            s[0] += 1
            s[1] += float(ms)
            s[2] = max(s[2], float(ms))
            s[3] += int(rows) if rows else 0

    for group, spans in groups.items():
        shown = [(n, s) for n, s in spans.items() if s[1] >= args.min_ms]
        if not shown and group not in misses:
            continue
        print(f"\n== {group}")
        print(f"   {'span':<40} {'calls':>5} {'total ms':>10} {'max ms':>9} {'rows':>9}")
        for name, (calls, total, mx, rows) in sorted(shown, key=lambda x: -x[1][1]):
            print(f"   {name:<40} {calls:>5} {total:>10.1f} {mx:>9.1f} {rows or '':>9}")
        for name, n in misses.get(group, {}).items():
            print(f"   {name:<40} {n:>5}  (marks)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
