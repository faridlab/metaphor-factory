#!/usr/bin/env python3
"""A local, persistent Orcargo fixture. No container runtime."""
import json
from pathlib import Path
import sys

args = sys.argv[1:]
if args == ["--version"]:
    print("orcargo 0.20.0")
    sys.exit(0)

file = Path("state.json")
state = json.loads(file.read_text())
mode = state["mode"]
version = state["version"]
history = state["history"]
attempts = history["attempts"]
now = 1000 + len(state["calls"])
actor = {"user": "hidden-login"}
if args[0] == "traffic":
    state["calls"].append(" ".join(args))
    if args[1] == "set":
        _, _, previous, release, share = args
        if mode == "set-failed":
            file.write_text(json.dumps(state))
            sys.exit(1)
        if share == "0":
            state["previous"] = previous
        else:
            assert release == version and previous == state.setdefault("previous", previous)
        state["share"] = int(share)
    else:
        assert args == ["traffic", "show"]
        print(json.dumps(dict(previous=state.get("previous", version),
                              version=version, share=state.get("share", 0))))
    file.write_text(json.dumps(state))
    sys.exit(0)
if args[0] == "measure":
    assert len(args) == 3 and args[1] == version and int(args[2]) > 0
    state["calls"].append("measure")
    state["since"] = int(args[2])
    file.write_text(json.dumps(state))
    counts = {"harm": (5, 5), "sparse": (12, 0), "invalid": (1, 2)}
    requests, errors = counts.get(mode, (400, 3))
    print(json.dumps(state.get("measurement", dict(requests=requests, errors=errors))))
    sys.exit(int(mode == "unavailable"))
if args == ["health"]:
    sys.exit(int((mode == "health" and version == "1.1.0") or
                 (mode == "bad-release" and version == "1.2.0")))
if args == ["rate"]:
    print("0.8" if mode == "rate" and version == "1.1.0" else "0.01")
    sys.exit(0)
if args == ["data"]:
    print("changed" if mode == "changed" and attempts else "original")
    sys.exit(0)

assert args[-4:] == ["--env", "demo", "--file", str(Path.cwd() / "orcargo.yaml")]
cmd, *rest = args[:-4]
state["calls"].append(cmd)
reply = None
code = 0


def attempt(kind, old, new, ending):
    attempts.append(dict(kind=kind, **{"from": old}, to=new, started=now, first=now,
                         before=now, finished=now, ending=ending, proven=ending == "succeeded",
                         message="failed hidden-output /private/example", by=actor))
    if ending == "succeeded":
        state["version"] = new


if cmd in ("check", "status"):
    assert rest == ["--json"]
    reply = dict(format=1, command=cmd, name="sample", environment="demo", outcome="ok",
                 findings=[dict(label="last update", outcome="ok", detail="hidden-output")])
    if mode == "disk" or (mode == "disk-after" and attempts):
        reply["outcome"] = "warn"
        reply["findings"].append(dict(label="disk", outcome="warn", detail="nearly full"))
    if attempts and attempts[-1].get("ending") == "restored":
        reply["outcome"] = "warn"
        reply["findings"][0]["outcome"] = "warn"
    if cmd == "status":
        if not history.get("backups") or mode == "stale":
            code = 1
            reply["outcome"] = "fail"
            reply["findings"].append(dict(label="backup", outcome="fail", detail="backup due"))
        reply["services"] = [
            dict(service=name, container=name, version=number, state="running", health="healthy",
                 since="now", ports=[18739], outcome="ok")
            for name, number in [("app", version), ("db", "9.9.9"),
                                 ("worker", "1.0.0" if mode == "wrong" else version)]]
        if mode == "missing-version":
            del reply["services"][0]["version"]
        if mode == "mixed":
            reply["services"][2]["version"] = "2.0.0"
        if mode == "unhealthy":
            reply["services"][0].update(state="exited", health="-", outcome="fail")
            reply["outcome"] = "fail"
            code = 1
elif cmd == "hold":
    assert rest == ["--json"]
    reply = dict(format=1, hold={"started": now, "reason": "wait"} if mode == "held" else None,
                 refusals=[])
elif cmd == "history":
    assert rest == ["--json"]
    if state.pop("fail_history_once", False):
        code = 1
    reply = history
elif cmd == "backup":
    assert not rest
    if mode != "missing":
        history.setdefault("backups", []).append(dict(started=now, finished=now,
            succeeded=True, version=version, by=actor))
elif cmd == "update":
    assert rest in (["1.1.0", "-y"], ["1.2.0", "-y"])
    if mode == "verbose":
        print("x" * (2 * 1024 * 1024), flush=True)
    if mode == "unknown":
        code = 2
    elif mode in ("failed", "restored", "self"):
        code = 1
        attempt("update", version, rest[0], "restored" if mode == "restored" else "failed")
        if mode == "self":
            attempt("rollback", rest[0], version, "succeeded")
            attempts[-1]["by_itself"] = True
    else:
        attempt("update", version, rest[0], "succeeded")
elif cmd == "rollback":
    receipt = Path("deployments/sample/current.json")
    keep = receipt.exists() and json.loads(receipt.read_text())["record"].get("database") == "keep"
    assert rest == ["--database", "keep" if keep else "restore", "-y"]
    state["database"] = rest[1]
    if mode == "rollback-hang":
        import time
        file.write_text(json.dumps(state))
        time.sleep(30)
    code = int(mode == "rollback-fail")
    attempt("rollback", attempts[-1]["to"], attempts[-1]["from"], "failed" if code else "succeeded")
    if mode == "unproven":
        attempts[-1]["proven"] = False
elif cmd == "restore-drill":
    assert not rest
    history["drills"].append(dict(started=now, finished=now, succeeded=True))
else:
    raise AssertionError(cmd)
file.write_text(json.dumps(state))
if reply is not None:
    print(json.dumps(reply))
sys.exit(code)
