"""Prints the licences of the crates built into Media Ferry.

    python3 scripts/third-party-notices.py <target> [<target>...] > THIRD-PARTY-NOTICES.txt
"""

import json
import subprocess
import sys
from pathlib import Path

NAMES = ("LICENSE", "LICENCE", "COPYING", "COPYRIGHT", "NOTICE", "UNLICENSE")
MIT = """\
Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE."""


def crates(target):
    out = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target],
        check=True,
        stdout=subprocess.PIPE,
    ).stdout
    meta = json.loads(out)
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    # what the program is built from, without what only tests use
    root = meta["resolve"]["root"]
    seen, todo = {root}, [root]
    while todo:
        for dep in nodes[todo.pop()]["deps"]:
            used = any(k["kind"] != "dev" for k in dep["dep_kinds"])
            if used and dep["pkg"] not in seen:
                seen.add(dep["pkg"])
                todo.append(dep["pkg"])
    seen.remove(root)
    return [p for p in meta["packages"] if p["id"] in seen]


def texts(package):
    folder = Path(package["manifest_path"]).parent
    files = sorted(f for f in folder.iterdir() if f.is_file() and f.name.upper().startswith(NAMES))
    if files:
        return [f.read_text(encoding="utf-8", errors="replace").strip() for f in files]
    if "MIT" in (package["license"] or ""):
        who = ", ".join(package["authors"]) or f"the {package['name']} authors"
        return [f"(No licence file in the package, which is marked MIT.)\nCopyright (c) {who}\n\n{MIT}"]
    sys.exit(f"{package['name']}: no licence text found")


packages = {p["id"]: p for target in sys.argv[1:] for p in crates(target)}
if not packages:
    sys.exit(__doc__)
users = {}
for p in sorted(packages.values(), key=lambda p: (p["name"], p["version"])):
    for text in texts(p):
        users.setdefault(text, []).append(p)

sys.stdout.reconfigure(encoding="utf-8", newline="\n")
print("Media Ferry is under the GPL, in COPYING. It is built with Rust and with the")
print("packages below, which are under their own licences.")
for text, using in users.items():
    print("\n" + "=" * 78)
    for p in using:
        print(f"{p['name']} {p['version']} ({p['license']}) {p['repository'] or ''}".rstrip())
    print("-" * 78 + "\n\n" + text)
