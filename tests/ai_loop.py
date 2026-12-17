"""Exercise diagnosed automation against the two real cross-window regressions."""
import json
from pathlib import Path
import sys
import tempfile
import subprocess
import time
import unittest

from device_diagnostics import Harness, LiveMcp

BIN = Path(sys.argv.pop(1) if len(sys.argv) > 1 else 'target/release').resolve()
APP = "com.example.counter"
OTHER = "com.example.other"
CASE = {"version": 1, "bundle": APP}


class LoopTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.h = Harness(BIN, Path(tmp.name))
        self.h.set_config({"foreground_bundle": APP, "app_mode": "quantity"})
        self.flow = self.h.work / "case.json"

    def write(self, steps):
        self.flow.write_text(json.dumps({"version": 1, "name": "case", "app": APP,
                                         "risk": "navigation", "steps": steps}))
        return {"flow": str(self.flow), "diagnose": CASE}

    def test_other_launch_rejected_before_device_io(self):
        req = self.write([{"kind": "launch_app", "app": OTHER, "ability": "EntryAbility"}])
        res = self.h.mcp_calls([("hm_flow_run", req)])[0][0]
        self.assertTrue(res["isError"])
        self.assertEqual(res["structuredContent"]["error"], "invalid_action")
        case = self.h.work / "diagnose.json"
        case.write_text(json.dumps(CASE))
        reply = self.h.cli("flow", "run", str(self.flow), "--diagnose", str(case))
        self.assertEqual(json.loads(reply.stdout)["error"], "invalid_action")
        self.assertEqual(self.h.shell_calls(), [])

    def test_manual_stop_skips_idle_reaping(self):
        with LiveMcp(self.h, extra_env={"HMOS_DIAG_IDLE_MS": "100"}) as m:
            start = {"op": "start", "diagnose": CASE}
            self.assertTrue(m.call("hm_diagnose", {**start, "manual_stop": "false"})["isError"])
            result = m.call("hm_diagnose", {**start, "manual_stop": True})["structuredContent"]
            self.assertIsNone(result["idle_timeout_ms"])
            rid = result["run_id"]
            time.sleep(1)
            self.assertTrue(m.call("hm_diagnose", {"op": "read", "run_id": rid})["structuredContent"]["active"])
            stopped = m.call("hm_diagnose", {"op": "stop", "run_id": rid})["structuredContent"]
            self.assertTrue(stopped["stopped"])
            self.assertFalse(stopped["active"])
            self.assertEqual(m.call("hm_diagnose", start)["structuredContent"]["idle_timeout_ms"], 100)

    def test_mixed(self):
        for observe in (True, False):
            with self.subTest(observe=observe), LiveMcp(self.h) as m:
                self.h.set_config({"foreground_bundle": OTHER, "back_to": APP})
                rid = m.call("hm_diagnose", {"op": "start", "diagnose": CASE})["structuredContent"]["run_id"]
                steps = [{"type": "wait_for", "expect": {"app": OTHER}}, {"type": "back"},
                         {"type": "wait_for", "expect": {"app": APP}}]
                run = m.call("hm_run_steps", {"steps": steps, "observe": observe})
                self.assertFalse(run["isError"], run)
                args = {"op": "read", "run_id": rid}
                result = m.call("hm_diagnose", args)["structuredContent"]
                actions = [e for e in result["events"] if e["source"] == "action"]
                self.assertEqual([e["action"] for e in actions], ["wait_for"], result)
                self.assertEqual(actions[0]["step"], 3)
                self.assertNotIn(OTHER, json.dumps(actions))
                page = m.call("hm_diagnose", {**args, "brief": True})["structuredContent"]
                self.assertEqual(page["events"][0]["action"], "wait_for")
                self.assertNotIn("detail", page["events"][0])
                self.assertEqual(page["events"][0]["seq"], actions[0]["seq"])
                same = m.call("hm_diagnose", {**args, "brief": True, "after_seq": page["next_seq"],
                                               "wait_ms": 50})["structuredContent"]
                self.assertEqual(same["events"], [])
                self.assertTrue(m.call("hm_diagnose", {**args, "wait_ms": 10001})["isError"])
                full = m.call("hm_diagnose", {**args, "evidence_seq": actions[0]["seq"]})["structuredContent"]
                self.assertEqual(full["event"], actions[0])
                m.call("hm_diagnose", {"op": "stop", "run_id": rid})

    def test_unverified_launch(self):
        req = self.write([{"kind": "launch_app", "app": APP, "ability": "EntryAbility"},
                          {"kind": "pause", "ms": 10}])
        result = self.h.mcp_calls([("hm_flow_run", {**req, "brief": True})])[0][0]
        self.assertTrue(result["isError"], result)
        d = result["structuredContent"]
        self.assertEqual(d["verdict"], "inconclusive")
        self.assertFalse(d["retry_safe"])
        self.assertIn("launch_readback_missing", d["gaps"])

    def verify(self, *args):
        tool = Path(__file__).resolve().parents[1] / "scripts/ai_verify.py"
        res = subprocess.run([sys.executable, str(tool), "--hmos", str(BIN / "hmos"), *args],
                             env=self.h.env, capture_output=True, text=True, timeout=60)
        self.assertEqual(res.stderr, "")
        return res.returncode, json.loads(res.stdout)

    def test_agent_runs_once(self):
        self.write([{"kind": "wait_for", "expect": {"app": APP, "label": "数量 9"}}])
        case = self.h.work / "diag.json"
        case.write_text(json.dumps(CASE))
        rc, missing = self.verify(str(self.flow), "--diagnose", str(case), "--baseline", "missing")
        self.assertEqual((rc, missing["decision"]), (2, "need_evidence"))
        self.assertEqual(self.h.shell_calls(), [])
        rc, passed = self.verify(str(self.flow), "--diagnose", str(case))
        self.assertEqual((rc, passed["decision"]), (0, "case_passed"))

    def test_demo_failure_and_retest(self):
        sample = Path(__file__).resolve().parents[1] / "examples/mirror"
        flow = str(sample / "quantity.flow.json")
        case = json.loads((sample / "quantity.case.json").read_text())
        baseline = None
        for faulty, expected in [(True, 91), (False, 10)]:
            self.h.set_config({"foreground_bundle": case["bundle"], "app_mode": "quantity",
                               "quantity": 9, "buggy_concat": faulty, "unrelated_input": "NEVERSHARE"})
            req = {"flow": flow, "diagnose": case, "brief": True, "timeout_scale": 0.25}
            res = self.h.mcp_calls([("hm_flow_run", req)])[0][0]
            self.assertNotIn("NEVERSHARE", json.dumps(res))
            self.assertEqual(res["isError"], faulty)
            data = res["structuredContent"]
            self.assertEqual((data["expected"], data["actual"]), (10, expected))
            self.assertEqual((data["attempted"], data["applied"]), (1, 1))
            self.assertTrue(data["readback"])
            self.assertFalse(data["retry_safe"])
            ref = {"flow": flow, "run": data["run_id"]}
            if faulty:
                baseline = data["run_id"]
                evidence = {**ref, "evidence_seq": data["first_issue_seq"]}
                item = self.h.mcp_calls([("hm_flow_report", evidence)])[0][0]
                self.assertEqual(item["structuredContent"]["event"]["value"], 91)
                calls = self.h.shell_calls()
                rc, result = self.verify(flow, "--run", baseline)
                self.assertEqual((rc, result["decision"]), (2, "inspect_issue"))
                self.assertEqual(calls, self.h.shell_calls())
            else:
                compare = {**ref, "brief": True, "compare_to": baseline}
                report = self.h.mcp_calls([("hm_flow_report", compare)])[0][0]["structuredContent"]
                self.assertEqual(report["comparison"]["baseline"], "fail")
                self.assertFalse(report["comparison"]["build_changed"])
                calls = self.h.shell_calls()
                rc, result = self.verify(flow, "--run", data["run_id"], "--baseline", baseline)
                self.assertEqual((rc, result["decision"]), (2, "unverified_change"))
                self.assertEqual(calls, self.h.shell_calls())

    def test_brief_flow_and_history(self):
        req = self.write([{"kind": "wait_for", "expect": {"app": APP, "label": "数量 9"}}])
        result = self.h.mcp_calls([("hm_flow_run", {**req, "brief": True})])[0][0]
        self.assertFalse(result["isError"], result)
        d = result["structuredContent"]
        self.assertEqual(d["verdict"], "pass")
        self.assertNotIn("run_dir", d)
        self.assertLessEqual(len(result["content"][0]["text"].encode()), 2048)
        ref = {"flow": str(self.flow), "run": d["run_id"]}
        seq = d["last_read_seq"]
        res = self.h.mcp_calls([("hm_flow_report", {**ref, "brief": True}),
                                ("hm_flow_report", {**ref, "evidence_seq": seq}),
                                ("hm_flow_report", {**ref, "evidence_seq": 999}),
                                ("hm_flow_report", {"flow": str(self.flow), "evidence_seq": seq})])[0]
        self.assertEqual(res[0]["structuredContent"], d)
        self.assertTrue(d["readback"])
        self.assertEqual(res[1]["structuredContent"]["event"]["source"], "layout")
        self.assertTrue(res[2]["isError"] and res[3]["isError"])
        cli = self.h.cli("flow", "report", str(self.flow), "--run", d["run_id"], "--brief")
        self.assertEqual(json.loads(cli.stdout), res[0]["structuredContent"])
        case = self.h.work / "diag.json"
        case.write_text(json.dumps(CASE))
        cli = self.h.cli("flow", "run", str(self.flow), "--brief", "--diagnose", str(case))
        self.assertTrue(json.loads(cli.stdout)["ok"])
        self.assertEqual(cli.stderr, "")


if __name__ == "__main__":
    unittest.main()
