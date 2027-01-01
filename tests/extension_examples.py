"""Exercise the example programs without a browser, Composer or a network."""
import json
from pathlib import Path
import subprocess
import tempfile

EXAMPLES = Path(__file__).resolve().parents[1] / "examples" / "extensions"


def check(folder, name, kind):
    program = EXAMPLES / folder / "extension.py"
    with tempfile.TemporaryDirectory() as private:
        root = Path(private)
        log = root / "events"
        tool = root / "tool"
        tool.write_text('#!/bin/sh\necho "$*" >> calls\n')
        tool.chmod(0o700)
        env = dict(PATH="/usr/bin:/bin", FACTORY_BROWSER=str(tool),
                   FACTORY_COMPOSER=str(tool), FACTORY_LOG=str(log))

        def exchange(request, code=0):
            result = subprocess.run([program], input=request, cwd=root, env=env,
                                    capture_output=True, timeout=3)
            assert result.returncode == code, (name, result.stderr)
            if code:
                assert not result.stdout
                return
            reply = json.loads(result.stdout)
            assert reply["interface"] == 1
            return reply

        exchange(b"", 2)
        exchange(b'{"interface":0,"method":"describe"}', 2)
        description = exchange(b'{"interface":1,"method":"describe"}')
        assert description["name"] == name and description["kind"] == kind
        assert 1 in description["interfaces"]
        request = dict(interface=1, method="run", check=False)
        if "output" in description["permissions"]:
            output = root / "output"
            output.mkdir()
            request["output"] = str(output)
        if kind == "gate":
            (root / "composer.json").write_text("{}")
            (root / "index.html").write_text("<p>Ready</p>")
            request["revision"] = "a" * 40
        else:
            request["message"] = "Test."
        assert exchange(json.dumps(request).encode())["status"] == "passed"
        if kind == "notification":
            assert json.loads(log.read_text()) == {"message": "Test."}
        elif folder == "composer":
            assert [line.split()[0] for line in (root / "calls").read_text().splitlines()] == ["validate", "audit"]
        elif folder == "browser":
            assert "index.html" in (root / "calls").read_text()
        request["check"] = True
        assert exchange(json.dumps(request).encode())["status"] == "passed"
        if kind == "notification":
            assert len(log.read_text().splitlines()) == 1


if __name__ == "__main__":
    check("browser", "browser", "gate")
    check("composer", "composer", "gate")
    check("notification", "local-log", "notification")
    check("template", "sample", "gate")
