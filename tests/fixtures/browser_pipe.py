#!/usr/bin/python3
"""A scripted CDP peer. Use the same file descriptors as Chromium."""
import json
import os
from pathlib import Path
import sys
import time

profile = Path(next(a.split("=", 1)[1] for a in sys.argv if a.startswith("--user-data-dir=")))
assert "--remote-debugging-pipe" in sys.argv
assert any("MAP * ~NOTFOUND" in a for a in sys.argv)
assert any(a.startswith("--proxy-bypass-list=<-loopback>;") for a in sys.argv)
assert profile.stat().st_mode & 0o777 == 0o700
Path(__file__).with_suffix(".profile").write_text(str(profile))


def send(**message):
    out.write(json.dumps(message).encode() + b"\0")
    out.flush()


def event(method, **params):
    send(method=method, params=params, sessionId="main")


with os.fdopen(3, "rb") as pipe, os.fdopen(4, "wb") as out:
    while True:
        data = bytearray()
        while (byte := pipe.read(1)) != b"\0":
            if not byte:
                sys.exit()
            data.extend(byte)
        call = json.loads(data)
        method, params = call["method"], call["params"]
        result = {}
        if method == "Target.setDiscoverTargets":
            for kind, url in (("browser_ui", "chrome://omnibox-popup.top-chrome/"),
                              ("service_worker", "chrome-extension://builtin/background.js")):
                send(method="Target.targetCreated", params={"targetInfo": {"type": kind, "url": url}})
        if method == "Target.createTarget":
            result = {"targetId": "tab"}
        if method == "Target.attachToTarget":
            result = {"sessionId": "main"}
        if method == "Page.navigate":
            clicked = False
            url = params["url"]
            if url.endswith("/hang"):
                time.sleep(60)
            if url.endswith("/broken"):
                event("Runtime.consoleAPICalled", type="error")
                event("Runtime.exceptionThrown")
                event("Network.responseReceived", response={"url": url, "status": 503})
                event("Network.requestWillBeSent", requestId="missing", request={"url": url})
                event("Network.loadingFailed", requestId="missing")
                event("Network.responseReceived", response={"url": url + "/optional", "status": 404})
                event("Fetch.requestPaused", requestId="bad", request={"url": "https://outside.invalid/r?private=1"})
                event("Page.windowOpen", url="https://popup.invalid/")
                event("Target.targetCreated", targetInfo={"type": "page", "url": "chrome://settings/"})
                event("Target.attachedToTarget", sessionId="other",
                      targetInfo={"type": "worker", "url": "https://worker.invalid/"})
            result = {"frameId": "root"}
            if url.endswith("/refused"):
                result["errorText"] = "net::ERR_BLOCKED_BY_CLIENT"
            else:
                event("Page.loadEventFired")
        if method == "Accessibility.getFullAXTree":
            result = {"nodes": []}
            if url.endswith(("/disabled", "/working")):
                result["nodes"].append({"backendDOMNodeId": 3, "role": {"value": "button"},
                                        "name": {"value": "Save"}})
        if method == "DOM.resolveNode":
            assert params["backendNodeId"] == 3
            result = {"object": {"objectId": "save"}}
        if method == "Input.dispatchMouseEvent":
            assert url.endswith("/working")
            clicked = params["type"] == "mouseReleased"
        if method == "Fetch.continueRequest":
            assert params["requestId"] != "bad"
        if method == "Page.createIsolatedWorld":
            result = {"executionContextId": 1}
        if method == "Runtime.evaluate":
            value = ["page wider than viewport"] if url.endswith("/broken") else []
            if "innerText.includes" in params["expression"]:
                value = clicked
            result = {"result": {"value": value}}
        if method == "Runtime.callFunctionOn":
            if params.get("objectId") == "save":
                point = None if url.endswith("/disabled") else {"x": 10, "y": 20}
                result = {"result": {"value": point}}
            else:
                assert params["arguments"][0] == params["arguments"][1]
                result = {"result": {"value": 0}}
        if method == "Page.captureScreenshot":
            assert not url.endswith("/refused")
            result = {"data": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="}
        send(id=call["id"], result=result)
