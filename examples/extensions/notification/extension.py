#!/usr/bin/python3 -I
"""Append one event to an operator-owned local file."""
import json
import os
import sys


def deliver(request):
    if request["check"]:
        return "passed"
    path = os.environ.get("FACTORY_LOG", "")
    if not os.path.isabs(path):
        return "unavailable"
    flags = os.O_WRONLY | os.O_APPEND | os.O_CREAT | os.O_NOFOLLOW
    with os.fdopen(os.open(path, flags, 0o600), "a", encoding="utf-8") as log:
        log.write(json.dumps({"message": request["message"]}) + "\n")
    return "passed"


try:
    request = json.load(sys.stdin)
    if request["interface"] != 1:
        sys.exit(2)
    if request["method"] == "describe":
        print(json.dumps(dict(interface=1, name="local-log", kind="notification",
                              interfaces=[1], permissions=["append_log", "env:FACTORY_LOG"])))
    elif request["method"] == "run":
        print(json.dumps(dict(interface=1, status=deliver(request), findings=[])))
    else:
        sys.exit(2)
except (ValueError, TypeError, KeyError):
    sys.exit(2)
