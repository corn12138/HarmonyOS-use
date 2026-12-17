"""Local, single-viewer controls. Never stores frame payloads or pairing credentials."""
from collections import deque
import contextlib
import fcntl
import json
import os
from pathlib import Path
import re
import socket
import statistics
import threading
import time


def directory():
    return Path(os.environ.get("HMOS_USE_HOME", Path.home() / ".hmos-use")) / "mirror"


def socket_path(root, create=False):
    # Keep the same path calculation as hm-core/mirror.rs, including macOS's sun_path limit.
    path = root.resolve() / "control.sock"
    if len(os.fsencode(path)) < 104:
        return path
    info = root.stat()
    short = Path("/tmp") / f"hmos-mirror-{info.st_uid}-{info.st_dev:x}-{info.st_ino:x}"
    if create:
        short.mkdir(mode=0o700, exist_ok=True)
    if short.is_symlink() or short.stat().st_uid != os.getuid() or short.stat().st_mode & 0o077:
        raise RuntimeError("投屏临时目录需要由当前用户独占")
    return short / "control.sock"


def request(command):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.settimeout(2)
        try:
            client.connect(str(socket_path(directory())))
        except (FileNotFoundError, ConnectionRefusedError):
            return {"state": "offline"}
        client.sendall(command.encode("ascii") + b"\n")
        with client.makefile("rb") as stream:
            return json.loads(stream.readline(4096))


class Metrics:
    def __init__(self):
        self.lock = threading.Lock()
        self.frames = deque(maxlen=3600)
        self.reset()

    def reset(self):
        with self.lock:
            self.frames.clear()
            self.started = time.monotonic()
            self.n = self.changed = self.bytes = 0
            self.n_roi = self.motion = self.error = 0
            self.previous = None

    def ingest_log(self, stream):
        for line in stream:
            if b"showinfo@scene" in line:
                match = re.search(rb"checksum:([0-9A-F]+)", line)
                if not match:
                    continue
                with self.lock:
                    self.n += 1
                    checksum = match[1]
                    self.changed += int(checksum != self.previous)
                    self.previous = checksum
                    self.frames.append(time.monotonic())
            elif b"lavfi.signalstats.YDIF=" in line:
                with contextlib.suppress(ValueError):
                    difference = float(line.split(b"YDIF=")[-1])
                    with self.lock:
                        self.n_roi += 1
                        self.motion += int(difference > 1)
            elif b"Error" in line or b"failed" in line:
                with self.lock:
                    self.error += 1

    def read(self):
        with self.lock:
            now = time.monotonic()
            times = [t for t in self.frames if t >= now - 60]
            result = {"seconds": round(now - self.started, 2), "bytes": self.bytes,
                      "frames": self.n, "changes": self.changed, "errors": self.error}
            if self.n_roi:
                result.update(region_samples=self.n_roi, region_motion=self.motion)
            if self.frames:
                result["last_frame_ms"] = round((now - self.frames[-1]) * 1000)
        if len(times) > 1:
            gaps = sorted((b-a) * 1000 for a, b in zip(times, times[1:]))
            span = times[-1] - times[0]
            result.update(window_s=round(span, 2), fps=round((len(times)-1)/max(span, 0.001), 2),
                          interval_ms=[round(v, 2) for v in (statistics.median(gaps),
                                       gaps[int((len(gaps)-1)*.95)], max(gaps))],
                          gaps_over_100ms=sum(g > 100 for g in gaps))
        return result


class Monitor:
    def __init__(self):
        self.stop = threading.Event()
        self.metrics = Metrics()
        self.state = "waiting"

    def listen(self, server):
        while not self.stop.is_set():
            try:
                conn, _ = server.accept()
            except socket.timeout:
                continue
            except OSError:
                return
            with conn, contextlib.suppress(OSError):
                conn.settimeout(.5)
                command = conn.recv(32).strip()
                if command == b"stop":
                    self.state = "stopping"
                    self.stop.set()
                elif command == b"reset-stats":
                    self.metrics.reset()
                elif command != b"status":
                    continue
                data = {"state": self.state, **self.metrics.read()}
                conn.sendall(json.dumps(data, separators=(",", ":")).encode() + b"\n")

    @contextlib.contextmanager
    def active(self):
        root = directory()
        root.mkdir(mode=0o700, parents=True, exist_ok=True)
        if root.is_symlink() or root.stat().st_uid != os.getuid() or root.stat().st_mode & 0o077:
            raise RuntimeError("投屏控制目录需要由当前用户独占")
        with (root / "control.lock").open("a") as lock, socket.socket(socket.AF_UNIX) as server:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                raise RuntimeError("已有投屏会话，请先查看 status") from None
            path = socket_path(root, create=True)
            if path.is_socket():
                path.unlink()
            server.bind(str(path))
            server.listen(4)
            server.settimeout(.2)
            worker = threading.Thread(target=self.listen, args=(server,), daemon=True)
            worker.start()
            try:
                yield self
            finally:
                self.stop.set()
                worker.join(timeout=1)
                path.unlink(missing_ok=True)
                if path.parent != root.resolve():
                    with contextlib.suppress(OSError):
                        path.parent.rmdir()
