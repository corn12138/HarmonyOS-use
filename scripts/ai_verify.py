#!/usr/bin/env python3
"""Run one reviewed diagnostic Flow or assess two local reports without replaying inputs."""
import argparse
import json
import os
import subprocess
import sys


def assess(report):
    """An accepted UI action, a passing case and a verified repair require different evidence."""
    if report.get("persisted") is False or report.get("verdict") not in ("pass", "fail"):
        return "need_evidence"
    web = report.get("web")
    if web and (web.get("state") != "ok" or web.get("build_matched") is False):
        return "need_evidence"
    if report.get("verdict") == "fail":
        return "inspect_issue" if report.get("first_issue_seq") else "need_evidence"
    if (report.get("ok") is not True or report.get("readback") is not True
            or report.get("expected") != report.get("actual")
            or report.get("attempted") != report.get("applied")):
        return "need_evidence"
    comparison = report.get("comparison")
    if comparison is None:
        return "case_passed"
    if (comparison.get("verdict") == "local_case_passed" and comparison.get("baseline") == "fail"
            and comparison.get("changed") == [] and comparison.get("unknown") == []
            and comparison.get("build_changed") is True and report.get("build_known") is True
            and not report.get("gaps")):
        return "local_fix_verified"
    return "unverified_change"


def evaluate(args):
    base = [args.hmos, "--owner", args.owner, "--json", "flow"]

    def invoke(*params):
        result = subprocess.run([*base, *params, "--brief"], text=True, capture_output=True)
        data = json.loads(result.stdout)
        if not isinstance(data, dict) or not data.get("run_id"):
            raise ValueError("no diagnostic run")
        if result.returncode != 0 and (params[0] != "run" or result.returncode != 2 or data.get("ok") is not False):
            raise ValueError("unverified process result")
        return data

    def history(run, *extra):
        report = invoke("report", args.flow, "--run", run, *extra)
        if report["run_id"] != run:
            raise ValueError("wrong run")
        return report

    if args.baseline:
        history(args.baseline)
    if args.run:
        current = history(args.run)
    else:
        current = invoke("run", args.flow, "--diagnose", args.diagnose)
    if args.baseline:
        try:
            compared = history(current["run_id"], "--compare-to", args.baseline)
            if not compared.get("comparison") or current != {k: v for k, v in compared.items() if k != "comparison"}:
                raise ValueError("report mismatch")
            current = compared
        except (OSError, ValueError):
            return {"decision": "need_evidence", "reason": "comparison_unavailable", "report": current}
    return {"decision": assess(current), "report": current}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("flow")
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--diagnose", help="执行一次已审核的 Flow，传入诊断 JSON 文件路径")
    source.add_argument("--run", help="仅读取本地运行编号")
    parser.add_argument("--baseline", help="基线运行编号")
    parser.add_argument("--owner", default=os.environ.get("HMOS_OWNER", "cli"))
    parser.add_argument("--hmos", default="hmos")
    try:
        result = evaluate(parser.parse_args())
    except (ValueError, OSError, KeyboardInterrupt):
        result = {"decision": "need_evidence", "reason": "no_verified_report", "retry_safe": False}
    print(json.dumps(result, separators=(",", ":"), ensure_ascii=False))
    sys.exit(0 if result["decision"] in ("case_passed", "local_fix_verified") else 2)


if __name__ == "__main__":
    main()
