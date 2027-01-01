"""Run with python3 tests/console_web/walk.py FACTORY CHROMIUM after building the CLI."""
import itertools
import json
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time


def walk(browser, login):
    sequence = itertools.count()
    session = None

    def call(method, **params):
        request = dict(id=next(sequence), method=method, params=params)
        if session:
            request["sessionId"] = session
        browser.stdin.write(json.dumps(request).encode() + b"\0")
        browser.stdin.flush()
        while True:
            packet = bytearray()
            while (byte := browser.stdout.read(1)) != b"\0":
                if not byte:
                    raise RuntimeError("Browser closed")
                packet.extend(byte)
            response = json.loads(packet)
            if response.get("id") == request["id"]:
                return response["result"]

    tab = call("Target.createTarget", url="about:blank")["targetId"]
    session = call("Target.attachToTarget", targetId=tab, flatten=True)["sessionId"]
    call("Page.enable")

    def evaluate(expression):
        return call("Runtime.evaluate", expression=expression, returnByValue=True)["result"]["value"]

    def visit(url):
        loader = call("Page.navigate", url=url)["loaderId"]
        for _ in range(100):
            if call("Page.getFrameTree")["frameTree"]["frame"]["loaderId"] == loader and evaluate(
                "document.readyState === 'complete' && !!document.querySelector('main')"
            ):
                return
            time.sleep(0.05)
        raise RuntimeError("Console page failed to load")

    def follow(label):
        visit(evaluate(f"Array.from(document.links).find(a => a.textContent === {json.dumps(label)}).href"))

    visit(login)
    for width in (375, 1280):
        call("Emulation.setDeviceMetricsOverride", width=width, height=900, mobile=False, deviceScaleFactor=1)
        for labels in (["View compiled execution plan"], ["feature.v1 · version 1"],
                       ["feature.v1 · version 1", "feature.v1 · version 2"]):
            follow("Workflows")
            for label in labels:
                follow(label)
            assert evaluate("document.documentElement.scrollWidth <= innerWidth"), (width, labels)
            assert evaluate("document.querySelector('.workflow ol').offsetWidth > 0")
            assert evaluate("document.querySelector('.workflow svg').getBoundingClientRect().width > 0") == (width > 700)
            assert evaluate("document.querySelectorAll('svg [data-step]').length === document.querySelectorAll('ol [data-step]').length")
    print("Workflow pages passed at both widths")


def timeout(*_):
    raise TimeoutError("Console walk timed out")


signal.signal(signal.SIGALRM, timeout)
signal.alarm(40)
with tempfile.TemporaryDirectory() as directory:
    root = Path(directory)
    source = Path(__file__).resolve().parents[2] / "workflows/feature.v1.json"
    candidate = json.loads(source.read_bytes())
    candidate.update(version="2", limits={"attempts": 1})
    (root / "draft.json").write_text(json.dumps(candidate))
    (root / "factory.json").write_text(json.dumps(dict(version=1, state_dir="state")))
    (root / "policy.json").write_text(json.dumps(dict(
        version=1, write_paths=["src"], timeout_seconds=30, attempts=1,
        gates=[dict(name="test", operation=dict(kind="native", program="true", args=[]))],
    )))
    server = subprocess.Popen([Path(sys.argv[1]).resolve(), "console", "serve", "--policy", "policy.json",
                               "--candidate", "draft.json"], cwd=root, stdout=subprocess.PIPE)
    try:
        url = server.stdout.readline().decode().strip()
        assert url.startswith("http://127.0.0.1:")
        # Chromium's pipe protocol uses descriptors 3 and 4.
        chrome = subprocess.Popen(["sh", "-c", 'exec "$@" 3<&0 4>&1 </dev/null >/dev/null', "sh",
                                   sys.argv[2], "--headless", "--remote-debugging-pipe", "--no-first-run",
                                   "--disable-background-networking", f"--user-data-dir={root / 'profile'}"],
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        try:
            walk(chrome, url)
        finally:
            chrome.terminate()
            chrome.wait(timeout=5)
    finally:
        server.terminate()
        server.wait(timeout=5)
