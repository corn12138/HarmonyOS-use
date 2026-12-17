"""Explicit Wi-Fi test using synthetic H.264 on Mac → phone → Mac, without capturing a screen."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import contextlib
import json
import os
from pathlib import Path
import secrets
import socket
import statistics
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "examples/mirror"))
import view


@contextlib.contextmanager
def round_trip(source_port):
    target = view.paired_target()
    if ":" not in target:
        raise RuntimeError("需要已配对的 Wi-Fi 设备，当前走的是 USB")
    hdc = [os.environ.get("HM_HDC_PATH", "hdc"), "-t", target]

    def pairs():
        lines = view.checked(hdc + ["fport", "ls"]).splitlines()
        return {tuple(s for s in row.split() if s.startswith(("tcp:", "localabstract:"))) for row in lines}

    previous = pairs()
    remote = 49152 + secrets.randbelow(16382)
    rule = (f"tcp:{remote}", f"tcp:{source_port}")
    if remote == source_port or any(set(rule).intersection(entry) for entry in previous):
        raise RuntimeError("测试端口已被占用")
    view.checked(hdc + ["rport", *rule])
    try:
        if rule not in pairs() or view.paired_target() != target:
            raise RuntimeError("无法确认同台设备的反向转发")
        with view.forward(remote) as local:
            yield local
    finally:
        if rule in pairs():
            view.checked(hdc + ["fport", "rm", *rule])
        if previous != pairs():
            raise RuntimeError("转发列表有变化，请核对 hdc fport ls")


def clip(seconds):
    data = subprocess.check_output([
        "ffmpeg", "-loglevel", "error", "-nostdin", "-f", "lavfi", "-i", "testsrc2=size=720x1280:rate=30",
        "-frames:v", str(seconds * 30), "-c:v", "libx264", "-threads", "2", "-preset", "ultrafast",
        "-tune", "zerolatency", "-b:v", "3000k", "-maxrate", "3200k", "-bufsize", "3200k",
        "-x264-params", "aud=1:repeat-headers=1", "-g", "30", "-f", "h264", "pipe:1"])
    aud = bytes.fromhex("0000000109")
    parts = data.split(aud)
    if parts[0] or len(parts) != 1 + seconds * 30:
        raise RuntimeError("合成码流缺少 H.264 帧边界")
    return [aud + packet for packet in parts[1:]]


def measure(proc, packets):
    port, key = proc.stdout.readline().strip().split(b"-")
    sent, arrived, received = [], [], bytearray()

    def send():
        start = time.monotonic()
        proc.stdin.write(b"start\n")
        for n, packet in enumerate(packets):
            time.sleep(max(0, start + n / 30 - time.monotonic()))
            sent.append(time.monotonic())
            proc.stdin.write(str(len(packet)).encode() + b"\n" + packet)
            proc.stdin.flush()

    with round_trip(int(port)) as local, socket.create_connection(("127.0.0.1", local), 5) as sock:
        view.authenticate(sock, key)
        with ThreadPoolExecutor(max_workers=1) as pool:
            sender = pool.submit(send)
            try:
                for packet in packets:
                    start = len(received)
                    while len(received) - start < len(packet):
                        part = sock.recv(len(packet) - (len(received) - start))
                        if not part:
                            raise RuntimeError(f"连接关闭，仅收到 {len(arrived)} 帧")
                        received.extend(part)
                    arrived.append(time.monotonic())
                    if received[start:] != packet:
                        raise RuntimeError("接收内容不匹配")
            finally:
                if len(arrived) != len(packets):
                    proc.terminate()
            sender.result(timeout=3)

    hashes = subprocess.check_output(["ffmpeg", "-xerror", "-loglevel", "error", "-threads", "2", "-f", "h264",
                                     "-i", "pipe:0", "-f", "framehash", "pipe:1"], input=received)
    unique = len({line.split(b",")[-1] for line in hashes.splitlines() if not line.startswith(b"#")})
    if unique != len(packets):
        raise RuntimeError(f"仅解出 {unique} 个不同画面")

    def summary_ms(values):
        ordered = sorted(v * 1000 for v in values)
        return [round(v, 2) for v in (statistics.median(ordered), ordered[int(.95 * (len(ordered)-1))], max(ordered))]

    intervals = [b-a for a,b in zip(arrived, arrived[1:])]
    print(json.dumps({"source": "synthetic_mac_phone_mac", "frame_count": len(sent), "decoded_unique": unique,
                      "bytes": len(received), "identical": True,
                      "arrival_fps": round((len(arrived)-1)/(arrived[-1]-arrived[0]), 2),
                      "interval_ms_median_p95_max": summary_ms(intervals),
                      "gaps_over_100ms": sum(d > .1 for d in intervals),
                      "round_trip_ms_median_p95_max": summary_ms(b-a for a,b in zip(sent, arrived)),
                      "rules_restored": True}))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--seconds", type=int, default=10, choices=range(2, 61))
    parser.add_argument("--wifi", action="store_true", required=True, help="创建并清理临时 HDC 双向转发")
    args = parser.parse_args()
    packets = clip(args.seconds)
    with tempfile.TemporaryDirectory() as tmp:
        binary = str(Path(tmp) / "sender")
        subprocess.run(["c++", "-std=c++17", "-pthread", str(ROOT / "tests/mirror_sender.cpp"), "-o", binary],
                       check=True)
        with subprocess.Popen([binary], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
            try:
                measure(proc, packets)
            finally:
                if proc.poll() is None:
                    proc.terminate()


if __name__ == "__main__":
    main()
