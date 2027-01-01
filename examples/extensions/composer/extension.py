#!/usr/bin/python3 -I
"""Use an installed Composer command, with plugins and scripts disabled."""
import json
import os
import subprocess
import sys


def run(check, output):
    if check:
        return "passed" if os.path.isfile("composer.json") else "failed"
    composer = os.environ.get("FACTORY_COMPOSER", "")
    if not os.path.isabs(composer):
        return "unavailable"
    env = dict(PATH="/usr/bin:/bin", COMPOSER_HOME=output, COMPOSER_NO_INTERACTION="1")
    for action in ("validate", "audit"):
        result = subprocess.run(
            [composer, action, "--no-plugins", "--no-scripts"], env=env,
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if result.returncode:
            return "failed"
    return "passed"


try:
    request = json.load(sys.stdin)
    if request["interface"] != 1:
        sys.exit(2)
    if request["method"] == "describe":
        print(json.dumps(dict(interface=1, name="composer", kind="gate", interfaces=[1],
                              permissions=["checkout", "output", "network", "env:FACTORY_COMPOSER"])))
    elif request["method"] == "run":
        print(json.dumps(dict(interface=1, status=run(request["check"], request["output"]), findings=[])))
    else:
        sys.exit(2)
except (ValueError, TypeError, KeyError):
    sys.exit(2)
