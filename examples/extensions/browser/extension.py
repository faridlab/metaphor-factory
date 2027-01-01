#!/usr/bin/python3 -I
"""Render the committed index page with an operator-selected Chromium command."""
import json
import os
from pathlib import Path
import subprocess
import sys


def run(check, output):
    page = Path("index.html")
    if not page.is_file():
        return "failed"
    if check:
        return "passed"
    browser = os.environ.get("FACTORY_BROWSER", "")
    if not os.path.isabs(browser):
        return "unavailable"
    result = subprocess.run(
        [browser, "--headless", "--dump-dom", "--disable-background-networking",
         "--user-data-dir=" + output, page.resolve().as_uri()],
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return "passed" if result.returncode == 0 else "failed"


try:
    request = json.load(sys.stdin)
    if request["interface"] != 1:
        sys.exit(2)
    if request["method"] == "describe":
        print(json.dumps(dict(interface=1, name="browser", kind="gate", interfaces=[1],
                              permissions=["checkout", "output", "network", "env:FACTORY_BROWSER"])))
    elif request["method"] == "run":
        print(json.dumps(dict(interface=1, status=run(request["check"], request["output"]), findings=[])))
    else:
        sys.exit(2)
except (ValueError, TypeError, KeyError):
    sys.exit(2)
