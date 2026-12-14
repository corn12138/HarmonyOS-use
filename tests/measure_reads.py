"""Compare two local MCP executables on the same USB-free screen fixture (macOS/Linux)."""

import argparse
import json
import math
import os
from pathlib import Path
import statistics
import subprocess
import tempfile
import time


def fixture(work):
    children = []
    for number in range(120):
        y = number * 18
        text = {42: "诛仙 动漫", 83: "诛仙 电视剧"}.get(number, f"节目 {number}")
        children.append(
            {
                "attributes": {
                    "type": "Text",
                    "text": text,
                    "id": f"title_{number}",
                    "bounds": f"[20,{y}][600,{y+17}]",
                    "clickable": "true",
                }
            }
        )
    layout = {
        "attributes": {"bounds": "[0,0][1080,2400]", "bundleName": "example.video"},
        "children": children,
    }
    (work / "layout").write_text(json.dumps(layout, ensure_ascii=False))
    hdc = work / "fixture-hdc"
    hdc.write_text(
        """#!/bin/sh
case "$1" in
  version) echo version >> "$MEASURE_DIR/calls"; echo Fixture ;;
  list) echo list >> "$MEASURE_DIR/calls"; echo 'sample USB Connected usb' ;;
  -t) [ "$2" = sample ] && [ "$3" = shell ] || exit 1
      case "$4" in
        *"uitest dumpLayout"*) echo layout >> "$MEASURE_DIR/calls"; sleep 0.04; cat "$MEASURE_DIR/layout" ;;
        *) exit 2 ;;
      esac ;;
  *) exit 2 ;;
esac
"""
    )
    hdc.chmod(0o700)
    return hdc


def check_response(scenario, result, text, base, candidate):
    data = result.get("structuredContent")
    if scenario == "no_change":
        if candidate:
            assert text == base + " unchanged"
        else:
            assert (
                data["snapshot"] == base
                and data["elements"] == []
                and data["removed"] == []
            )
        return
    if scenario == "wait_observe":
        if candidate:
            assert "ok 1/1" in text and base + " unchanged" in text
        else:
            assert data["ok"] and data["observation"]["snapshot"] == base
        return
    if candidate:
        labels = [
            json.loads(row.split(" ", 2)[2])
            for row in text.splitlines()
            if row.startswith("e") and " Text " in row
        ]
    else:
        labels = [row["text"] for row in data["elements"]]
    if scenario == "two_titles":
        assert {s for s in labels if "诛仙" in s} == {"诛仙 动漫", "诛仙 电视剧"}
    expected_count = 2 if candidate and scenario == "two_titles" else 120
    assert len(labels) == expected_count


def measure(binary, work, hdc, rounds, candidate, encoding):
    env = dict(
        os.environ,
        HM_HDC_PATH=str(hdc),
        HMOS_TARGET="sample",
        MEASURE_DIR=str(work),
        HMOS_OWNER="measure",
        HMOS_USE_HOME=str(work / "session"),
    )
    p = subprocess.Popen(
        [binary], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE
    )
    calls = work / "calls"
    sequence = 0

    def call(name, args):
        nonlocal sequence
        sequence += 1
        request = {
            "jsonrpc": "2.0",
            "id": sequence,
            "method": "tools/call",
            "params": {"name": name, "arguments": args},
        }
        start = time.perf_counter()
        p.stdin.write((json.dumps(request) + "\n").encode())
        p.stdin.flush()
        wire = p.stdout.readline()
        ms = (time.perf_counter() - start) * 1000
        result = json.loads(wire)["result"]
        assert not result["isError"], result
        return result, len(wire), ms

    try:
        first = call("hm_elements", {})[0]["structuredContent"]
        assert first["element_count"] == 120
        base = first["snapshot"]
        wait = {
            "steps": [
                {
                    "type": "wait_for",
                    "expect": {
                        "app": "example.video",
                        "label": "诛仙 动漫",
                        "exact": True,
                    },
                }
            ]
        }
        brief = {"brief": True} if candidate else {}
        scenarios = [
            ("all_labels", "hm_elements", brief),
            (
                "two_titles",
                "hm_elements",
                {"query": "诛仙", **brief} if candidate else {},
            ),
            ("no_change", "hm_elements", {"since": base, **brief}),
            ("wait_observe", "hm_run_steps", {**wait, **brief}),
        ]
        report = {}
        for scenario, name, args in scenarios:
            calls.write_text("")
            times, sizes, tokens = [], [], []
            for _ in range(rounds):
                result, size, ms = call(name, args)
                model_text = result["content"][0]["text"]
                check_response(scenario, result, model_text, base, candidate)
                times.append(ms)
                sizes.append(size)
                if encoding:
                    tokens.append(len(encoding.encode(model_text)))
            trace = calls.read_text().splitlines()
            report[scenario] = {
                "p50_ms": round(statistics.median(times), 1),
                "p95_ms": round(sorted(times)[math.ceil(rounds * 0.95) - 1], 1),
                "wire_bytes": round(statistics.median(sizes)),
                "model_text_tokens": statistics.median(tokens) if tokens else None,
                "hdc_calls_per_sample": len(trace) / rounds,
                "layout_reads_per_sample": trace.count("layout") / rounds,
            }
        return report
    finally:
        p.stdin.close()
        p.wait(timeout=10)


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("before", type=Path)
    ap.add_argument("after", type=Path)
    ap.add_argument("--rounds", type=int, default=20)
    args = ap.parse_args()
    if args.rounds < 1:
        ap.error("--rounds must be positive")
    try:
        import tiktoken
    except ImportError:
        encoding = None
    else:
        encoding = tiktoken.get_encoding("o200k_base")
    with tempfile.TemporaryDirectory(prefix="hmos-measure-") as scratch:
        work = Path(scratch)
        hdc = fixture(work)
        out = {
            k: measure(binary.resolve(), work, hdc, args.rounds, k == "after", encoding)
            for k, binary in [("before", args.before), ("after", args.after)]
        }
        print(json.dumps(out, indent=2))
