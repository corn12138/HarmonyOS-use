"""Compare MCP image responses on a stationary screen of one authorized HDC target."""

import argparse
import base64
import json
import os
from pathlib import Path
import statistics
import subprocess
import time


class Client:
    def __init__(self, binary, env):
        self.process = subprocess.Popen(
            [str(binary.resolve())],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            env=env,
        )
        self.sequence = 0

    def request(self, method, params):
        self.sequence += 1
        message = {
            "jsonrpc": "2.0",
            "id": self.sequence,
            "method": method,
            "params": params,
        }
        encoded = (json.dumps(message) + "\n").encode()
        start = time.perf_counter()
        self.process.stdin.write(encoded)
        self.process.stdin.flush()
        raw = self.process.stdout.readline()
        ms = (time.perf_counter() - start) * 1000
        if not raw:
            raise RuntimeError("MCP exited before returning the response")
        reply = json.loads(raw)
        result = reply.get("result")
        if result is None or result.get("isError"):
            raise RuntimeError(str(reply)[:500])
        return result, ms, len(raw)

    def shot(self, legacy):
        name, arguments = (
            ("hm_screenshot", {"save": False, "max_width": 640})
            if legacy
            else ("hm_visual", {})
        )
        result, ms, wire = self.request(
            "tools/call", {"name": name, "arguments": arguments}
        )
        picture = next(block for block in result["content"] if block["type"] == "image")
        data = base64.b64decode(picture["data"], validate=True)
        magic = b"\x89PNG" if legacy else b"\xff\xd8"
        if not data.startswith(magic):
            raise RuntimeError("Unexpected preview format")
        row = {"mcp_ms": round(ms, 1), "wire_bytes": wire, "preview_bytes": len(data)}
        if not legacy:
            report = json.loads(result["content"][0]["text"])
            row.update(
                device_image_bytes=report["device_image_bytes"],
                capture_ms=report["capture_ms"][0],
            )
        return row

    def close(self):
        self.process.stdin.close()
        self.process.wait(timeout=10)


def measure(before, after, env, rounds):
    env = env.copy()
    env.pop("HMOS_OWNER", None)
    clients, samples = {}, {"png": [], "visual": []}
    try:
        for name, path in [("png", before), ("visual", after)]:
            client = clients[name] = Client(path, env)
            client.request(
                "initialize",
                {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "measure-visual", "version": "1"},
                },
            )
        for i in range(rounds + 1):
            order = ["png", "visual"] if i % 2 == 0 else ["visual", "png"]
            for name in order:
                row = clients[name].shot(name == "png")
                if i:
                    samples[name].append(row)
    finally:
        for client in clients.values():
            client.close()
    medians = {
        name: {k: statistics.median(row[k] for row in group) for k in group[0]}
        for name, group in samples.items()
    }
    return {"rounds": rounds, "medians": medians, "samples": samples}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument(
        "--target", required=True, help="one connected target from hdc list targets -v"
    )
    parser.add_argument("--rounds", type=int, default=9)
    args = parser.parse_args()
    if args.rounds < 1:
        parser.error("--rounds must be positive")
    print(
        json.dumps(
            measure(
                args.before,
                args.after,
                dict(os.environ, HMOS_TARGET=args.target),
                args.rounds,
            ),
            indent=2,
        )
    )
