"""Run the MCP Apps transport against a local, isolated HDC fixture (Unix)."""
import base64
import json
import os
from pathlib import Path
import select
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
BIN = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else ROOT / "target/release"
MOCK = r"""#!/bin/sh
set -eu
cd "$HOME"
printf '%s\n' "$*" >> calls
case "$1" in
  version) echo 'Ver: offline'; exit;;
  list) cat targets; exit;;
esac
test "$1" = -t && test "$2" = test-one || exit 8
if test "$3" = file; then
    cp "remote/${5##*/}" "$6"
    exit
fi
test "$3" = shell
case "$4" in
  *'uitest dumpLayout -p '*)
    if test -f hold_layout; then
        if ! mkdir layout_running 2>/dev/null; then touch collision; exit 3; fi
        cat layout
        while test -f hold_layout; do sleep 0.01; done
        rmdir layout_running
    else
        cat layout
    fi;;
  'snapshot_display -f '*|'uitest screenCap -p '*)
    case "$4" in
      snapshot*) test ! -f legacy || exit 1;;
    esac
    touch started
    while test -f hold; do sleep 0.015; done
    cp fixture "remote/${4##*/}";;
  'rm -f /data/local/tmp/hmos-'*) rm -f "remote/${4##*/}";;
  'uitest uiInput '*) echo "$4" >> sent;;
  *) exit 9;;
esac
"""
LAYOUT = ('<root bundleName="com.example.demo" bounds="[0,0][460,250]">'
          '<Button text="Continue" clickable="true" bounds="[40,40][120,110]"/></root>')


class Server:
    def __init__(self, directory, enabled=True):
        self.d = directory
        (self.d / "hdc").write_text(MOCK)
        (self.d / "hdc").chmod(0o700)
        (self.d / "remote").mkdir(exist_ok=True)
        (self.d / "targets").write_text("test-one USB Connected usb hdc\n")
        (self.d / "layout").write_text(LAYOUT)
        (self.d / "fixture").write_bytes((ROOT / "tests/fixtures/sparse-input.png").read_bytes())
        env = dict(HOME=str(self.d), HMOS_USE_HOME=str(self.d / "state"), HMOS_OWNER="primary",
                   HM_HDC_PATH=str(self.d / "hdc"), PATH="/usr/bin:/bin", HMOS_SCREEN=str(int(enabled)))
        self.process = subprocess.Popen([BIN / "hm-mcp"], env=env, cwd=self.d,
                                        stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        self.index = 0

    def __enter__(self):
        return self

    def __exit__(self, *_):
        (self.d / "hold").unlink(missing_ok=True)
        self.process.stdin.close()
        assert self.process.wait(timeout=8) == 0

    def send(self, method, **params):
        self.index += 1
        msg = dict(jsonrpc="2.0", id=self.index, method=method, params=params)
        self.process.stdin.write((json.dumps(msg) + "\n").encode())
        self.process.stdin.flush()
        return self.index

    def receive(self, expect, error=False):
        assert select.select([self.process.stdout], [], [], 6)[0], "MCP took too long"
        result = json.loads(self.process.stdout.readline())
        assert result["id"] == expect, (result["id"], expect)
        return result["error" if error else "result"]

    def rpc(self, method, **params):
        return self.receive(self.send(method, **params))

    def tool(self, name, **arguments):
        return self.rpc("tools/call", name=name, arguments=arguments)

    def open(self):
        self.rpc("initialize", protocolVersion="2025-06-18")
        uri = self.rpc("resources/list")["resources"][0]["uri"]
        content, = self.rpc("resources/read", uri=uri)["contents"]
        assert content["mimeType"] == "text/html;profile=mcp-app"
        assert content["uri"] == uri and "ui/initialize" in content["text"]
        assert "hm_screen_frame" in content["text"] and "__HM_VERSION__" not in content["text"]
        assert self.receive(self.send("resources/read", uri="ui://wrong/page"), error=True)["code"] == -32002
        return content["text"]

    def frame(self, key):
        for _ in range(20):
            result = self.tool("hm_screen_frame", view=key)
            assert not result["isError"] and not any(b["type"] == "image" for b in result["content"])
            body = result["structuredContent"]
            if body["state"] != "busy":
                return body
            time.sleep(.05)
        raise AssertionError("panel busy")

    def slow_capture(self, key):
        (self.d / "started").unlink(missing_ok=True)
        (self.d / "hold").touch()
        time.sleep(.51)
        pending = self.send("tools/call", name="hm_screen_frame", arguments={"view":key})
        for _ in range(200):
            if (self.d / "started").exists():
                return pending
            time.sleep(.01)
        raise AssertionError("capture not started")


def binding(result):
    return result["_meta"]["harmonyos/preview"]["view"]


def run(d):
    with Server(d, False) as s:
        assert "resources" not in s.rpc("initialize")["capabilities"]
        assert s.rpc("resources/list") == {"resources":[]}
        assert not {"hm_screen", "hm_screen_frame"}.intersection(t["name"] for t in s.rpc("tools/list")["tools"])
        assert s.tool("hm_screen_frame", view="a"*32)["isError"]
        assert not (d / "calls").exists()
    with Server(d) as s:
        s.open()
        assert s.frame("a"*32)["state"] == "released" and not (d / "calls").exists()
        (d / "layout").write_text('<root bundleName="com.ohos.sceneboard"><Node key="ScreenLockRootComponent"/></root>')
        locked = s.tool("hm_status")
        assert locked["_meta"]["harmonyos/preview"] == {"state":"device_locked", "view":None}
        assert not (d / "started").exists()
        (d / "layout").write_text(LAYOUT)
        status = s.tool("hm_status")
        key = binding(status)
        assert key and key not in str(status["structuredContent"])
        assert all(b["type"] == "text" for b in status["content"])
        assert status["_meta"] == s.tool("hm_screen")["_meta"]
        assert s.tool("hm_screen_frame", view=key, target="test-two")["isError"]
        assert not (d / "started").exists()
        print("PASS resource discovery and status do not capture, app binding required, reuse and opt-out")

        # Block only the preview privacy read. The next AI read must get the new
        # layout from the device, and the two uitest processes must never overlap.
        (d / "hold_layout").touch()
        pending = s.send("tools/call", name="hm_screen_frame", arguments={"view":key})
        try:
            for _ in range(300):
                if (d / "layout_running").exists():
                    break
                time.sleep(.01)
            assert (d / "layout_running").exists()
            (d / "layout").write_text(LAYOUT.replace("Continue", "Changed"))
            ai = s.send("tools/call", name="hm_elements", arguments={})
            time.sleep(.20)
            assert not (d / "collision").exists()
        finally:
            (d / "hold_layout").unlink(missing_ok=True)
        assert "Changed" in str(s.receive(ai)["structuredContent"])
        assert s.receive(pending)["structuredContent"]["state"] == "live"
        assert not (d / "collision").exists()
        (d / "layout").write_text(LAYOUT)
        print("PASS no concurrent uitest, AI reads fresh layout without waiting for an entire frame")

        before = s.tool("hm_elements")["structuredContent"]["snapshot"]
        visual = s.tool("hm_visual")
        ref = json.loads(visual["content"][0]["text"])["frame"]
        (d / "fixture").write_bytes(base64.b64decode(visual["content"][1]["data"]))
        pending = s.slow_capture(key)
        assert s.tool("hm_screen_frame", view=key)["structuredContent"]["state"] == "busy"
        assert s.tool("hm_elements", since=before)["structuredContent"]["snapshot"] == before
        assert not list((d / "state").glob("lease-*.json"))
        assert not (d / "sent").exists()
        (d / "hold").unlink()
        frame = s.receive(pending)["structuredContent"]
        assert frame["transport"] == "usb" and frame["state"] == "live"
        assert base64.b64decode(frame["frame"]["data"], validate=True).startswith(b"\xff\xd8")
        assert not list((d / "remote").iterdir())
        clicked = s.tool("hm_visual", frame=ref, guard=[20,36,140,68], targets=[[20,190,80,222]])
        assert json.loads(clicked["content"][0]["text"])["acknowledged"] == 1
        assert (d / "sent").read_text().splitlines() == ["uitest uiInput click 50 206"]
        print("PASS slow preview cannot queue more captures or stall AI, both AI references survive")

        pending = s.slow_capture(key)
        assert not s.tool("hm_release")["isError"]
        (d / "hold").unlink()
        assert s.receive(pending)["structuredContent"] == {"state":"released","frame":None}
        assert s.frame(key)["frame"] is None
        new = binding(s.tool("hm_screen"))
        assert new and new != key and s.frame(key)["frame"] is None
        pending = s.slow_capture(new)
        (d / "layout").write_text('<root bundleName="com.ohos.screenlock"/>')
        (d / "hold").unlink()
        assert s.receive(pending)["structuredContent"] == {"state":"device_locked","frame":None}
        count = (d / "calls").read_text().count("snapshot_display")
        (d / "layout").write_text('<root bundleName="app"><Password/></root>')
        assert s.frame(new) == {"state":"protected_screen","frame":None}
        (d / "layout").write_text(LAYOUT)
        lease = d / "state/lease-test_one.json"
        lease.write_text(json.dumps(dict(owner="other",target="test-one",acquired_at_ms=1,expires_at_ms=2**60)))
        assert s.frame(new) == {"state":"lease_held","frame":None}
        lease.unlink()
        (d / "targets").write_text("test-two USB Connected usb hdc\n")
        assert s.frame(new)["frame"] is None
        calls = (d / "calls").read_text()
        assert "test-two" not in calls and count == calls.count("snapshot_display")
        assert binding(s.tool("hm_status")) is None and s.frame(new)["frame"] is None
        print("PASS release, stale view, mid-capture lock, password, foreign lease, target replacement")

        (d / "targets").write_text("test-one USB Connected usb hdc\n")
        (d / "fixture").write_bytes((ROOT / "tests/fixtures/sparse-input.png").read_bytes())
        (d / "legacy").touch()
        token = binding(s.tool("hm_status"))
        assert s.frame(token)["state"] == "live" and "uitest screenCap" in (d / "calls").read_text()
        assert binding(s.tool("hm_status", screen=False)) is None and s.frame(token)["frame"] is None
        assert not list((d / "remote").iterdir()) and not list(d.rglob("hmos-*"))
        assert not list((d / "state").glob("lease-*.json"))
        print("PASS PNG fallback, preview disabled, no persistent screenshot or lease")


if __name__ == "__main__":
    if os.name == "posix":
        with tempfile.TemporaryDirectory(prefix="hm-panel-") as where:
            run(Path(where))
