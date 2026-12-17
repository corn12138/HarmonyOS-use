#!/usr/bin/env python3
"""Read-only H.264 viewer for Mirror Lab. Python 3.9+, hmos, hdc, ffplay."""
import argparse
import contextlib
import getpass
import json
import os
from pathlib import Path
import re
import select
import socket
import subprocess
import sys
import threading

from monitor import Monitor, request


def checked(args):
    try:
        run = subprocess.run(args, capture_output=True, text=True, timeout=15, check=True)
    except (OSError, subprocess.SubprocessError) as e:
        raise RuntimeError("请检查 hmos link status、hdc 和已绑定设备") from e
    if re.search(r"\b(fail(ed)?|error)\b", run.stdout, re.I):
        raise RuntimeError("命令失败，请检查设备连接或端口占用")
    return run.stdout


def paired_target():
    config = Path(os.environ.get("HMOS_USE_HOME", Path.home() / ".hmos-use")) / "auto-link.json"
    original = config.read_bytes()
    link = json.loads(checked(["hmos", "link", "status", "--json"]))
    if config.read_bytes() != original or link.get("enabled") is not True:
        raise RuntimeError("请先使用 hmos link enable 绑定手机")
    pair = json.loads(original)
    if link.get("transport") == "usb":
        return pair["usb"]
    if link.get("transport") == "tcp" and link.get("wifi_verified") is True:
        return pair["endpoint"]
    raise RuntimeError("无法核实手机连接")


@contextlib.contextmanager
def forward(remote):
    command = [os.environ.get("HM_HDC_PATH", "hdc"), "-t", paired_target(), "fport"]

    def pairs():
        for line in checked(command + ["ls"]).splitlines():
            ports = [s for s in line.split() if s.startswith(("tcp:", "localabstract:"))]
            if len(ports) >= 2:
                yield tuple(ports[:2])

    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    local_spec, remote_spec = f"tcp:{port}", f"tcp:{remote}"
    if any(src == local_spec for src, _ in pairs()):
        raise RuntimeError("临时端口已在使用中，请重新连接")
    checked(command + [local_spec, remote_spec])
    try:
        if (local_spec, remote_spec) not in pairs():
            raise RuntimeError("未找到本次端口转发")
        yield port
    finally:
        try:
            if (local_spec, remote_spec) in pairs():
                checked(command + ["rm", local_spec, remote_spec])
        except RuntimeError:
            print(f"无法核实转发清理结果，请检查 hdc fport ls 中的 {local_spec}", file=sys.stderr)


def authenticate(sock, secret):
    sock.sendall(secret)
    with sock.makefile("rb", buffering=0) as stream:
        hello = bytearray()
        while len(hello) < 4:
            part = stream.read(4 - len(hello))
            if not part:
                break
            hello.extend(part)
    if hello != b"HMV1":
        raise RuntimeError("配对失败，请确认配对码和有效时间")


PLAYER = ["ffplay", "-loglevel", "error", "-autoexit", "-window_title", "HM / Mirror Lab",
          "-an", "-framedrop", "-flags", "low_delay", "-probesize", "32",
          "-framerate", "30", "-analyzeduration", "0", "-f", "h264", "-i", "pipe:0"]


def region(values):
    parts = tuple(float(v) for v in values.split(","))
    if len(parts) != 4:
        raise argparse.ArgumentTypeError("区域需为 x,y,w,h 四个比例")
    x, y, w, h = parts
    if not (0 <= x < 1 and 0 <= y < 1 and 0 < w <= 1-x and 0 < h <= 1-y):
        raise argparse.ArgumentTypeError("区域超出画面")
    return parts


def player_args(roi):
    args = PLAYER.copy()
    args[args.index("error")] = "info"
    graph = "showinfo@scene"
    if roi:
        x, y, w, h = roi
        graph = (f"split[full][sample];[sample]crop=iw*{w}:ih*{h}:iw*{x}:ih*{y},scale=96:54,"
                 "signalstats,metadata=mode=print:key=lavfi.signalstats.YDIF,nullsink;[full]" + graph)
    args[1:1] = ["-nostats", "-vf", graph]
    return args


def play(sock, monitor, roi=None):
    player = None
    try:
        while not monitor.stop.is_set():
            if player and player.poll() is not None:
                break
            if not select.select([sock], [], [], 0.15)[0]:
                continue
            chunk = sock.recv(65536)
            if not chunk:
                break
            if not player:
                player = subprocess.Popen(player_args(roi), stdin=subprocess.PIPE, stderr=subprocess.PIPE, bufsize=0)
                os.set_blocking(player.stdin.fileno(), False)
                pump = threading.Thread(target=monitor.metrics.ingest_log, args=(player.stderr,), daemon=True)
                pump.start()
                monitor.state = "streaming"
            with monitor.metrics.lock:
                monitor.metrics.bytes += len(chunk)
            remaining = memoryview(chunk)
            while len(remaining) and not monitor.stop.is_set():
                if select.select([], [player.stdin], [], 0.1)[1]:
                    n = player.stdin.write(remaining)
                    if n:
                        remaining = remaining[n:]
    except BrokenPipeError:
        pass
    finally:
        if player:
            player.stdin.close()
            if player.poll() is None:
                player.terminate()
            try:
                player.wait(timeout=1)
            except subprocess.TimeoutExpired:
                player.kill()
                player.wait()
            pump.join(timeout=1)
            player.stderr.close()
        monitor.state = "closed"
    if not player and not monitor.stop.is_set():
        raise RuntimeError("未收到视频数据")
    return monitor.metrics.read()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", nargs="?", choices=["start", "status", "reset-stats", "stop"], default="start")
    parser.add_argument("--region", type=region, help="仅统计指定区域亮度变化，填 x,y,w,h 比例")
    args = parser.parse_args()
    if args.action != "start":
        print(json.dumps(request(args.action), separators=(",", ":")))
        return
    if not sys.stdin.isatty():
        raise RuntimeError("请在终端内输入一次性配对码")
    code = getpass.getpass("输入手机配对码（端口-16 位字符） ").strip().lower()
    if not re.fullmatch(r"[0-9]{4,5}-[a-f0-9]{16}", code):
        raise RuntimeError("配对码格式错误")
    port, secret = code.split("-")
    if not 1024 <= int(port) <= 65535:
        raise RuntimeError("端口无效")
    with Monitor().active() as monitor, forward(int(port)) as local:
        with socket.create_connection(("127.0.0.1", local), timeout=5) as sock:
            authenticate(sock, secret.encode("ascii"))
            print("已配对，请在手机确认共享。关闭播放窗口即可停止。")
            print(json.dumps(play(sock, monitor, args.region), separators=(",", ":")))


if __name__ == "__main__":
    try:
        main()
    except (KeyboardInterrupt, BrokenPipeError):
        pass
    except RuntimeError as e:
        sys.exit(str(e))
    except (KeyError, ValueError, OSError):
        sys.exit("请检查配对配置、手机授权和 ffplay。")
