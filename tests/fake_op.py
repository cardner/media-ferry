#!/usr/bin/env python3
"""A stand-in for 1Password's `op`, for the tests in src/secrets.rs.

It keeps items in items.json beside it and logs its arguments to args.log.
The file `mode` makes it refuse, hang, answer nonsense or forget.
"""
import json
import os
import re
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))


def path(name):
    return os.path.join(HERE, name)


def fail(message):
    sys.exit("[ERROR] 2026/01/01 00:00:00 " + message)


args = sys.argv[1:]
with open(path("args.log"), "a") as log:
    log.write(json.dumps(args) + "\n")
mode = open(path("mode")).read() if os.path.exists(path("mode")) else ""
given = sys.stdin.buffer.read().decode()
if mode == "dismissed":
    fail("authorization prompt dismissed, please try again")
if mode == "no account":
    # the real one asks on the terminal when it has one, and waits
    alone = os.getsid(0) == os.getpid()
    try:
        os.close(os.open("/dev/tty", os.O_RDWR))
        alone = False
    except OSError:
        pass
    with open(path("terminal"), "w") as out:
        out.write("none" if alone else "the app's")
    fail("No accounts configured for use with 1Password CLI.\n\nYou can either:\n - Turn on the "
         "1Password desktop app integration to sign in with the accounts you've added to the app")
if mode == "hang":
    time.sleep(60)
if mode == "garbage":
    sys.stdout.write("s3cret")
    sys.exit()

items = json.load(open(path("items.json")))
words = [a for a in args if not a.startswith("--")]


def find(key):
    item = items.get(key)
    if item is None or item.get("archived"):
        fail('"%s" isn\'t an item. Specify the item with its UUID, name, or domain.' % key)
    return item


def save():
    with open(path("items.json"), "w") as out:
        json.dump(items, out)


def value(match):
    _, item, *_, field = match.group(1).strip()[len("op://"):].split("/")
    for f in find(item)["fields"]:
        if field in (f["id"], f["label"]):
            return f.get("value", "")
    fail("could not read secret: item does not have a field '%s'" % field)


if words == ["inject"]:
    sys.stdout.buffer.write(re.sub(r"\{\{ (op://.*?) \}\}", value, given).encode())
elif words[:2] == ["item", "create"] and words[2:] == ["-"]:
    item = json.loads(given)
    item["id"] = "item%d" % (len(items) + 1)
    item["vault"] = {"id": "vault1", "name": "Private"}
    for i, field in enumerate(item["fields"]):
        if field["id"] != "notesPlain":
            field["id"] = "f%d" % i
        if mode == "forgets":
            field["value"] = ""
    items[item["id"]] = item
    save()
    print(json.dumps(item))
elif words[:2] == ["item", "get"]:
    print(json.dumps(find(words[2])))
elif words[:2] == ["item", "edit"]:
    find(words[2])
    items[words[2]] = json.loads(given)
    save()
    print(given)
elif words[:2] == ["item", "delete"] and "--archive" in args:
    find(words[2])["archived"] = True
    save()
else:
    fail("unknown command")
