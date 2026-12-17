"""No phone, signing profile or screen access. Exercise the production TCP channel."""
from pathlib import Path
import io
import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "examples/mirror"))
import view


def ffmpeg(*args, data=None):
    return subprocess.run(["ffmpeg", "-nostdin", "-loglevel", "error", *args],
                          input=data, stdout=subprocess.PIPE, check=True, timeout=15).stdout


class StreamTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.tmp.cleanup)
        cls.bin = Path(cls.tmp.name) / "sender"
        subprocess.run(["c++", "-pthread", "-std=c++17", "-Wall", "-Wextra", "-Werror",
                        str(ROOT / "tests/mirror_sender.cpp"), "-o", str(cls.bin)], check=True)

    def setUp(self):
        self.proc = subprocess.Popen([self.bin], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        self.addCleanup(self.close)
        port, self.key = self.proc.stdout.readline().strip().split(b"-")
        self.addr = "127.0.0.1", int(port)

    def close(self):
        if self.proc.poll() is None:
            self.proc.stdin.close()
            self.proc.wait(3)
        self.proc.stdout.close()
        self.assertEqual(self.proc.returncode, 0)

    def connect(self):
        client = socket.create_connection(self.addr, timeout=3)
        self.addCleanup(client.close)
        view.authenticate(client, self.key)
        return client

    def send(self, data):
        self.proc.stdin.write(data)
        self.proc.stdin.flush()

    def packet(self, data):
        self.send(str(len(data)).encode() + b"\n" + data)

    def status(self):
        self.send(b"status\n")
        return int(self.proc.stdout.readline())

    def test_auth_and_consent(self):
        with socket.create_connection(self.addr, timeout=3) as rejected:
            with self.assertRaises(RuntimeError):
                view.authenticate(rejected, b"x" * 16)
        good = self.connect()
        self.packet(b"codec-config")
        self.assertEqual(self.status(), 3)
        good.settimeout(.15)
        with self.assertRaises(socket.timeout):
            good.recv(1)
        self.send(b"start\n")
        good.settimeout(3)
        self.assertEqual(good.recv(12, socket.MSG_WAITALL), b"codec-config")
        good.close()
        for _ in range(30):
            if self.status() == -1:
                return
            time.sleep(.03)
        self.fail("sender did not detect viewer exit")

    def test_backpressure(self):
        good = self.connect()
        for _ in range(13):
            self.packet(b"frame")
        self.assertEqual(self.status(), -2)
        self.assertEqual(good.recv(1), b"")

    def test_fragmented_h264(self):
        good = self.connect()
        clip = ffmpeg("-f", "lavfi", "-i", "testsrc2=size=352x640:rate=30", "-frames:v", "60",
                      "-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency",
                      "-g", "30", "-f", "h264", "pipe:1")
        self.packet(clip[:2])
        self.send(b"start\n")
        result = bytearray(good.recv(2, socket.MSG_WAITALL))
        for i in range(2, len(clip), 31991):
            chunk = clip[i:i+31991]
            self.packet(chunk)
            result.extend(good.recv(len(chunk), socket.MSG_WAITALL))
        self.assertEqual(bytes(result), clip)
        hashes = ffmpeg("-f", "h264", "-i", "pipe:0", "-f", "framehash", "pipe:1", data=result)
        self.assertEqual(len({line.split(b",")[-1] for line in hashes.splitlines() if not line.startswith(b"#")}), 60)
        proc = subprocess.run(view.player_args(view.region("0.3,0.265,0.4,0.21")), input=result,
                              env={**os.environ, "SDL_VIDEODRIVER": "dummy", "SDL_AUDIODRIVER": "dummy"},
                              stderr=subprocess.PIPE, check=True, timeout=10)
        stats = view.Monitor().metrics
        stats.ingest_log(io.BytesIO(proc.stderr))
        sample = stats.read()
        self.assertGreater(sample["frames"], 0)
        self.assertGreater(sample["region_motion"], 0)
        self.assertEqual(sample["errors"], 0)


class MonitorTests(unittest.TestCase):
    def test_command_line_and_mcp_use_the_same_viewer(self):
        for suffix in ("", "长目录" * 16):
            with self.subTest(suffix=suffix), tempfile.TemporaryDirectory(dir="/tmp") as base:
                self.check_viewer(str(Path(base) / suffix))

    def check_viewer(self, home):
        binaries = Path(os.environ.get("HMOS_BIN_DIR", ROOT / "target/release"))
        if not (binaries / "hm-mcp").exists() or not (binaries / "hmos").exists():
            self.skipTest("build the workspace to include CLI and MCP tests")
        with mock.patch.dict(os.environ, {
                "HMOS_USE_HOME": home, "HM_HDC_PATH": str(Path(home) / "no-device")}):
            def cli(op):
                return json.loads(subprocess.check_output([binaries / "hmos", "mirror", op], timeout=5))
            def mcp(op, **other):
                req = {"id": 1, "jsonrpc": "2.0", "method": "tools/call",
                       "params": {"name": "hm_mirror", "arguments": {"op": op, **other}}}
                raw = subprocess.check_output([binaries / "hm-mcp"], input=json.dumps(req) + "\n",
                                              text=True, timeout=5)
                return json.loads(raw)["result"]

            self.assertEqual(cli("status"), {"state": "offline"})
            with view.Monitor().active() as monitor:
                monitor.state = "streaming"
                monitor.metrics.ingest_log(io.BytesIO(b"[showinfo@scene] checksum:DEADF00D\n"))
                self.assertEqual(cli("status")["frames"], 1)
                self.assertEqual(view.request("status")["frames"], 1)
                self.assertEqual(mcp("status")["structuredContent"]["frames"], 1)
                self.assertTrue(mcp("stop", target="other")["isError"])
                self.assertTrue(mcp("start")["isError"])
                self.assertEqual(cli("reset-stats")["frames"], 0)
                self.assertFalse(monitor.stop.is_set())
                self.assertEqual(mcp("stop")["structuredContent"]["state"], "stopping")
                self.assertTrue(monitor.stop.is_set())
            self.assertEqual(cli("status"), {"state": "offline"})
            with view.Monitor().active() as monitor:
                self.assertEqual(cli("stop")["state"], "stopping")
                self.assertTrue(monitor.stop.is_set())
            self.assertEqual(mcp("status")["structuredContent"], {"state": "offline"})

    def test_idle_viewer_is_stoppable_and_exclusive(self):
        with tempfile.TemporaryDirectory(dir="/tmp") as home, mock.patch.dict(os.environ, {"HMOS_USE_HOME": home}):
            self.assertEqual(view.request("status"), {"state": "offline"})
            a, b = socket.socketpair()
            with a, b, view.Monitor().active() as monitor:
                with self.assertRaises(RuntimeError), view.Monitor().active():
                    self.fail("second viewer acquired the same socket")
                monitor.metrics.ingest_log(io.BytesIO(b"[showinfo@scene] checksum:DEADF00D\n"))
                self.assertEqual(view.request("status")["frames"], 1)
                self.assertEqual(view.request("reset-stats")["frames"], 0)
                self.assertFalse(monitor.stop.is_set())
                output = []
                worker = threading.Thread(target=lambda: output.append(view.play(a, monitor)), daemon=True)
                worker.start()
                worker.join(.35)
                self.assertTrue(worker.is_alive())
                self.assertEqual(view.request("stop")["state"], "stopping")
                worker.join(2)
                self.assertFalse(worker.is_alive())
                self.assertEqual(output[0]["bytes"], 0)
            self.assertEqual(view.request("status"), {"state": "offline"})


class ForwardTests(unittest.TestCase):
    def test_remove_only_own_mapping(self):
        calls = []
        def fake(args):
            calls.append(args)
            if args[-1] == "ls" and len(calls) > 1:
                return "dev " + " ".join(calls[1][-2:]) + " [Forward]\n"
            return ""
        with mock.patch.object(view, "paired_target", return_value="dev"), mock.patch.object(view, "checked", fake):
            with self.assertRaises(ValueError):
                with view.forward(33001):
                    raise ValueError()
        self.assertEqual(calls[-1][-3:], ["rm", *calls[1][-2:]])


if __name__ == "__main__":
    unittest.main()
