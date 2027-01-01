#!/usr/bin/python3 -I
"""A small gate. Replace the check and declare only the permissions it needs."""
import json
from pathlib import Path
import sys


def run():
    if Path("index.html").is_file():
        return dict(interface=1, status="passed", findings=[])
    return dict(interface=1, status="failed",
                findings=[dict(text="Missing entry page", path="index.html")])


try:
    request = json.load(sys.stdin)
    if request["interface"] != 1:
        sys.exit(2)
    if request["method"] == "describe":
        print(json.dumps(dict(interface=1, name="sample", kind="gate", interfaces=[1],
                              permissions=["checkout"])))
    elif request["method"] == "run":
        print(json.dumps(run()))
    else:
        sys.exit(2)
except (ValueError, TypeError, KeyError):
    sys.exit(2)
