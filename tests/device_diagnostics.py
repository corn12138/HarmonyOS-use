#!/usr/bin/env python3
"""Focused integration tests for device diagnostics batches A, B, C, D.

Uses isolated temporary HOME/HMOS_USE_HOME, synthetic fake HDC, and localhost loopback only.
"""
import argparse
import json
import os
import shlex
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

FIXED_HILOG_A = "\n".join([
    "1799999999.999 2222 2223 E A01/MyApp: previous-release",
    "1800000000.022 2222 2223 E A01/MyApp: actual-app-error",
    "1800000000.040 3333 3334 E A01/Other: unrelated-app-failure",
    "1800000000.050 2222 2223 I A01/MyApp: errorCount=0",
    "1800000001.000 2222 2223 F A01/MyApp: outside-end",
])


def save_device_state(work, cfg):
    # A simultaneous diagnostic poll must see a whole configuration.
    stage = work / f"config-{os.getpid()}.tmp"
    stage.write_text(json.dumps(cfg, ensure_ascii=False), encoding="utf-8")
    stage.replace(work / "config.json")


def fake_hdc(args):
    work = Path(os.environ["FAKE_DIAG_DIR"])
    cfg = json.loads((work / "config.json").read_text())
    calls_path = work / "hdc_calls.jsonl"
    with calls_path.open("a", encoding="utf-8") as log:
        log.write(json.dumps(args, ensure_ascii=False) + "\n")

    if args == ["version"]:
        print("Ver: 3.1.0e")
        return
    if args == ["list", "targets", "-v"]:
        print(cfg.get("targets", "diag-one USB Connected usb hdc"))
        return

    target = "diag-one"
    if len(args) >= 3 and args[0] == "-t":
        target = args[1]
        rest = args[2:]
    else:
        rest = args

    if target != cfg.get("active_serial", "diag-one"):
        print("[Fail] device offline")
        sys.exit(1)

    if rest[:2] == ["install", "-r"]:
        if cfg.get("install_fail"):
            print("[Fail] install failed")
            sys.exit(1)
        print("install bundle successfully.")
        return

    if rest[:1] == ["fport"]:
        fports = cfg.setdefault("fports", [])
        if rest == ["fport", "ls"]:
            if not fports:
                print("[Empty]")
            else:
                for loc, rem in fports:
                    print(f"    {loc} {rem}    ")
            return
        if len(rest) == 4 and rest[1] == "rm":
            loc, rem = rest[2], rest[3]
            cfg["fports"] = [[l, r] for l, r in fports if not (l == loc and r == rem)]
            pids = cfg.setdefault("fport_pids", {})
            pid = pids.pop(f"{loc}->{rem}", None)
            if pid:
                try:
                    os.kill(pid, 15)
                except OSError:
                    pass
            save_device_state(work, cfg)
            print("Remove forward ruler success.")
            return
        if len(rest) == 3:
            loc, rem = rest[1], rest[2]
            local_port = int(loc.split(":", 1)[1])
            upstream_port = cfg.get("mock_cdp_port")
            if upstream_port and local_port != upstream_port:
                proxy_code = (
                    "import socket, sys, threading\n"
                    "lp, up = int(sys.argv[1]), int(sys.argv[2])\n"
                    "srv = socket.socket(); srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)\n"
                    "srv.bind(('127.0.0.1', lp)); srv.listen(16)\n"
                    "def pipe(a, b):\n"
                    "  try:\n"
                    "    while (d := a.recv(8192)): b.sendall(d)\n"
                    "  except OSError: pass\n"
                    "  finally:\n"
                    "    try: b.shutdown(socket.SHUT_WR)\n"
                    "    except OSError: pass\n"
                    "while True:\n"
                    "  c, _ = srv.accept()\n"
                    "  u = socket.create_connection(('127.0.0.1', up))\n"
                    "  threading.Thread(target=pipe, args=(c, u), daemon=True).start()\n"
                    "  threading.Thread(target=pipe, args=(u, c), daemon=True).start()\n"
                )
                p = subprocess.Popen(
                    [sys.executable, "-c", proxy_code, str(local_port), str(upstream_port)],
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )
                # Wait briefly until local_port accepts TCP
                import socket as _s, time as _t
                for _ in range(25):
                    try:
                        with _s.create_connection(("127.0.0.1", local_port), timeout=0.1):
                            break
                    except OSError:
                        _t.sleep(0.02)
                cfg.setdefault("fport_pids", {})[f"{loc}->{rem}"] = p.pid
            fports.append([loc, rem])
            save_device_state(work, cfg)
            print("Forwardport result:OK")
            return

    assert rest[:1] == ["shell"], rest
    cmd = rest[1]
    with (work / "shell_calls.jsonl").open("a", encoding="utf-8") as slog:
        slog.write(json.dumps(cmd, ensure_ascii=False) + "\n")

    fields = shlex.split(cmd)
    if fields[:1] == ["hilog"]:
        hcfg = cfg.get("hilog", {})
        if hcfg.get("reject_epoch") and "-v" in fields:
            print("hilog: invalid option -- v")
            sys.exit(1)
        if hcfg.get("exit_code", 0) != 0:
            print(hcfg.get("output", "[Fail] hilog permission denied"))
            sys.exit(hcfg["exit_code"])
        print(hcfg.get("output", ""), end="")
        if hcfg.get("output", "") and not hcfg["output"].endswith("\n"):
            print()
        return

    if fields[:1] == ["ls"]:
        fcfg = cfg.get("fault_ls", {})
        if fcfg.get("exit_code", 0) != 0:
            print(fcfg.get("output", "ls: /data/log/faultlog/temp: Permission denied"))
            sys.exit(fcfg["exit_code"])
        if "output" in fcfg:
            if fcfg["output"]:
                print(fcfg["output"])
            return
        files = cfg.get("fault_files", {})
        for name in files.keys():
            print(name)
        return

    if fields[:1] == ["head"]:
        remote = fields[-1]
        name = Path(remote).name
        files = cfg.get("fault_files", {})
        entry = files.get(name)
        if entry is None:
            print(f"head: cannot open '{remote}': No such file or directory")
            sys.exit(1)
        if isinstance(entry, dict):
            if entry.get("exit_code", 0) != 0:
                print(entry.get("output", "head: Permission denied"))
                sys.exit(entry["exit_code"])
            print(entry.get("content", ""), end="")
        else:
            print(entry, end="")
        return

    if fields == ["bm", "dump", "-a"]:
        print("ID: 100:\n  com.example.myapp")
        return

    if fields[:3] == ["bm", "dump", "-n"]:
        b = fields[3]
        bm_override = cfg.get("bm_info", {})
        print(b + ":")
        payload = {
            "name": b,
            "versionName": bm_override.get("versionName", "1.0.0"),
            "versionCode": bm_override.get("versionCode", 1),
            "entryModuleName": "entry",
            "hapModuleInfos": [{
                "moduleName": "entry",
                "mainElementName": "EntryAbility",
                **({"hashValue": bm_override["hashValue"]} if "hashValue" in bm_override else {}),
            }],
        }
        if "applicationInfo" in bm_override:
            payload["applicationInfo"] = bm_override["applicationInfo"]
        else:
            payload["debug"] = bm_override.get("debug", True)
        print(json.dumps(payload))
        return

    if fields[:2] == ["aa", "start"]:
        if cfg.get("start_fail"):
            print("error: failed to start ability.")
            return
        cfg["foreground_bundle"] = fields[-1]
        save_device_state(work, cfg)
        print("start ability successfully.")
        return

    if "uitest dumpLayout -p" in cmd:
        if cfg.get("read_fail_all") or (cfg.get("read_fail_after_tap") and cfg.get("tap_count", 0) > 0):
            print("[Fail] uitest dumpLayout failed")
            sys.exit(1)
        read_n = cfg.get("layout_read_count", 0) + 1
        cfg["layout_read_count"] = read_n
        sw = cfg.get("switch_bundle_after_reads")
        if sw and read_n >= sw["after"]:
            cfg["foreground_bundle"] = sw["bundle"]
            if "custom_elements" in sw:
                cfg["custom_elements"] = sw["custom_elements"]
        save_device_state(work, cfg)
        bundle = cfg.get("foreground_bundle", "com.example.myapp")
        if "custom_elements" in cfg:
            children = cfg["custom_elements"]
        elif cfg.get("app_mode") == "quantity":
            qty = cfg.get("quantity", 9)
            children = [
                {"attributes": {"type": "Text", "bounds": "[40,120][360,200]", "text": f"数量 {qty}"}, "children": []},
                {"attributes": {"type": "Button", "bounds": "[40,260][280,360]", "text": "加一", "clickable": "true"}, "children": []},
            ]
            if cfg.get("duplicate_watch_label"):
                children.append({"attributes": {"type": "Text", "bounds": "[40,380][360,440]", "text": f"数量 {qty}"}, "children": []})
            if cfg.get("unrelated_input"):
                children.append({
                    "attributes": {"type": "TextInput", "bounds": "[40,500][500,580]", "text": cfg["unrelated_input"], "hint": "备注"},
                    "children": [],
                })
            if cfg.get("foreign_window_secret"):
                children.append({
                    "attributes": {
                        "type": "Text",
                        "bounds": "[0,1600][1080,2400]",
                        "text": f"数量 {qty}",
                        "bundleName": "com.other.ime",
                    },
                    "children": [],
                })
            if cfg.get("ime_visible"):
                children.append({
                    "attributes": {
                        "type": "Text",
                        "bounds": "[0,1600][1080,2400]",
                        "text": "键盘",
                        "bundleName": "com.huawei.hmos.inputmethod",
                    },
                    "children": [],
                })
        else:
            children = [{"attributes": {"type": "Text", "bounds": "[0,100][200,200]", "text": "首页"}, "children": []}]
        sbounds = cfg.get("screen_bounds", "[0,0][1080,2400]")
        root_attrs = {"type": "root", "bounds": sbounds}
        if not cfg.get("omit_bundle_name"):
            root_attrs["bundleName"] = bundle
        tree = {
            "attributes": {"type": "", "bounds": sbounds},
            "children": [{
                "attributes": root_attrs,
                "children": children,
            }],
        }
        (work / "layout.json").write_text(json.dumps(tree, ensure_ascii=False))
        cmd = cmd.replace("/data/local/tmp/hm_layout", shlex.quote(str(work / "layout")))
        subprocess.run(["/bin/sh", "-c", cmd], check=True)
        return

    if fields == ["uitest", "uiInput", "keyEvent", "Back"] and "back_to" in cfg:
        cfg["foreground_bundle"] = cfg["back_to"]
        save_device_state(work, cfg)
        return
    if fields[:3] == ["uitest", "uiInput", "click"]:
        cfg["tap_count"] = cfg.get("tap_count", 0) + 1
        if cfg.get("app_mode") == "quantity":
            if cfg.get("buggy_concat", True):
                cfg["quantity"] = f"{cfg.get('quantity', 9)}1"
            else:
                cfg["quantity"] = int(cfg.get("quantity", 9)) + 1
        save_device_state(work, cfg)
        if cfg.get("disconnect_after_tap"):
            print("[Fail] transport disconnected after click sent")
            sys.exit(1)
        return

    if fields[:1] in (["pidof"], ["ps"], ["cat"], ["param"], ["date"]):
        key = " ".join(fields)
        resp = cfg.get("proc_probe", {}).get(key, "")
        if isinstance(resp, dict):
            if resp.get("output"):
                print(resp["output"])
            if resp.get("exit_code", 0) != 0:
                sys.exit(resp["exit_code"])
            return
        if resp:
            print(resp)
        return

    raise AssertionError(f"unexpected fake_hdc shell command: {cmd}")


class Harness:
    def __init__(self, binary_dir: Path, work: Path):
        self.binary_dir = binary_dir
        self.work = work
        self.env = {
            "PATH": f"{work}:/usr/bin:/bin",
            "HOME": str(work),
            "HMOS_USE_HOME": str(work / "hmos-home"),
            "HM_HDC_PATH": str(work / "hdc"),
            "FAKE_DIAG_DIR": str(work),
            "TZ": "Pacific/Kiritimati",  # UTC+14 fixed non-local TZ to prove host TZ independence
        }
        launcher = (
            f"#!/bin/sh\nexec {shlex.quote(sys.executable)} "
            f"{shlex.quote(str(Path(__file__).resolve()))} --hdc \"$@\"\n"
        )
        (work / "hdc").write_text(launcher, encoding="utf-8")
        (work / "uitest").write_text(
            '#!/bin/sh\n[ "$1" = dumpLayout ] && [ "$2" = -p ] || exit 1\n'
            'cp "$FAKE_DIAG_DIR/layout.json" "$3" && echo "DumpLayout saved to:$3"\n',
            encoding="utf-8",
        )
        (work / "hdc").chmod(0o700)
        (work / "uitest").chmod(0o700)
        self.set_config({})

    def set_config(self, cfg: dict):
        tmp = self.work / "config.json.tmp"
        tmp.write_text(json.dumps(cfg, ensure_ascii=False), encoding="utf-8")
        tmp.replace(self.work / "config.json")
        (self.work / "shell_calls.jsonl").write_text("", encoding="utf-8")

    def patch_config(self, fn):
        cfg = json.loads((self.work / "config.json").read_text(encoding="utf-8"))
        fn(cfg)
        tmp = self.work / "config.json.tmp"
        tmp.write_text(json.dumps(cfg, ensure_ascii=False), encoding="utf-8")
        tmp.replace(self.work / "config.json")

    def shell_calls(self):
        raw = (self.work / "shell_calls.jsonl").read_text(encoding="utf-8").splitlines()
        return [json.loads(line) for line in raw if line.strip()]

    def cli(self, *args, json_flag=True, owner="diag"):
        cmd = [str(self.binary_dir / "hmos"), "--owner", owner]
        if json_flag:
            cmd.append("--json")
        cmd.extend(args)
        return subprocess.run(cmd, env=self.env, cwd=self.work, capture_output=True, text=True, timeout=60)

    def mcp_calls(self, calls, owner="diag-mcp"):
        reqs = [json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}})]
        for idx, (name, arguments) in enumerate(calls, start=2):
            reqs.append(json.dumps({
                "jsonrpc": "2.0",
                "id": idx,
                "method": "tools/call",
                "params": {"name": name, "arguments": arguments},
            }, ensure_ascii=False))
        p = subprocess.run(
            [str(self.binary_dir / "hm-mcp")],
            input="\n".join(reqs) + "\n",
            env=self.env | {"HMOS_OWNER": owner},
            cwd=self.work,
            capture_output=True,
            text=True,
            timeout=60,
            check=True,
        )
        lines = [json.loads(line)["result"] for line in p.stdout.splitlines() if line.strip()]
        return lines[1:], p.stderr


def run_batch_a(binary_dir: Path):
    with tempfile.TemporaryDirectory(prefix="hmos-diag-a-") as tmp:
        h = Harness(binary_dir, Path(tmp))

        # --- A1: Scoped PID + [since_ms, until_ms) + unrelated old crash ---
        old_other_crash = (
            "Generated by HiviewDFX@OpenHarmony\n"
            "Timestamp:1799999000000\n"
            "Pid:3333\n"
            "Uid:20020001\n"
            "Process name:com.other.unrelated\n"
            "Reason:Signal:SIGSEGV\n"
            "#00 pc 0000000000012345 /data/storage/el1/bundle/libs/arm64/libother.so(other_secret_crash+12)\n"
        )
        h.set_config({
            "hilog": {"output": FIXED_HILOG_A},
            "fault_files": {"cppcrash-3333-1799999000000": old_other_crash},
        })
        p_json = h.cli(
            "logs", "--pid", "2222",
            "--since-ms", "1800000000000", "--until-ms", "1800000001000",
            "--limit", "2", json_flag=True,
        )
        assert p_json.returncode == 0, (p_json.returncode, p_json.stdout, p_json.stderr)
        cli_data = json.loads(p_json.stdout)

        p_txt = h.cli(
            "logs", "--pid", "2222",
            "--since-ms", "1800000000000", "--until-ms", "1800000001000",
            "--limit", "2", json_flag=False,
        )
        assert p_txt.returncode == 0, (p_txt.returncode, p_txt.stdout, p_txt.stderr)

        mcp_res, mcp_err = h.mcp_calls([(
            "hm_debug_logs",
            {"pid": 2222, "since_ms": 1800000000000, "until_ms": 1800000001000, "limit": 2},
        )])
        mcp_reply = mcp_res[0]
        assert not mcp_reply["isError"], mcp_reply
        mcp_data = mcp_reply["structuredContent"]

        assert cli_data == mcp_data, (cli_data, mcp_data)
        assert cli_data["matched_errors"] == 1, cli_data
        assert cli_data["truncated"] is False, cli_data
        assert len(cli_data["errors"]) == 1 and "actual-app-error" in cli_data["errors"][0], cli_data
        assert cli_data["fault_files"] == [] and cli_data["fault_stack"] == [], cli_data
        assert cli_data["scope"]["kind"] == "pid" and cli_data["scope"]["pid"] == 2222, cli_data
        assert cli_data["sources"]["hilog"]["state"] == "ok", cli_data
        assert cli_data["sources"]["faultlog"]["state"] == "ok", cli_data

        combined = "\n".join([
            p_json.stdout, p_json.stderr, p_txt.stdout, p_txt.stderr,
            json.dumps(mcp_reply, ensure_ascii=False), mcp_err,
        ])
        for forbidden in [
            "previous-release", "unrelated-app-failure", "errorCount=0",
            "outside-end", "cppcrash-3333", "com.other.unrelated", "other_secret_crash",
        ]:
            assert forbidden not in combined, f"leaked {forbidden} in A1 output"

        # --- A2: limit = 0, 2, 30 ---
        reports = {}
        for lim in (0, 2, 30):
            r_cli = json.loads(h.cli(
                "logs", "--pid", "2222",
                "--since-ms", "1800000000000", "--until-ms", "1800000001000",
                "--limit", str(lim),
            ).stdout)
            r_mcp, _ = h.mcp_calls([(
                "hm_debug_logs",
                {"pid": 2222, "since_ms": 1800000000000, "until_ms": 1800000001000, "limit": lim},
            )])
            assert r_cli == r_mcp[0]["structuredContent"]
            assert r_cli["matched_errors"] == 1
            reports[lim] = (r_cli, r_mcp[0]["content"][0]["text"])
        assert reports[0][0]["errors"] == [] and reports[0][0]["truncated"] is True
        assert "截断" in reports[0][1] or "truncated" in reports[0][1].lower() or "1" in reports[0][1]
        assert reports[2][0]["errors"] == reports[30][0]["errors"]
        assert reports[2][0]["truncated"] is False and reports[30][0]["truncated"] is False

        # --- A3: Only normal I line + 4 faultlog states + all-unavailable ---
        only_info = "1800000000.050 2222 2223 I A01/MyApp: errorCount=0\n"
        # 3.1 Empty fault dir -> ok
        h.set_config({"hilog": {"output": only_info}, "fault_files": {}})
        r_ok_txt = h.cli("logs", json_flag=False).stdout.strip()
        r_ok_js = json.loads(h.cli("logs", json_flag=True).stdout)
        assert r_ok_js["sources"]["hilog"]["state"] == "ok"
        assert r_ok_js["sources"]["faultlog"]["state"] == "ok"
        assert r_ok_txt == "已检查范围内未发现错误"

        # 3.2 Non-zero exit permission denied -> unavailable
        h.set_config({
            "hilog": {"output": only_info},
            "fault_ls": {"exit_code": 2, "output": "ls: /data/log/faultlog/temp: Permission denied"},
        })
        r_nz_txt = h.cli("logs", json_flag=False).stdout
        r_nz_js = json.loads(h.cli("logs", json_flag=True).stdout)
        assert r_nz_js["sources"]["hilog"]["state"] == "ok"
        assert r_nz_js["sources"]["faultlog"]["state"] == "unavailable"
        assert "干净" not in r_nz_txt and r_nz_txt.strip() != "已检查范围内未发现错误"

        # 3.3 Zero-exit permission message -> unavailable
        h.set_config({
            "hilog": {"output": only_info},
            "fault_ls": {"exit_code": 0, "output": "ls: /data/log/faultlog/temp: Permission denied"},
        })
        r_ze_txt = h.cli("logs", json_flag=False).stdout
        r_ze_js = json.loads(h.cli("logs", json_flag=True).stdout)
        assert r_ze_js["sources"]["faultlog"]["state"] == "unavailable"
        assert r_ze_js["fault_files"] == []
        assert "干净" not in r_ze_txt and r_ze_txt.strip() != "已检查范围内未发现错误"

        # 3.4 Single corrupt fault file -> partial, no leak of filename/content
        h.set_config({
            "hilog": {"output": only_info},
            "fault_files": {"cppcrash-corrupt-999": "NOT_A_VALID_HEADER_SECRET_BODY_888\n"},
        })
        r_cor_txt = h.cli("logs", json_flag=False).stdout
        r_cor_js = json.loads(h.cli("logs", json_flag=True).stdout)
        assert r_cor_js["sources"]["hilog"]["state"] == "ok"
        assert r_cor_js["sources"]["faultlog"]["state"] == "partial"
        assert r_cor_js["fault_files"] == [] and r_cor_js["fault_stack"] == []
        assert "干净" not in r_cor_txt
        assert "cppcrash-corrupt-999" not in json.dumps(r_cor_js, ensure_ascii=False)
        assert "SECRET_BODY_888" not in json.dumps(r_cor_js, ensure_ascii=False)

        # 3.5 All sources unavailable -> CLI non-zero, MCP isError=true, structured status retained
        h.set_config({
            "hilog": {"exit_code": 0, "output": "hilog: Permission denied"},
            "fault_ls": {"exit_code": 1, "output": "ls: Permission denied"},
        })
        p_all_unavail = h.cli("logs", json_flag=True)
        assert p_all_unavail.returncode != 0
        js_unavail = json.loads(p_all_unavail.stdout)
        assert js_unavail["sources"]["hilog"]["state"] == "unavailable"
        assert js_unavail["sources"]["faultlog"]["state"] == "unavailable"
        mcp_unavail, _ = h.mcp_calls([("hm_debug_logs", {})])
        assert mcp_unavail[0]["isError"] is True
        assert mcp_unavail[0]["structuredContent"]["sources"]["hilog"]["state"] == "unavailable"

        # --- A4: Legacy device scope, yearless logs, multiline, PID reuse, same-ms, invalid args, device swap, redaction ---
        # 4.1 Invalid parameters rejected BEFORE querying HDC
        h.set_config({"hilog": {"output": FIXED_HILOG_A}})
        for bad_cli in [
            ("logs", "--pid", "0"),
            ("logs", "--pid", "-2"),
            ("logs", "--since-ms", "1800000001000", "--until-ms", "1800000000000"),
            ("logs", "--since-ms", "1800000000000", "--until-ms", "1800000000000"),
        ]:
            p_bad = h.cli(*bad_cli)
            assert p_bad.returncode != 0
            assert json.loads(p_bad.stdout)["error"] == "invalid_action"
        assert h.shell_calls() == [], f"invalid CLI args touched device: {h.shell_calls()}"

        for bad_mcp in [
            {"pid": 0},
            {"pid": "2222"},
            {"since_ms": 500, "until_ms": 400},
            {"since_ms": 500, "until_ms": 500},
            {"limit": -1},
            {"unknown_field": 1},
        ]:
            res_bad, _ = h.mcp_calls([("hm_debug_logs", bad_mcp)])
            assert res_bad[0]["isError"] is True
            assert res_bad[0]["structuredContent"]["error"] == "invalid_action"
        assert h.shell_calls() == [], f"invalid MCP args touched device: {h.shell_calls()}"

        # 4.2 Unscoped legacy call -> explicitly device scope; yearless + multiline + same-ms + PID reuse + secrets
        complex_hilog = "\n".join([
            "orphan-line-without-header SECRET_ORPHAN_1",
            "12-31 23:59:59.950 2222 2223 E A01/MyApp: yearless-uncalibrated-line",
            "1800000000.100 2222 2223 E A01/MyApp: multi-header-err",
            "    at renderPage (entry/src/main/ets/pages/Index.ets:42:9)",
            "1800000000.120 3333 3334 E A01/Other: other-pid-err",
            "    at otherStack (other.ets:10:1)",
            "1800000000.200 2222 2223 E A01/MyApp: same-ms-first",
            "1800000000.200 2222 2223 E A01/MyApp: same-ms-second",
            "1800000000.300 2222 2223 E A01/Auth_token=SECRET_TAG_1: req https://api.example.invalid/pay?token=SECRET_URL_2 Authorization: Bearer SECRET_BEARER_3 Cookie: sid=SECRET_COOKIE_4 password=SECRET_PASS_5",
        ])
        reused_pid_old_crash = (
            "Timestamp:1799998000000\n"
            "Pid:2222\n"
            "Process name:com.boot.reused_pid_incarnation\n"
            "Reason:Signal:SIGABRT\n"
            "#00 pc 0001 old_reused_pid_symbol\n"
        )
        h.set_config({
            "hilog": {"output": complex_hilog},
            "fault_files": {"cppcrash-2222-1799998000000": reused_pid_old_crash},
        })
        unscoped = json.loads(h.cli("logs").stdout)
        assert unscoped["scope"]["kind"] == "device"

        scoped = json.loads(h.cli(
            "logs", "--pid", "2222",
            "--since-ms", "1800000000000", "--until-ms", "1800000001000",
        ).stdout)
        assert scoped["scope"]["kind"] == "pid"
        assert scoped["sources"]["hilog"]["state"] == "partial"
        # Expected 4 matched errors for PID 2222 in window: multi-header-err (with its continuation), same-ms-first, same-ms-second, and the redacted auth error
        assert scoped["matched_errors"] == 4, scoped
        joined_errors = "\n".join(scoped["errors"])
        assert "multi-header-err" in joined_errors and "Index.ets:42:9" in joined_errors
        assert "same-ms-first" in joined_errors and "same-ms-second" in joined_errors
        assert "yearless-uncalibrated-line" not in joined_errors
        assert "orphan-line-without-header" not in joined_errors
        assert "otherStack" not in joined_errors
        assert scoped["fault_files"] == [] and "old_reused_pid_symbol" not in json.dumps(scoped)

        full_dump = json.dumps(scoped, ensure_ascii=False) + "\n" + json.dumps(unscoped, ensure_ascii=False)
        for secret in [
            "SECRET_ORPHAN_1", "SECRET_TAG_1", "SECRET_URL_2",
            "SECRET_BEARER_3", "SECRET_COOKIE_4", "SECRET_PASS_5",
        ]:
            assert secret not in full_dump, f"secret {secret} leaked in output"

        # 4.3 Device replacement during persistent MCP session
        h.set_config({"hilog": {"output": only_info}, "targets": "diag-one USB Connected usb hdc"})
        with subprocess.Popen(
            [str(binary_dir / "hm-mcp")],
            env=h.env | {"HMOS_OWNER": "swap-mcp"},
            cwd=h.work,
            text=True,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
        ) as proc:
            proc.stdin.write(json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "hm_debug_logs", "arguments": {}}}) + "\n")
            proc.stdin.flush()
            first = json.loads(proc.stdout.readline())["result"]
            assert not first["isError"]

            h.set_config({
                "hilog": {"output": "1800000000.022 2222 2223 E A01/OtherPhone: WRONG_DEVICE_LOG"},
                "targets": "diag-two USB Connected usb hdc",
                "active_serial": "diag-two",
            })
            proc.stdin.write(json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "hm_debug_logs", "arguments": {}}}) + "\n")
            proc.stdin.flush()
            second = json.loads(proc.stdout.readline())["result"]
            assert second["isError"] is True
            assert second["structuredContent"]["error"] == "no_device"
            assert "WRONG_DEVICE_LOG" not in json.dumps(second, ensure_ascii=False)
            proc.stdin.close()
            proc.wait(timeout=5)

        # 4.4 Deploy build failure must NOT attach full-device unrelated logs
        h.set_config({"hilog": {"output": FIXED_HILOG_A}})
        broken_proj = h.work / "broken-app"
        broken_proj.mkdir()
        (broken_proj / "hvigorw").write_text("#!/bin/sh\necho 'ERROR: ArkTS compile failed'\nexit 1\n", encoding="utf-8")
        (broken_proj / "hvigorw").chmod(0o700)
        p_dep = h.cli("deploy", "--project", str(broken_proj), "--bundle", "com.example.myapp")
        assert p_dep.returncode == 2
        dep_js = json.loads(p_dep.stdout)
        assert dep_js["ok"] is False and dep_js["logs"] is None
        assert "unrelated-app-failure" not in p_dep.stdout

    print("PASS Batch A: scoped hilog/faultlog, limit=0/2/30, partial/unavailable states, PID reuse, redaction, deploy isolation")


def assert_no_marker_anywhere(marker: str, texts, directories):
    for label, text in texts:
        assert marker not in text, f"marker {marker} leaked in {label}: {text}"
    for root in directories:
        if not root.exists():
            continue
        for p in root.rglob("*"):
            if p.is_file():
                data = p.read_bytes()
                assert marker.encode("utf-8") not in data, f"marker {marker} leaked in file {p}"


def run_batch_b(binary_dir: Path):
    flow_path = str(ROOT / "docs/diagnostics/quantity.flow.json")
    case_path = str(ROOT / "docs/diagnostics/quantity.case.json")
    case_obj = json.loads(Path(case_path).read_text(encoding="utf-8"))
    bundle = "com.example.devlogquantity"
    marker = "NEVERSHARE_QA_993"

    with tempfile.TemporaryDirectory(prefix="hmos-diag-b-") as tmp:
        h = Harness(binary_dir, Path(tmp))

        # --- Dry-run & pre-flight validation (offline, zero HDC calls) ---
        p_dry = h.cli("flow", "run", flow_path, "--diagnose", case_path, "--dry-run", json_flag=False)
        assert p_dry.returncode == 0, (p_dry.returncode, p_dry.stdout, p_dry.stderr)
        assert h.shell_calls() == []

        # Reject unknown fields / conflicting bundle / bad step / screenshot conflict before touching device
        for bad_case in [
            {**case_obj, "unknown_extra": 1},
            {**case_obj, "bundle": "com.conflict.other"},
            {**case_obj, "watch": [{"step": 99, "element_kind": "Text", "label_prefix": "数量 ", "value": "integer"}]},
            {**case_obj, "watch": [{"step": 3, "element_kind": "TextInput", "label_prefix": "数量 ", "value": "integer"}]},
        ]:
            bad_file = h.work / "bad.case.json"
            bad_file.write_text(json.dumps(bad_case, ensure_ascii=False), encoding="utf-8")
            p_bad = h.cli("flow", "run", flow_path, "--diagnose", str(bad_file))
            assert p_bad.returncode != 0
            assert json.loads(p_bad.stdout)["error"] == "invalid_action"
        # Conflict: --screenshot-each with --diagnose rejected upfront
        p_sc = h.cli("flow", "run", flow_path, "--diagnose", case_path, "--screenshot-each")
        assert p_sc.returncode != 0 and json.loads(p_sc.stdout)["error"] == "invalid_action"
        assert h.shell_calls() == []

        # --- B1 & B5.1: Start at 9, buggy tap produces 91, zero error logs, unrelated TextInput NEVERSHARE_QA_993 ---
        h.set_config({
            "foreground_bundle": bundle,
            "app_mode": "quantity",
            "quantity": 9,
            "buggy_concat": True,
            "unrelated_input": marker,
            "hilog": {"output": "1800000000.010 4321 4322 I A01/Quantity: clicked\n"},
        })
        p_b1 = h.cli("flow", "run", flow_path, "--diagnose", case_path, "--timeout-scale", "0.1")
        assert p_b1.returncode == 2, (p_b1.returncode, p_b1.stdout, p_b1.stderr)
        b1_cli = json.loads(p_b1.stdout)
        assert b1_cli["ok"] is False and b1_cli["failed_step"] == 3
        assert b1_cli["applied_actions"] == 1 and b1_cli["retry_safe"] is False
        diag1 = b1_cli["diagnostics"]
        assert diag1["verdict"] == "fail" and diag1["layer"] == "ui"
        assert diag1["failed_step"] == 3 and diag1["expected"] == 10 and diag1["actual"] == 91
        assert diag1["attempted_actions"] == 1 and diag1["applied_actions"] == 1
        assert diag1["retry_safe"] is False
        cfg_after_cli = json.loads((h.work / "config.json").read_text())
        assert cfg_after_cli["tap_count"] == 1
        h.cli("lease", "release", owner="diag")

        # Reset to 9 and run identical scenario via MCP
        h.set_config({
            "foreground_bundle": bundle,
            "app_mode": "quantity",
            "quantity": 9,
            "buggy_concat": True,
            "unrelated_input": marker,
            "hilog": {"output": ""},
        })
        mcp_b1_res, mcp_b1_err = h.mcp_calls([(
            "hm_flow_run",
            {"flow": flow_path, "diagnose": case_obj, "timeout_scale": 0.1},
        )])
        mcp_b1 = mcp_b1_res[0]
        assert mcp_b1["isError"] is True
        mcp_diag1 = mcp_b1["structuredContent"]["diagnostics"]
        assert mcp_diag1["verdict"] == "fail" and mcp_diag1["expected"] == 10 and mcp_diag1["actual"] == 91
        assert mcp_diag1["attempted_actions"] == 1 and mcp_diag1["applied_actions"] == 1

        # Re-read via flow report must match
        rep_b1 = json.loads(h.cli("flow", "report", flow_path).stdout)
        assert rep_b1["complete"] is True and rep_b1["ok"] is False
        assert rep_b1["diagnostics"]["actual"] == 91 and rep_b1["diagnostics"]["expected"] == 10

        # B5 leak check across ALL outputs, stderr, run_dir, and HMOS_USE_HOME
        assert_no_marker_anywhere(
            marker,
            [
                ("cli_stdout", p_b1.stdout),
                ("cli_stderr", p_b1.stderr),
                ("mcp_reply", json.dumps(mcp_b1, ensure_ascii=False)),
                ("mcp_stderr", mcp_b1_err),
                ("flow_report", json.dumps(rep_b1, ensure_ascii=False)),
            ],
            [Path(b1_cli["run_dir"]), h.work / "hmos-home"],
        )

        # --- B2 & B5.2: Independent reset to 9, fixed build produces 10 ---
        for entry in ("cli", "mcp"):
            h.set_config({
                "foreground_bundle": bundle,
                "app_mode": "quantity",
                "quantity": 9,
                "buggy_concat": False,
                "unrelated_input": marker,
            })
            if entry == "cli":
                p_b2 = h.cli("flow", "run", flow_path, "--diagnose", case_path)
                assert p_b2.returncode == 0, (p_b2.stdout, p_b2.stderr)
                d2 = json.loads(p_b2.stdout)["diagnostics"]
                h.cli("lease", "release", owner="diag")
            else:
                res2, _ = h.mcp_calls([("hm_flow_run", {"flow": flow_path, "diagnose": case_obj})])
                assert not res2[0]["isError"], res2[0]
                d2 = res2[0]["structuredContent"]["diagnostics"]
                h.cli("lease", "release", owner="diag-mcp")
            assert d2["verdict"] == "pass" and d2["expected"] == 10 and d2["actual"] == 10
            assert d2["attempted_actions"] == 1 and d2["applied_actions"] == 1
            ev_vals = [e.get("value") for e in d2["evidence"] if e.get("source") == "layout"]
            assert ev_vals == [9, 10], d2["evidence"]

        # --- B3 & B5.3/B5.4/B5.5: Precondition 5 (zero clicks), duplicate label, lease conflict, post-tap disconnect, read loss ---
        # 1) Start at 5 -> step 1 fails, 0 clicks
        h.set_config({
            "foreground_bundle": bundle,
            "app_mode": "quantity",
            "quantity": 5,
            "unrelated_input": marker,
        })
        p_pre = h.cli("flow", "run", flow_path, "--diagnose", case_path, "--timeout-scale", "0.1")
        assert p_pre.returncode == 2
        d_pre = json.loads(p_pre.stdout)["diagnostics"]
        assert d_pre["failed_step"] == 1 and d_pre["attempted_actions"] == 0 and d_pre["applied_actions"] == 0
        assert d_pre["actual"] == 5
        assert json.loads((h.work / "config.json").read_text()).get("tap_count", 0) == 0

        # 2) Post-tap disconnect -> attempted=1, applied=0, unknown/inconclusive, zero extra taps
        h.set_config({
            "foreground_bundle": bundle,
            "app_mode": "quantity",
            "quantity": 9,
            "disconnect_after_tap": True,
            "unrelated_input": marker,
        })
        p_disc = h.cli("flow", "run", flow_path, "--diagnose", case_path, "--timeout-scale", "0.1")
        assert p_disc.returncode == 2
        js_disc = json.loads(p_disc.stdout)
        d_disc = js_disc["diagnostics"]
        assert js_disc["failed_step"] == 2 and js_disc["retry_safe"] is False
        assert d_disc["attempted_actions"] == 1 and d_disc["applied_actions"] == 0
        assert d_disc["verdict"] == "inconclusive" and d_disc["actual"] is None
        assert json.loads((h.work / "config.json").read_text())["tap_count"] == 1

        # 3) Tap succeeds, then all subsequent reads fail -> step 3 timeout, 1 click, verdict=inconclusive, actual=None
        h.set_config({
            "foreground_bundle": bundle,
            "app_mode": "quantity",
            "quantity": 9,
            "read_fail_after_tap": True,
            "unrelated_input": marker,
        })
        p_rloss = h.cli("flow", "run", flow_path, "--diagnose", case_path, "--timeout-scale", "0.1")
        assert p_rloss.returncode == 2
        d_rloss = json.loads(p_rloss.stdout)["diagnostics"]
        assert d_rloss["failed_step"] == 3 and d_rloss["attempted_actions"] == 1 and d_rloss["applied_actions"] == 1
        assert d_rloss["verdict"] == "inconclusive" and d_rloss["actual"] is None

        # 4) Duplicate watched label -> actual is None + gap ambiguous_watch_element
        h.set_config({
            "foreground_bundle": bundle,
            "app_mode": "quantity",
            "quantity": 9,
            "buggy_concat": True,
            "duplicate_watch_label": True,
            "unrelated_input": marker,
        })
        p_dup = h.cli("flow", "run", flow_path, "--diagnose", case_path, "--timeout-scale", "0.1")
        d_dup = json.loads(p_dup.stdout)["diagnostics"]
        assert d_dup["actual"] is None
        assert any("ambiguous" in g["reason"] for g in d_dup["gaps"]), d_dup["gaps"]

        # 5) Lease conflict -> 0 taps
        h.cli("lease", "release", owner="diag")
        assert h.cli("lease", "acquire", owner="other-holder", json_flag=False).returncode == 0
        h.set_config({
            "foreground_bundle": bundle,
            "app_mode": "quantity",
            "quantity": 9,
            "unrelated_input": marker,
        })
        p_lease = h.cli("flow", "run", flow_path, "--diagnose", case_path, "--timeout-scale", "0.1", owner="diag")
        assert p_lease.returncode != 0
        assert json.loads((h.work / "config.json").read_text()).get("tap_count", 0) == 0
        assert h.cli("lease", "release", owner="other-holder", json_flag=False).returncode == 0

        # --- B4: Corrupt/incomplete history never borrows previous diagnostics; install ok + start fail distinct ---
        latest_dir = Path(json.loads(h.cli("flow", "report", flow_path).stdout)["run_dir"])
        incomplete_dir = latest_dir.parent / "99991231-235959-999"
        incomplete_dir.mkdir(parents=True)
        (incomplete_dir / "events.jsonl").write_text('{"event":"flow_start","flow":"quantity.flow"}\n', encoding="utf-8")
        (incomplete_dir / "diagnostics.json").write_text("{corrupt", encoding="utf-8")
        rep_inc = json.loads(h.cli("flow", "report", flow_path).stdout)
        assert rep_inc["complete"] is False and rep_inc.get("diagnostics") is None

        # Install ok + start fail in deploy -> step install=ok, start=fail
        ok_proj = h.work / "app-start-fail"
        ok_proj.mkdir()
        (ok_proj / "hvigorw").write_text(
            "#!/bin/sh\nmkdir -p entry/build\nprintf fixture > entry/build/sample.hap\n",
            encoding="utf-8",
        )
        (ok_proj / "hvigorw").chmod(0o700)
        h.set_config({"start_fail": True})
        p_sf = h.cli("deploy", "--project", str(ok_proj), "--bundle", bundle)
        assert p_sf.returncode == 2
        sf_js = json.loads(p_sf.stdout)
        steps_map = {s["step"]: s["ok"] for s in sf_js["steps"]}
        assert steps_map.get("install") is True and steps_map.get("start") is False

        assert_no_marker_anywhere(marker, [], [h.work / "hmos-home"])

    print("PASS Batch B (including B5): native diagnose 9->91 vs 9->10, attempted/applied split, zero NEVERSHARE leaks, corrupt report isolation")


def run_batch_c(binary_dir: Path):
    from cdp_mock_server import MockArkWebServer

    web_case_path = ROOT / "docs/diagnostics/web.case.json"
    web_case = json.loads(web_case_path.read_text(encoding="utf-8"))
    bundle = web_case["bundle"]  # com.example.webdebug

    with tempfile.TemporaryDirectory(prefix="hmos-diag-c-") as tmp:
        h = Harness(binary_dir, Path(tmp))
        web_flow = h.work / "web.flow.json"
        web_flow.write_text(json.dumps({
            "version": 1,
            "name": "H5 无副作用表单校验",
            "app": bundle,
            "steps": [
                {"kind": "wait_for", "expect": {"app": bundle, "label": "表单页"}, "timeout_ms": 1200},
                {"kind": "tap", "label": "提交", "element_kind": "Button"},
                {"kind": "wait_for", "expect": {"app": bundle, "label": "校验提示"}, "timeout_ms": 800},
            ],
        }, ensure_ascii=False), encoding="utf-8")

        base_proc = {
            "cat /proc/sys/kernel/random/boot_id": "a1b2c3d4-e5f6-7890-abcd-ef1234567890",
            f"pidof {bundle}": "5500",
            "cat /proc/5500/cmdline": bundle,
            "cat /proc/5500/stat": "5500 (webdebug) S 1 5500 5500 0 -1 0 0 0 0 0 10 2 0 0 20 0 4 0 987654 1000 100 0",
            "date +%s%3N": "1800000000500",
        }
        web_elements_pass = [
            {"attributes": {"type": "Web", "bounds": "[0,120][1080,1920]"}, "children": []},
            {"attributes": {"type": "Text", "bounds": "[40,140][300,200]", "text": "表单页"}, "children": []},
            {"attributes": {"type": "Button", "bounds": "[40,1700][340,1800]", "text": "提交", "clickable": "true"}, "children": []},
            {"attributes": {"type": "Text", "bounds": "[40,220][400,280]", "text": "校验提示"}, "children": []},
        ]
        web_elements_no_prompt = web_elements_pass[:3]

        # --- C1.1: Web debugging disabled -> external UI observation still works, reason=web_debugging_disabled ---
        h.set_config({
            "foreground_bundle": bundle,
            "custom_elements": web_elements_pass,
            "proc_probe": {**base_proc, "cat /proc/net/unix": "0000: 0002 00 1000 @other_socket\n"},
        })
        p_off = h.cli("flow", "run", str(web_flow), "--diagnose", str(web_case_path))
        assert p_off.returncode == 0, (p_off.stdout, p_off.stderr)
        d_off = json.loads(p_off.stdout)["diagnostics"]
        assert d_off["verdict"] == "pass"
        assert d_off["web"]["state"] == "unavailable" and d_off["web"]["reason"] == "web_debugging_disabled"
        assert json.loads((h.work / "config.json").read_text()).get("fports", []) == []
        h.cli("lease", "release", owner="diag")

        # --- C1.2: Multi-page ambiguous target -> ambiguous_target, zero residual fports ---
        with MockArkWebServer({}) as srv:
            srv.update_scenario({
                "targets": [
                    {"id": "p1", "type": "page", "url": "https://debug.example.invalid/form?a=1", "webSocketDebuggerUrl": f"ws://127.0.0.1:{srv.port}/devtools/page/p1"},
                    {"id": "p2", "type": "page", "url": "https://debug.example.invalid/form?b=2", "webSocketDebuggerUrl": f"ws://127.0.0.1:{srv.port}/devtools/page/p2"},
                ]
            })
            h.set_config({
                "foreground_bundle": bundle,
                "custom_elements": web_elements_pass,
                "mock_cdp_port": srv.port,
                "proc_probe": {**base_proc, "cat /proc/net/unix": "0000: 0002 00 1000 @webview_devtools_remote_5500\n"},
            })
            p_amb = h.cli("flow", "run", str(web_flow), "--diagnose", str(web_case_path))
            d_amb = json.loads(p_amb.stdout)["diagnostics"]
            assert d_amb["web"]["reason"] == "ambiguous_target"
            assert json.loads((h.work / "config.json").read_text()).get("fports", []) == []
            h.cli("lease", "release", owner="diag")

        # --- C1.3: Subframe ignored + Reuse pre-existing user fport (NOT deleted on exit!) + Partial domain unsupported + Cross-origin nav pause ---
        with MockArkWebServer({}) as srv:
            user_fport = [f"tcp:{srv.port}", "localabstract:webview_devtools_remote_5500"]
            srv.update_scenario({
                "targets": [
                    {"id": "sub1", "type": "iframe", "url": "https://debug.example.invalid/form", "webSocketDebuggerUrl": f"ws://127.0.0.1:{srv.port}/devtools/page/sub1"},
                    {"id": "other1", "type": "page", "url": "https://debug.example.invalid/form/sub", "webSocketDebuggerUrl": f"ws://127.0.0.1:{srv.port}/devtools/page/other1"},
                    {"id": "main1", "type": "page", "url": "https://debug.example.invalid/form", "webSocketDebuggerUrl": f"ws://127.0.0.1:{srv.port}/devtools/page/main1"},
                ],
                "unsupported_domains": ["Network"],
                "on_Page.enable": [
                    {"method": "Page.loadingFailed", "params": {"type": "Document", "canceled": True}},
                    {"method": "Page.frameNavigated", "params": {"frame": {"id": "frame-sub", "parentId": "frame-main", "loaderId": "l-sub", "url": "https://ads.example.org/iframe?secret=SECRET_SUBFRAME"}}},
                    {"method": "Page.frameNavigated", "params": {"frame": {"id": "frame-main", "loaderId": "l-ext", "url": "https://external.example.org/out?secret=SECRET_CROSS_ORIGIN"}}},
                    {"method": "Runtime.exceptionThrown", "params": {"exceptionDetails": {"text": "Error", "url": "https://external.example.org/leak.js?secret=SECRET_AFTER_PAUSE", "lineNumber": 1, "columnNumber": 1}}},
                ],
            })
            h.set_config({
                "foreground_bundle": bundle,
                "custom_elements": web_elements_pass,
                "fports": [user_fport],
                "proc_probe": {**base_proc, "cat /proc/net/unix": "0000: 0002 00 1000 @webview_devtools_remote_5500\n"},
            })
            p_c1 = h.cli("flow", "run", str(web_flow), "--diagnose", str(web_case_path))
            d_c1 = json.loads(p_c1.stdout)["diagnostics"]
            assert d_c1["web"]["target_id"] == "main1"
            assert d_c1["web"]["paused_reason"] == "navigated_outside_allowed_origin"
            assert d_c1["web"]["exceptions"] == []
            gap_reasons = {(g["source"], g["reason"]) for g in d_c1["gaps"]}
            assert ("web.network", "domain_unsupported") in gap_reasons
            assert ("web.page", "navigation_aborted") in gap_reasons
            assert ("web.page", "navigated_outside_allowed_origin") in gap_reasons
            # Pre-existing user fport MUST still be intact!
            assert json.loads((h.work / "config.json").read_text())["fports"] == [user_fport]
            assert_no_marker_anywhere("SECRET_", [("c1", p_c1.stdout)], [Path(json.loads(p_c1.stdout)["run_dir"])])
            h.cli("lease", "release", owner="diag")

        # --- C2: 4 independent failure types: JS exception (build mismatch -> no sourcemap), net disconnect, HTTP 500, HTTP 200 vs business reject ---
        with MockArkWebServer({}) as srv:
            # 2.1 Controlled JS exception + mismatched build -> source_mapped=False
            srv.update_scenario({
                "observed_build": "web-fixture-MISMATCH",
                "on_Runtime.enable": [{
                    "method": "Runtime.exceptionThrown",
                    "params": {
                        "exceptionDetails": {
                            "text": "Uncaught TypeError: SECRET_IN_EXC_TEXT",
                            "url": "https://debug.example.invalid/static/form.bundle.js?token=SECRET_JS_QUERY",
                            "lineNumber": 88,
                            "columnNumber": 14,
                            "exception": {"className": "TypeError", "description": "TypeError: token=SECRET_DESC"},
                            "stackTrace": {"callFrames": [
                                {"functionName": "onValidateClick", "url": "https://debug.example.invalid/static/form.bundle.js", "lineNumber": 88, "columnNumber": 14},
                                {"functionName": "thirdPartyFrame", "url": "https://cdn.other.invalid/lib.js?k=SECRET_CDN", "lineNumber": 3, "columnNumber": 1},
                            ]},
                        }
                    },
                }],
            })
            h.set_config({
                "foreground_bundle": bundle,
                "custom_elements": web_elements_pass,
                "mock_cdp_port": srv.port,
                "proc_probe": {**base_proc, "cat /proc/net/unix": "0000: 0002 00 1000 @webview_devtools_remote_5500\n"},
            })
            p_js = h.cli("flow", "run", str(web_flow), "--diagnose", str(web_case_path))
            d_js = json.loads(p_js.stdout)["diagnostics"]
            assert d_js["verdict"] == "fail" and d_js["layer"] == "web.runtime"
            assert d_js["web"]["build_matched"] is False
            exc = d_js["web"]["exceptions"][0]
            assert exc["exception_kind"] == "TypeError" and exc["line"] == 88 and exc["source_mapped"] is False
            assert len(exc["frames"]) == 1 and exc["frames"][0]["function_name"] == "onValidateClick"
            assert_no_marker_anywhere("SECRET_", [("c2_js", p_js.stdout)], [Path(json.loads(p_js.stdout)["run_dir"])])
            assert json.loads((h.work / "config.json").read_text()).get("fports", []) == []
            h.cli("lease", "release", owner="diag")

        # 2.2 Request disconnect vs 2.3 HTTP 500 vs 2.4 HTTP 200 without business vs 2.5 HTTP 200 with business reject
        for mode_name, net_events, bridge_evs, exp_verdict, exp_layer, exp_cat, exp_biz in [
            (
                "disconnect",
                [
                    {"method": "Network.requestWillBeSent", "params": {"requestId": "n1", "frameId": "frame-main", "loaderId": "loader-1", "timestamp": 1.0, "request": {"method": "POST", "url": "https://debug.example.invalid/api/submit"}}},
                    {"method": "Network.loadingFailed", "params": {"requestId": "n1", "timestamp": 1.2, "errorText": "net::ERR_INTERNET_DISCONNECTED"}},
                ],
                [],
                "fail", "web.network", "network_failed", False,
            ),
            (
                "http_500",
                [
                    {"method": "Network.requestWillBeSent", "params": {"requestId": "n2", "frameId": "frame-main", "loaderId": "loader-1", "timestamp": 1.0, "request": {"method": "POST", "url": "https://debug.example.invalid/api/submit"}}},
                    {"method": "Network.responseReceived", "params": {"requestId": "n2", "frameId": "frame-main", "loaderId": "loader-1", "timestamp": 1.1, "response": {"status": 500}}},
                ],
                [],
                "fail", "web.network", "http_error", False,
            ),
            (
                "http_200_only",
                [
                    {"method": "Network.requestWillBeSent", "params": {"requestId": "n3", "frameId": "frame-main", "loaderId": "loader-1", "timestamp": 1.0, "request": {"method": "POST", "url": "https://debug.example.invalid/api/submit"}}},
                    {"method": "Network.responseReceived", "params": {"requestId": "n3", "frameId": "frame-main", "loaderId": "loader-1", "timestamp": 1.05, "response": {"status": 200}}},
                ],
                [],
                "pass", "ui", "http_ok", False,
            ),
            (
                "http_200_biz_reject",
                [
                    {"method": "Network.requestWillBeSent", "params": {"requestId": "n4", "frameId": "frame-main", "loaderId": "loader-1", "timestamp": 1.0, "request": {"method": "POST", "url": "https://debug.example.invalid/api/submit"}}},
                    {"method": "Network.responseReceived", "params": {"requestId": "n4", "frameId": "frame-main", "loaderId": "loader-1", "timestamp": 1.05, "response": {"status": 200}}},
                ],
                [{"action_id": "act-submit-1", "bridge_id": "validateForm", "ok": False, "result_code": "E_BIZ_REJECTED"}],
                "fail", "business", "http_ok", True,
            ),
        ]:
            with MockArkWebServer({"on_Network.enable": net_events, "bridge_events": bridge_evs}) as srv:
                h.set_config({
                    "foreground_bundle": bundle,
                    "custom_elements": web_elements_pass,
                    "mock_cdp_port": srv.port,
                    "proc_probe": {**base_proc, "cat /proc/net/unix": "0000: 0002 00 1000 @webview_devtools_remote_5500\n"},
                })
                p_m = h.cli("flow", "run", str(web_flow), "--diagnose", str(web_case_path))
                d_m = json.loads(p_m.stdout)["diagnostics"]
                assert d_m["verdict"] == exp_verdict and d_m["layer"] == exp_layer, (mode_name, d_m)
                req_rec = d_m["web"]["requests"][0]
                assert req_rec["category"] == exp_cat and req_rec["business_verified"] is exp_biz, (mode_name, req_rec)
                h.cli("lease", "release", owner="diag")

        # --- C3: Keyboard open button bottom=642 vs visualViewport bottom=600 -> overflow 42 CSS px + hit floating-toolbar; no hit data -> hit_mismatch None; fixed -> pass ---
        with MockArkWebServer({
            "geometry": {
                "found": True,
                "rect": {"left": 24.0, "top": 586.0, "right": 336.0, "bottom": 642.0, "width": 312.0, "height": 56.0},
                "viewport": {"offsetLeft": 0.0, "offsetTop": 0.0, "pageLeft": 0.0, "pageTop": 0.0, "width": 360.0, "height": 600.0, "scale": 1.0, "dpr": 3.0, "scrollX": 0.0, "scrollY": 0.0},
                "hit": {"tag": "div", "testId": "floating-toolbar", "id": "toolbar", "isTarget": False},
                "style": {"display": "block", "visibility": "visible", "pointerEvents": "auto", "position": "fixed", "zIndex": "10"},
            }
        }) as srv:
            h.set_config({
                "foreground_bundle": bundle,
                "custom_elements": web_elements_no_prompt,
                "mock_cdp_port": srv.port,
                "proc_probe": {**base_proc, "cat /proc/net/unix": "0000: 0002 00 1000 @webview_devtools_remote_5500\n"},
            })
            p_c3 = h.cli("flow", "run", str(web_flow), "--diagnose", str(web_case_path), "--timeout-scale", "0.1")
            assert p_c3.returncode == 2
            d_c3 = json.loads(p_c3.stdout)["diagnostics"]
            lay_c3 = d_c3["web"]["layouts"][0]
            assert lay_c3["overflow_bottom_css_px"] == 42.0
            assert lay_c3["hit_mismatch"] is True
            assert lay_c3["hit_target"]["test_id"] == "floating-toolbar"
            assert lay_c3["host_web_bounds_device_px"] == [0, 120, 1080, 1920]
            h.cli("lease", "release", owner="diag")

        # C3 no hit data -> must NOT claim occlusion (hit_mismatch is None)
        with MockArkWebServer({
            "geometry": {
                "found": True,
                "rect": {"left": 24.0, "top": 586.0, "right": 336.0, "bottom": 642.0, "width": 312.0, "height": 56.0},
                "viewport": {"offsetLeft": 0.0, "offsetTop": 0.0, "pageLeft": 0.0, "pageTop": 0.0, "width": 360.0, "height": 600.0, "scale": 1.0, "dpr": 3.0, "scrollX": 0.0, "scrollY": 0.0},
                "hit": None,
            }
        }) as srv:
            h.set_config({
                "foreground_bundle": bundle,
                "custom_elements": web_elements_no_prompt,
                "mock_cdp_port": srv.port,
                "proc_probe": {**base_proc, "cat /proc/net/unix": "0000: 0002 00 1000 @webview_devtools_remote_5500\n"},
            })
            p_c3_nohit = h.cli("flow", "run", str(web_flow), "--diagnose", str(web_case_path), "--timeout-scale", "0.1")
            lay_nohit = json.loads(p_c3_nohit.stdout)["diagnostics"]["web"]["layouts"][0]
            assert lay_nohit["overflow_bottom_css_px"] == 42.0
            assert lay_nohit.get("hit_mismatch") is None
            h.cli("lease", "release", owner="diag")

        # C3 fixed layout (bottom=556 <= 600, hit_target isTarget=True, prompt visible) -> pass
        with MockArkWebServer({
            "geometry": {
                "found": True,
                "rect": {"left": 24.0, "top": 500.0, "right": 336.0, "bottom": 556.0, "width": 312.0, "height": 56.0},
                "viewport": {"offsetLeft": 0.0, "offsetTop": 0.0, "pageLeft": 0.0, "pageTop": 0.0, "width": 360.0, "height": 600.0, "scale": 1.0, "dpr": 3.0, "scrollX": 0.0, "scrollY": 0.0},
                "hit": {"tag": "button", "testId": "validate", "id": None, "isTarget": True},
            }
        }) as srv:
            h.set_config({
                "foreground_bundle": bundle,
                "custom_elements": web_elements_pass,
                "mock_cdp_port": srv.port,
                "proc_probe": {**base_proc, "cat /proc/net/unix": "0000: 0002 00 1000 @webview_devtools_remote_5500\n"},
            })
            p_c3_fix = h.cli("flow", "run", str(web_flow), "--diagnose", str(web_case_path))
            assert p_c3_fix.returncode == 0
            d_c3_fix = json.loads(p_c3_fix.stdout)["diagnostics"]
            assert d_c3_fix["verdict"] == "pass"
            assert d_c3_fix["web"]["layouts"][0]["overflow_bottom_css_px"] == 0.0
            assert d_c3_fix["web"]["layouts"][0]["hit_mismatch"] is False
            h.cli("lease", "release", owner="diag")

        # --- C4: Two parallel same-route requests, redirect, fractional zoom, late event from old loader, secret URLs/exceptions ---
        with MockArkWebServer({
            "geometry": {
                "found": True,
                "rect": {"left": 10.5, "top": 100.25, "right": 210.5, "bottom": 150.75, "width": 200.0, "height": 50.5},
                "viewport": {"offsetLeft": 0.0, "offsetTop": 0.0, "pageLeft": 0.0, "pageTop": 0.0, "width": 288.0, "height": 480.0, "scale": 1.25, "dpr": 2.75, "scrollX": 0.0, "scrollY": 12.5},
                "hit": {"tag": "button", "testId": "validate", "id": None, "isTarget": True},
            },
            "on_Network.enable": [
                {"method": "Network.requestWillBeSent", "params": {"requestId": "par-1", "frameId": "frame-main", "loaderId": "loader-1", "timestamp": 2.0, "request": {"method": "POST", "url": "https://debug.example.invalid/api/check?token=SECRET_PAR1"}}},
                {"method": "Network.requestWillBeSent", "params": {"requestId": "par-2", "frameId": "frame-main", "loaderId": "loader-1", "timestamp": 2.01, "request": {"method": "POST", "url": "https://debug.example.invalid/api/check?token=SECRET_PAR2"}}},
                {"method": "Network.requestWillBeSent", "params": {"requestId": "redir-1", "frameId": "frame-main", "loaderId": "loader-1", "timestamp": 2.02, "request": {"method": "GET", "url": "https://debug.example.invalid/api/v1/item/98765?auth=SECRET_REDIR"}}},
                {"method": "Network.requestWillBeSent", "params": {"requestId": "redir-1", "frameId": "frame-main", "loaderId": "loader-1", "timestamp": 2.04, "redirectResponse": {"status": 302}, "request": {"method": "GET", "url": "https://debug.example.invalid/api/v2/item/98765?auth=SECRET_REDIR2"}}},
                {"method": "Network.requestWillBeSent", "params": {"requestId": "old-doc", "frameId": "frame-main", "loaderId": "loader-0-stale", "timestamp": 1.5, "request": {"method": "GET", "url": "https://debug.example.invalid/api/stale_doc"}}},
                {"method": "Network.responseReceived", "params": {"requestId": "par-1", "frameId": "frame-main", "loaderId": "loader-1", "timestamp": 2.08, "response": {"status": 200}}},
                {"method": "Network.responseReceived", "params": {"requestId": "par-2", "frameId": "frame-main", "loaderId": "loader-1", "timestamp": 2.12, "response": {"status": 200}}},
                {"method": "Network.responseReceived", "params": {"requestId": "redir-1", "frameId": "frame-main", "loaderId": "loader-1", "timestamp": 2.15, "response": {"status": 200}}},
            ],
        }) as srv:
            h.set_config({
                "foreground_bundle": bundle,
                "custom_elements": web_elements_pass,
                "mock_cdp_port": srv.port,
                "proc_probe": {**base_proc, "cat /proc/net/unix": "0000: 0002 00 1000 @webview_devtools_remote_5500\n"},
            })
            p_c4 = h.cli("flow", "run", str(web_flow), "--diagnose", str(web_case_path))
            assert p_c4.returncode == 0
            d_c4 = json.loads(p_c4.stdout)["diagnostics"]
            reqs = {r["request_id"]: r for r in d_c4["web"]["requests"]}
            assert "par-1" in reqs and "par-2" in reqs and "old-doc" not in reqs
            assert reqs["par-1"]["route"] == "/api/check" and reqs["par-2"]["route"] == "/api/check"
            assert reqs["redir-1"]["redirect_hops"] == 1 and reqs["redir-1"]["route"] == "/api/v2/item/:id"
            vv = d_c4["web"]["layouts"][0]["visual_viewport"]
            assert vv["scale"] == 1.25 and vv["dpr"] == 2.75
            assert_no_marker_anywhere("SECRET_", [("c4", p_c4.stdout)], [Path(json.loads(p_c4.stdout)["run_dir"])])
            h.cli("lease", "release", owner="diag")

    print("PASS Batch C: ArkWeb H5 loopback CDP, fport lifecycle, multi-page/cross-origin/subframe isolation, C2 4-way errors, C3 42px overflow, C4 parallel/redirect/redaction")


def poll_background_events():
    # The fake HDC starts several Python processes per sample. A busy Mac can take
    # longer than three seconds even when every command returns the expected data.
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        yield
        time.sleep(0.1)


class LiveMcp:
    def __init__(self, harness: Harness, owner="diag-live", extra_env=None):
        env = dict(harness.env, HMOS_OWNER=owner)
        if extra_env:
            env.update(extra_env)
        self.proc = subprocess.Popen(
            [str(harness.binary_dir / "hm-mcp")],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            bufsize=1,
            env=env,
            cwd=harness.work,
        )
        self._id = 0
        self.rpc("initialize", {"protocolVersion": "2025-06-18"})

    def rpc(self, method: str, params: dict):
        self._id += 1
        req = json.dumps({"jsonrpc": "2.0", "id": self._id, "method": method, "params": params}, ensure_ascii=False)
        assert self.proc.stdin is not None and self.proc.stdout is not None
        self.proc.stdin.write(req + "\n")
        self.proc.stdin.flush()
        line = self.proc.stdout.readline()
        assert line, f"hm-mcp closed stdout unexpectedly; stderr={self.proc.stderr.read() if self.proc.stderr else ''}"
        return json.loads(line)

    def call(self, name: str, arguments: dict):
        return self.rpc("tools/call", {"name": name, "arguments": arguments})["result"]

    def close_eof(self):
        if self.proc.stdin:
            self.proc.stdin.close()
        self.proc.wait(timeout=15)
        return self.proc.returncode

    def __enter__(self):
        return self

    def __exit__(self, exc_type, exc, tb):
        try:
            self.close_eof()
        except Exception:
            self.proc.kill()
            self.proc.wait()
        finally:
            self.proc.stdout.close()
            self.proc.stderr.close()


def run_batch_d(binary_dir: Path):
    import time
    from cdp_mock_server import MockArkWebServer

    qty_flow = ROOT / "docs/diagnostics/quantity.flow.json"
    qty_case = ROOT / "docs/diagnostics/quantity.case.json"
    web_case_path = ROOT / "docs/diagnostics/web.case.json"
    web_case = json.loads(web_case_path.read_text(encoding="utf-8"))
    qty_bundle = "com.example.devlogquantity"
    web_bundle = web_case["bundle"]

    with tempfile.TemporaryDirectory(prefix="hmos-diag-d-") as tmp:
        h = Harness(binary_dir, Path(tmp))

        # --- D1: Incremental cursor semantics, non-consuming re-read, empty read no-advance, pagination truncation, active conflict, flood >512 eviction ---
        base_proc = {
            "cat /proc/sys/kernel/random/boot_id": "d1000000-1111-2222-3333-444444444444",
            f"pidof {qty_bundle}": "4100",
            "cat /proc/4100/cmdline": qty_bundle,
            "cat /proc/4100/stat": "4100 (qty) S 1 4100 4100 0 -1 0 0 0 0 0 10 2 0 0 20 0 4 0 12345 1000 100 0",
            "date +%s%3N": "1800001000500",
        }
        initial_hilog = (
            "1800001000.501  4100  4101 E C03900/TagA: err one token=SECRET_D1_A\n"
            "1800001000.502  4100  4101 E C03900/TagB: err two\n"
            "1800001000.503  4100  4101 F C03900/TagC: err three\n"
        )
        h.set_config({
            "app_mode": "quantity",
            "foreground_bundle": qty_bundle,
            "quantity": 9,
            "buggy_concat": False,
            "proc_probe": base_proc,
            "hilog": {"output": initial_hilog},
        })

        with LiveMcp(h, owner="live-d1") as mcp:
            tools_res = mcp.rpc("tools/list", {})["result"]["tools"]
            assert any(t["name"] == "hm_diagnose" for t in tools_res), "hm_diagnose missing from tools/list"

            started = mcp.call("hm_diagnose", {
                "op": "start",
                "diagnose": {"version": 1, "bundle": qty_bundle, "fixture": "counter-start-9"},
            })
            assert not started["isError"], started
            sdata = started["structuredContent"]
            run_id = sdata["run_id"]
            assert sdata["active"] is True and sdata["capture_mode"] == "live_poll"

            # Advance device clock past 1800001000503 so [since, until) includes all 3 events even when RTT=0ms
            h.patch_config(lambda c: c["proc_probe"].__setitem__("date +%s%3N", "1800001000600"))

            # Active session conflict rejected
            conflict = mcp.call("hm_diagnose", {
                "op": "start",
                "diagnose": {"version": 1, "bundle": qty_bundle},
            })
            assert conflict["isError"] is True

            # Wait until background poll collects the 3 initial events
            r1 = None
            for _ in poll_background_events():
                res = mcp.call("hm_diagnose", {"op": "read", "run_id": run_id, "after_seq": 0, "limit": 20})
                assert not res["isError"], res
                if len(res["structuredContent"]["events"]) >= 3:
                    r1 = res["structuredContent"]
                    break
            assert r1 is not None and len(r1["events"]) == 3, r1
            assert r1["next_seq"] == 3 and r1["has_more"] is False and r1["dropped"] == 0
            assert r1["manual_actions"] is None

            # Re-read with original cursor 0 returns exact same 3 events without consuming or mutating
            calls_before = len([c for c in h.shell_calls() if "uiInput" in c])
            r1_again = mcp.call("hm_diagnose", {"op": "read", "run_id": run_id, "after_seq": 0, "limit": 20})["structuredContent"]
            assert r1_again["events"] == r1["events"] and r1_again["next_seq"] == 3
            assert len([c for c in h.shell_calls() if "uiInput" in c]) == calls_before

            # Follow-up read from next_seq=3 returns 0 events and does NOT advance cursor
            r_empty = mcp.call("hm_diagnose", {"op": "read", "run_id": run_id, "after_seq": 3, "limit": 20})["structuredContent"]
            assert r_empty["events"] == [] and r_empty["next_seq"] == 3

            # Emit 1 new event -> returns only 1 event (seq=4)
            def _add_fourth(c):
                c["proc_probe"]["date +%s%3N"] = "1800001000800"
                c["hilog"]["output"] = initial_hilog + "1800001000.700  4100  4101 E C03900/TagD: fourth err\n"
            h.patch_config(_add_fourth)

            r_inc = None
            for _ in poll_background_events():
                res = mcp.call("hm_diagnose", {"op": "read", "run_id": run_id, "after_seq": 3, "limit": 20})["structuredContent"]
                if len(res["events"]) >= 1:
                    r_inc = res
                    break
            assert r_inc is not None and len(r_inc["events"]) == 1 and r_inc["next_seq"] == 4
            assert r_inc["events"][0]["seq"] == 4

            # Pagination truncation: limit=2 advances next_seq only to 2 with has_more=True
            p1 = mcp.call("hm_diagnose", {"op": "read", "run_id": run_id, "after_seq": 0, "limit": 2})["structuredContent"]
            assert len(p1["events"]) == 2 and p1["next_seq"] == 2 and p1["has_more"] is True
            p2 = mcp.call("hm_diagnose", {"op": "read", "run_id": run_id, "after_seq": p1["next_seq"], "limit": 20})["structuredContent"]
            assert [e["seq"] for e in p2["events"]] == [3, 4] and p2["has_more"] is False

            # Same-session hm_run_steps correlation + security checks (unknown run_id, arbitrary path rejected, evidence_seq lookup)
            step_res = mcp.call("hm_run_steps", {"steps": [{"type": "tap", "label": "加一", "element_kind": "Button"}]})
            assert not step_res["isError"], step_res
            r_act = mcp.call("hm_diagnose", {"op": "read", "run_id": run_id, "after_seq": 4, "limit": 20})["structuredContent"]
            assert any(e["source"] == "action" and e["action"] == "tap" for e in r_act["events"])

            assert mcp.call("hm_diagnose", {"op": "read", "run_id": "r-nonexistent", "after_seq": 0})["isError"] is True
            assert mcp.call("hm_diagnose", {"op": "read", "run_id": run_id, "path": "/etc/passwd"})["isError"] is True
            by_seq = mcp.call("hm_diagnose", {"op": "read", "run_id": run_id, "evidence_seq": 1})
            assert not by_seq["isError"] and by_seq["structuredContent"]["found"] is True

            # Flood > 512 events: bounded memory, explicit dropped & expired_range, retains first_deviation_seq
            flood_lines = "".join(
                f"1800001001.{i:03d}  4100  4101 E C03900/Flood{i}: flood event {i}\n"
                for i in range(1, 560)
            )
            def _add_flood(c):
                c["proc_probe"]["date +%s%3N"] = "1800001002000"
                c["hilog"]["output"] = initial_hilog + flood_lines
            h.patch_config(_add_flood)

            r_flood = None
            for _ in poll_background_events():
                res = mcp.call("hm_diagnose", {"op": "read", "run_id": run_id, "after_seq": 2, "limit": 10})["structuredContent"]
                if res["dropped"] > 0:
                    r_flood = res
                    break
            assert r_flood is not None and r_flood["dropped"] > 0 and "expired_range" in r_flood
            assert r_flood["first_deviation_seq"] == 1
            retained = mcp.call("hm_diagnose", {"op": "read", "run_id": run_id, "evidence_seq": 1})["structuredContent"]
            assert retained["found"] is True
            assert_no_marker_anywhere("SECRET_", [("d1", json.dumps(r1))], [h.work / "hmos-home"])

            # Stop and idempotent repeat stop
            st1 = mcp.call("hm_diagnose", {"op": "stop", "run_id": run_id})["structuredContent"]
            assert st1["stopped"] is True and st1["already_stopped"] is False and st1["active"] is False
            st2 = mcp.call("hm_diagnose", {"op": "stop", "run_id": run_id})["structuredContent"]
            assert st2["stopped"] is True and st2["already_stopped"] is True

        h.cli("lease", "release", owner="live-d1")

        # Cross-owner / separate MCP process cannot read previous session's run_id
        cross, _ = h.mcp_calls([("hm_diagnose", {"op": "read", "run_id": run_id, "after_seq": 0})], owner="other-mcp")
        assert cross[0]["isError"] is True

        # --- D2: Collection starts before fault, clock rollback, process replacement (no PID splicing), disconnect, hm_release & EOF fport cleanup ---
        # Also verify explicit degradation when only snapshot channel is available
        h.set_config({"app_mode": "quantity", "foreground_bundle": qty_bundle, "quantity": 9})
        with LiveMcp(h, owner="live-deg") as deg_mcp:
            deg = deg_mcp.call("hm_diagnose", {"op": "start", "diagnose": {"version": 1, "bundle": qty_bundle}})["structuredContent"]
            assert deg["capture_mode"] == "snapshot_degraded"
            deg_mcp.call("hm_diagnose", {"op": "stop", "run_id": deg["run_id"]})

        with MockArkWebServer({}) as srv:
            web_proc = {
                "cat /proc/sys/kernel/random/boot_id": "d2000000-1111-2222-3333-444444444444",
                f"pidof {web_bundle}": "5500",
                "cat /proc/5500/cmdline": web_bundle,
                "cat /proc/5500/stat": "5500 (web) S 1 5500 5500 0 -1 0 0 0 0 0 10 2 0 0 20 0 4 0 55555 1000 100 0",
                "date +%s%3N": "1800002000500",
                "cat /proc/net/unix": "0000: 0002 00 1000 @webview_devtools_remote_5500\n",
            }
            h.set_config({
                "foreground_bundle": web_bundle,
                "mock_cdp_port": srv.port,
                "proc_probe": web_proc,
                "hilog": {"output": ""},
            })
            with LiveMcp(h, owner="live-d2") as mcp:
                st = mcp.call("hm_diagnose", {"op": "start", "diagnose": web_case})["structuredContent"]
                rid2 = st["run_id"]
                assert st["sources"]["web"]["state"] == "ok"
                # Collection already active BEFORE fault -> 0 events initially
                pre = mcp.call("hm_diagnose", {"op": "read", "run_id": rid2, "after_seq": 0})["structuredContent"]
                assert pre["events"] == []

                # Inject live JS fault over WebSocket AFTER collection started
                srv.push_ws_event("Runtime.exceptionThrown", {
                    "exceptionDetails": {
                        "text": "Uncaught Error: SECRET_LIVE_WS",
                        "url": "https://debug.example.invalid/app.js?tok=SECRET_LIVE_URL",
                        "lineNumber": 42,
                        "columnNumber": 7,
                        "exception": {"className": "RangeError"},
                    }
                })
                got_exc = None
                for _ in poll_background_events():
                    r = mcp.call("hm_diagnose", {"op": "read", "run_id": rid2, "after_seq": 0})["structuredContent"]
                    if any(e["source"] == "web.runtime" for e in r["events"]):
                        got_exc = r
                        break
                assert got_exc is not None
                assert_no_marker_anywhere("SECRET_", [("d2_ws", json.dumps(got_exc))], [])

                # Device clock rollback -> gap clock_went_backwards & candidate=True
                def _rollback(c):
                    c["proc_probe"]["date +%s%3N"] = "1800001900000"  # 100s backwards
                    c["hilog"]["output"] = "1800001900.000  5500  5501 E C03900/ClockBack: rollback err\n"
                h.patch_config(_rollback)

                got_back = None
                for _ in poll_background_events():
                    r = mcp.call("hm_diagnose", {"op": "read", "run_id": rid2, "after_seq": 0})["structuredContent"]
                    if any(g["reason"] == "clock_went_backwards" for g in r["gaps"]):
                        got_back = r
                        break
                assert got_back is not None
                hilog_evs = [e for e in got_back["events"] if e["source"] == "hilog"]
                assert hilog_evs and hilog_evs[-1].get("candidate") is True

                # Process restarts under new PID 6600 -> must end session without splicing PID 6600 logs and clean up fport
                def _restart_pid(c):
                    c["proc_probe"][f"pidof {web_bundle}"] = "6600"
                    c["proc_probe"]["cat /proc/6600/cmdline"] = web_bundle
                    c["proc_probe"]["cat /proc/6600/stat"] = "6600 (web) S 1 6600 6600 0 -1 0 0 0 0 0 10 2 0 0 20 0 4 0 99999 1000 100 0"
                    c["hilog"]["output"] += "1800002000.900  6600  6601 E C03900/NewProc: must not splice\n"
                h.patch_config(_restart_pid)

                ended = None
                for _ in poll_background_events():
                    r = mcp.call("hm_diagnose", {"op": "read", "run_id": rid2, "after_seq": 0})["structuredContent"]
                    if r["active"] is False:
                        ended = r
                        break
                assert ended is not None and ended["stop_reason"] == "process_instance_ended"
                assert not any(e.get("detail", {}).get("pid") == 6600 for e in ended["events"])
                assert json.loads((h.work / "config.json").read_text()).get("fports", []) == []

            # Disconnect test + EOF fport cleanup test
            h.set_config({
                "foreground_bundle": web_bundle,
                "mock_cdp_port": srv.port,
                "proc_probe": {
                    **web_proc,
                    f"pidof {web_bundle}": "5500",
                },
            })
            with LiveMcp(h, owner="live-disc") as mcp:
                rid_disc = mcp.call("hm_diagnose", {"op": "start", "diagnose": web_case})["structuredContent"]["run_id"]
                assert len(json.loads((h.work / "config.json").read_text()).get("fports", [])) == 1
                def _disconnect(c):
                    c["targets"] = "diag-one USB Offline usb"
                    c["active_serial"] = "disconnected-now"
                h.patch_config(_disconnect)
                disc_r = None
                for _ in poll_background_events():
                    r = mcp.call("hm_diagnose", {"op": "read", "run_id": rid_disc, "after_seq": 0})["structuredContent"]
                    if not r["active"]:
                        disc_r = r
                        break
                assert disc_r is not None and disc_r["stop_reason"] == "device_disconnected"

            # Reconnect & verify hm_release and EOF on active session both clean up fport automatically
            h.set_config({
                "foreground_bundle": web_bundle,
                "mock_cdp_port": srv.port,
                "proc_probe": web_proc,
            })
            with LiveMcp(h, owner="live-rel") as rel_mcp:
                rel_mcp.call("hm_diagnose", {"op": "start", "diagnose": web_case})
                assert len(json.loads((h.work / "config.json").read_text()).get("fports", [])) == 1
                rel_mcp.call("hm_release", {})
                assert json.loads((h.work / "config.json").read_text()).get("fports", []) == []

            h.set_config({
                "foreground_bundle": web_bundle,
                "mock_cdp_port": srv.port,
                "proc_probe": web_proc,
            })
            eof_mcp = LiveMcp(h, owner="live-eof")
            eof_mcp.call("hm_diagnose", {"op": "start", "diagnose": web_case})
            assert len(json.loads((h.work / "config.json").read_text()).get("fports", [])) == 1
            rc = eof_mcp.close_eof()
            assert rc == 0
            assert json.loads((h.work / "config.json").read_text()).get("fports", []) == []

        # --- D3: Read-only same-condition retest comparison using B1 (buggy 9->91) and B2 (fixed 9->10) ---
        d3_proc = {
            "cat /proc/sys/kernel/random/boot_id": "d3000000-1111-2222-3333-444444444444",
            f"pidof {qty_bundle}": "7100",
            "cat /proc/7100/cmdline": qty_bundle,
            "cat /proc/7100/stat": "7100 (qty) S 1 7100 7100 0 -1 0 0 0 0 0 10 2 0 0 20 0 4 0 77777 1000 100 0",
            "date +%s%3N": "1800003000500",
            "param get const.product.software.version": "HarmonyOS-NEXT-5.0.1",
            "param get persist.sys.font_scale_for_user0": "1.0",
        }
        # B1: buggy build (hashValue = hap-buggy-1, 9 -> 91)
        h.set_config({
            "app_mode": "quantity",
            "foreground_bundle": qty_bundle,
            "quantity": 9,
            "buggy_concat": True,
            "bm_info": {"versionName": "1.0.0", "versionCode": 1, "hashValue": "hap-buggy-1"},
            "proc_probe": d3_proc,
        })
        p_b1 = h.cli("flow", "run", str(qty_flow), "--diagnose", str(qty_case), "--timeout-scale", "0.1")
        assert p_b1.returncode == 2
        b1_dir = Path(json.loads(p_b1.stdout)["run_dir"])
        b1_run = b1_dir.name
        h.cli("lease", "release", owner="diag")
        time.sleep(1.1)  # ensure distinct UTC timestamp run_id directory

        # B2: fixed build (hashValue = hap-fixed-2, 9 -> 10), identical device/OS/viewport/initial_value/flow
        h.set_config({
            "app_mode": "quantity",
            "foreground_bundle": qty_bundle,
            "quantity": 9,
            "buggy_concat": False,
            "bm_info": {"versionName": "1.0.1", "versionCode": 2, "hashValue": "hap-fixed-2"},
            "proc_probe": d3_proc,
        })
        p_b2 = h.cli("flow", "run", str(qty_flow), "--diagnose", str(qty_case))
        assert p_b2.returncode == 0
        b2_dir = Path(json.loads(p_b2.stdout)["run_dir"])
        b2_run = b2_dir.name
        h.cli("lease", "release", owner="diag")

        # Compare B2 against B1 via CLI & MCP (must be strictly read-only: zero HDC shell calls!)
        (h.work / "shell_calls.jsonl").write_text("", encoding="utf-8")
        p_cmp = h.cli("flow", "report", str(qty_flow), "--run", b2_run, "--compare-to", b1_run)
        assert p_cmp.returncode == 0, (p_cmp.stdout, p_cmp.stderr)
        assert h.shell_calls() == [], f"compare_to must be read-only, saw {h.shell_calls()}"
        cmp_json = json.loads(p_cmp.stdout)["comparison"]
        assert cmp_json["verdict"] == "local_case_passed", cmp_json
        assert "本机该用例通过" in cmp_json["summary"]
        assert cmp_json["control_device_gap"] == "missing_control_device"
        assert cmp_json["environment_changes"] == []
        assert any(c["dimension"] == "build_source" for c in cmp_json["expected_build_changes"])

        mcp_cmp, _ = h.mcp_calls([("hm_flow_report", {"flow": str(qty_flow), "run": b2_run, "compare_to": b1_run})])
        assert not mcp_cmp[0]["isError"]
        assert mcp_cmp[0]["structuredContent"]["comparison"]["verdict"] == "local_case_passed"

        # Perturbations -> incomparable (initial_value, system_version, orientation, keyboard_visible, flow_digest)
        # and missing hashValue -> insufficient_evidence
        def clone_patched_run(name_suffix: str, patch_fn) -> str:
            new_name = f"20990101T0000{name_suffix}Z"
            dst = b2_dir.parent / new_name
            dst.mkdir()
            (dst / "events.jsonl").write_text((b2_dir / "events.jsonl").read_text(encoding="utf-8"), encoding="utf-8")
            diag_data = json.loads((b2_dir / "diagnostics.json").read_text(encoding="utf-8"))
            diag_data["run_id"] = new_name
            patch_fn(diag_data)
            (dst / "diagnostics.json").write_text(json.dumps(diag_data, ensure_ascii=False), encoding="utf-8")
            return new_name

        for idx, (dim, mutator) in enumerate([
            ("initial_value", lambda d: d["env"].__setitem__("initial_value", 8)),
            ("system_version", lambda d: d["env"].__setitem__("system_version", "HarmonyOS-NEXT-5.0.2")),
            ("orientation", lambda d: d["env"].__setitem__("orientation", "landscape")),
            ("keyboard_visible", lambda d: d["env"].__setitem__("keyboard_visible", True)),
            ("flow_digest", lambda d: d["env"].__setitem__("flow_digest", "fnv1a64:0000000000000000")),
        ], start=10):
            rname = clone_patched_run(str(idx), mutator)
            res = json.loads(h.cli("flow", "report", str(qty_flow), "--run", rname, "--compare-to", b1_run).stdout)["comparison"]
            assert res["verdict"] == "incomparable", (dim, res)
            assert any(c["dimension"] == dim for c in res["environment_changes"]), (dim, res)

        r_nobuild = clone_patched_run("99", lambda d: d["env"].__setitem__("build_source", None))
        res_nb = json.loads(h.cli("flow", "report", str(qty_flow), "--run", r_nobuild, "--compare-to", b1_run).stdout)["comparison"]
        assert res_nb["verdict"] == "insufficient_evidence" and "build_source" in res_nb["unknown_dimensions"]

        # Reject path traversal, symlinks, and incomplete runs
        assert h.cli("flow", "report", str(qty_flow), "--run", b2_run, "--compare-to", "../escape").returncode != 0
        sym_dir = b2_dir.parent / "20990101T000088Z"
        sym_dir.symlink_to(b2_dir)
        assert h.cli("flow", "report", str(qty_flow), "--run", "20990101T000088Z", "--compare-to", b1_run).returncode != 0
        inc_dir = b2_dir.parent / "20990101T000077Z"
        inc_dir.mkdir()
        (inc_dir / "events.jsonl").write_text('{"event":"flow_start","flow":"quantity"}\n', encoding="utf-8")
        (inc_dir / "diagnostics.json").write_text((b2_dir / "diagnostics.json").read_text(encoding="utf-8"), encoding="utf-8")
        assert h.cli("flow", "report", str(qty_flow), "--run", "20990101T000077Z", "--compare-to", b1_run).returncode != 0

    print("PASS Batch D: hm_diagnose live incremental cursor, flood budget, clock rollback, PID isolation, EOF fport cleanup, and read-only compare_to")


def run_batch_audit(binary_dir: Path):
    """Real-device 2026-12-16 audit regressions: cross-app isolation (flow & live), boot_id candidate mode, spaced system_version, nested applicationInfo."""
    import time

    counter = "com.example.counter"
    other_app = "com.example.other"
    other_elements = [
        {"attributes": {"type": "Text", "bounds": "[40,120][400,200]", "text": "对照页面"}, "children": []},
        {"attributes": {"type": "Button", "bounds": "[40,260][280,360]", "text": "加一", "clickable": "true"}, "children": []},
    ]
    counter_elements = [
        {"attributes": {"type": "Text", "bounds": "[40,120][400,200]", "text": "计数页面"}, "children": []},
        {"attributes": {"type": "Text", "bounds": "[40,200][360,260]", "text": "数量 9"}, "children": []},
        {"attributes": {"type": "Button", "bounds": "[40,260][280,360]", "text": "加一", "clickable": "true"}, "children": []},
    ]

    with tempfile.TemporaryDirectory(prefix="hmos-diag-audit-") as tmp:
        h = Harness(binary_dir, Path(tmp))

        # --- 1. Exact 3 cross-app control cases from 2026-12-16 real-device audit ---
        f_omit = h.work / "different-window.flow.json"
        f_omit.write_text(json.dumps({
            "version": 1,
            "name": "different-window",
            "app": counter,
            "risk": "read_only",
            "steps": [{"kind": "wait_for", "expect": {"label": "对照页面", "exact": True}, "timeout_ms": 400}],
        }, ensure_ascii=False), encoding="utf-8")

        f_explicit_counter = h.work / "cross-control-target.flow.json"
        f_explicit_counter.write_text(json.dumps({
            "version": 1,
            "name": "cross-control-target",
            "app": counter,
            "risk": "read_only",
            "steps": [{"kind": "wait_for", "expect": {"app": counter, "label": "对照页面", "exact": True}, "timeout_ms": 400}],
        }, ensure_ascii=False), encoding="utf-8")

        f_actual_wg = h.work / "cross-control-actual.flow.json"
        f_actual_wg.write_text(json.dumps({
            "version": 1,
            "name": "cross-control-actual",
            "app": other_app,
            "risk": "read_only",
            "steps": [{"kind": "wait_for", "expect": {"app": other_app, "label": "对照页面", "exact": True}, "timeout_ms": 400}],
        }, ensure_ascii=False), encoding="utf-8")

        h.set_config({"foreground_bundle": other_app, "custom_elements": other_elements})
        # 1a: cross-flow (expect.app omitted, fg=other app, target=counter) -> MUST reject / inconclusive + target_window_mismatch!
        r_cross, _ = h.mcp_calls([("hm_flow_run", {
            "flow": str(f_omit),
            "diagnose": {"version": 1, "bundle": counter, "fixture": "different-window"},
        })], owner="audit-1a")
        assert r_cross[0]["isError"] is True, r_cross[0]
        sc_cross = r_cross[0]["structuredContent"]
        assert sc_cross["ok"] is False and sc_cross["diagnostics"]["verdict"] == "inconclusive", sc_cross
        assert any(g["source"] == "window" and g["reason"] == "target_window_mismatch" for g in sc_cross["diagnostics"]["gaps"]), sc_cross["diagnostics"]["gaps"]
        assert sc_cross["attempted_actions"] == 0 and sc_cross["applied_actions"] == 0

        # 1b: cross-control-target (expect.app=counter, fg=other app) -> rejected / inconclusive
        r_ctrl_t, _ = h.mcp_calls([("hm_flow_run", {
            "flow": str(f_explicit_counter),
            "diagnose": {"version": 1, "bundle": counter, "fixture": "cross-control-target"},
        })], owner="audit-1b")
        assert r_ctrl_t[0]["isError"] is True
        assert r_ctrl_t[0]["structuredContent"]["diagnostics"]["verdict"] == "inconclusive"

        # 1c: cross-control-actual (target=other app, fg=other app) -> ok=true, pass
        r_ctrl_a, _ = h.mcp_calls([("hm_flow_run", {
            "flow": str(f_actual_wg),
            "diagnose": {"version": 1, "bundle": other_app, "fixture": "cross-control-actual"},
        })], owner="audit-1c")
        assert r_ctrl_a[0]["isError"] is False
        assert r_ctrl_a[0]["structuredContent"]["diagnostics"]["verdict"] == "pass"

        # --- 2. Unknown window (omit_bundle_name) -> zero clicks, inconclusive + window_bundle_unverified ---
        f_tap = h.work / "tap-counter.flow.json"
        f_tap.write_text(json.dumps({
            "version": 1,
            "name": "tap-counter",
            "app": counter,
            "steps": [
                {"kind": "wait_for", "expect": {"label": "数量 9"}, "timeout_ms": 400},
                {"kind": "tap", "label": "加一", "element_kind": "Button"},
            ],
        }, ensure_ascii=False), encoding="utf-8")
        h.set_config({"foreground_bundle": counter, "omit_bundle_name": True, "custom_elements": counter_elements})
        r_unk, _ = h.mcp_calls([("hm_flow_run", {
            "flow": str(f_tap),
            "diagnose": {"version": 1, "bundle": counter},
        })], owner="audit-unk")
        assert r_unk[0]["isError"] is True
        d_unk = r_unk[0]["structuredContent"]["diagnostics"]
        assert d_unk["verdict"] == "inconclusive"
        assert any(g["source"] == "window" and g["reason"] == "window_bundle_unverified" for g in d_unk["gaps"]), d_unk["gaps"]
        assert json.loads((h.work / "config.json").read_text()).get("tap_count", 0) == 0

        # --- 3. Mid-flow app switch to other app with identical "加一" button -> ZERO clicks on other app! ---
        # Read 1 = RunCollector::start baseline (counter), Read 2 = step 1 wait_for (counter), Read 3 = step 2 tap pre-check (switches to other app!)
        h.set_config({
            "foreground_bundle": counter,
            "custom_elements": counter_elements,
            "switch_bundle_after_reads": {"after": 3, "bundle": other_app, "custom_elements": other_elements},
        })
        r_sw, _ = h.mcp_calls([("hm_flow_run", {
            "flow": str(f_tap),
            "diagnose": {"version": 1, "bundle": counter},
        })], owner="audit-sw")
        assert r_sw[0]["isError"] is True, r_sw[0]
        sc_sw = r_sw[0]["structuredContent"]
        assert sc_sw["failed_step"] == 2 and sc_sw["attempted_actions"] == 0 and sc_sw["applied_actions"] == 0, sc_sw
        assert json.loads((h.work / "config.json").read_text()).get("tap_count", 0) == 0
        assert sc_sw["diagnostics"]["verdict"] == "inconclusive"
        assert any(g["source"] == "window" and g["reason"] == "target_window_mismatch" for g in sc_sw["diagnostics"]["gaps"])

        # --- 4. First step launches target from other app, then wait_for + tap succeeds ---
        f_launch = h.work / "launch-counter.flow.json"
        f_launch.write_text(json.dumps({
            "version": 1,
            "name": "launch-counter",
            "app": counter,
            "steps": [
                {"kind": "launch_app", "app": counter},
                {"kind": "wait_for", "expect": {"label": "计数页面"}, "timeout_ms": 800},
                {"kind": "tap", "label": "加一", "element_kind": "Button"},
            ],
        }, ensure_ascii=False), encoding="utf-8")
        # Initially other app is foreground; launch switches foreground_bundle to counter; elements contain 计数页面 + 加一 after launch
        h.set_config({
            "foreground_bundle": other_app,
            "custom_elements": counter_elements,
        })
        r_launch, _ = h.mcp_calls([("hm_flow_run", {
            "flow": str(f_launch),
            "diagnose": {"version": 1, "bundle": counter},
        })], owner="audit-launch")
        assert r_launch[0]["isError"] is False, r_launch[0]
        assert r_launch[0]["structuredContent"]["diagnostics"]["verdict"] == "pass"

        # --- 5. Live session cross-app isolation (cross_live) + return to target ---
        h.set_config({"foreground_bundle": other_app, "custom_elements": other_elements})
        with LiveMcp(h, owner="audit-live") as mcp:
            st = mcp.call("hm_diagnose", {"op": "start", "diagnose": {"version": 1, "bundle": counter}})["structuredContent"]
            rid = st["run_id"]
            assert st["window_matched"] is False
            # Run hm_run_steps on other app in the SAME MCP session
            w_step = mcp.call("hm_run_steps", {"steps": [{"type": "wait_for", "expect": {"app": other_app, "label": "对照页面", "exact": True}, "timeout_ms": 500}]})
            assert not w_step["isError"], w_step
            rd = mcp.call("hm_diagnose", {"op": "read", "run_id": rid, "after_seq": 0})["structuredContent"]
            assert rd["events"] == [], f"other app action must NOT leak into counter live session: {rd}"
            assert any(g["source"] == "window" and g["reason"] == "target_window_mismatch" for g in rd["gaps"]), rd["gaps"]

            # Switch foreground back to target counter -> actions now accepted with window_bundle recorded
            cfg = json.loads((h.work / "config.json").read_text())
            cfg["foreground_bundle"] = counter
            cfg["custom_elements"] = counter_elements
            save_device_state(h.work, cfg)
            t_step = mcp.call("hm_run_steps", {"steps": [{"type": "wait_for", "expect": {"app": counter, "label": "计数页面", "exact": True}, "timeout_ms": 500}]})
            assert not t_step["isError"], t_step
            rd2 = mcp.call("hm_diagnose", {"op": "read", "run_id": rid, "after_seq": 0})["structuredContent"]
            assert len(rd2["events"]) == 1 and rd2["events"][0]["action"] == "wait_for"
            assert rd2["events"][0]["detail"]["window_bundle"] == counter
            mcp.call("hm_diagnose", {"op": "stop", "run_id": rid})

        # --- 6. boot_id unreadable (DEL-AL10) -> candidate-only scoped PID hilog (never device-wide), spaced system_version, nested applicationInfo.debug=false ---
        proc_no_boot = {
            "cat /proc/sys/kernel/random/boot_id": {"exit_code": 1, "output": "cat: /proc/sys/kernel/random/boot_id: Permission denied"},
            f"pidof {counter}": "8200",
            "cat /proc/8200/cmdline": counter,
            "cat /proc/8200/stat": "8200 (counter) S 1 8200 8200 0 -1 0 0 0 0 0 10 2 0 0 20 0 4 0 33333 1000 100 0",
            "date +%s%3N": "1800005000500",
            "param get const.product.software.version": "OpenHarmony-7.0.0.130 (SP1)",
            "param get persist.sys.font_scale_for_user0": "1.15",
        }
        h.set_config({
            "foreground_bundle": counter,
            "custom_elements": counter_elements,
            "proc_probe": proc_no_boot,
            "bm_info": {
                "versionName": "1.2.0",
                "versionCode": 12,
                "applicationInfo": {"debug": False, "appProvisionType": "release"},
            },
            "hilog": {"output": "1800005000.501  8200  8201 E C03900/RosterErr: candidate error\n"},
        })
        f_check = h.work / "check-counter.flow.json"
        f_check.write_text(json.dumps({
            "version": 1,
            "name": "check-counter",
            "app": counter,
            "steps": [{"kind": "wait_for", "expect": {"label": "计数页面"}, "timeout_ms": 500}],
        }, ensure_ascii=False), encoding="utf-8")
        r_nb, _ = h.mcp_calls([("hm_flow_run", {
            "flow": str(f_check),
            "diagnose": {
                "version": 1,
                "bundle": counter,
                "web": {"origin": "https://debug.example.invalid", "path": "/form"},
            },
        })], owner="audit-nb")
        d_nb = r_nb[0]["structuredContent"]["diagnostics"]
        assert d_nb["env"]["system_version"] == "OpenHarmony-7.0.0.130 (SP1)", d_nb["env"]
        assert d_nb["env"]["font_scale"] == "1.15", d_nb["env"]
        assert d_nb["web"]["reason"] == "host_not_debug_build", d_nb["web"]
        assert any(g["reason"] == "boot_id_unreadable_candidate_only" for g in d_nb["gaps"]), d_nb["gaps"]
        # Scoped hilog -P 8200 collected as candidate=True (never device-wide)
        hilog_evs = [e for e in d_nb["evidence"] if e["source"] == "hilog"]
        assert len(hilog_evs) == 1 and hilog_evs[0].get("candidate") is True, hilog_evs
        assert not any(c.startswith("hilog ") and "-P " not in c for c in h.shell_calls()), h.shell_calls()

        # Live session with unreadable boot_id -> live_candidate_poll (not unverified_paused) with candidate=True, still stops on PID change
        h.set_config({
            "foreground_bundle": counter,
            "custom_elements": counter_elements,
            "proc_probe": proc_no_boot,
            "hilog": {"output": "1800005000.501  8200  8201 E C03900/LiveCand: cand live err\n"},
        })
        with LiveMcp(h, owner="audit-live-cand") as mcp:
            st = mcp.call("hm_diagnose", {"op": "start", "diagnose": {"version": 1, "bundle": counter}})["structuredContent"]
            rid_c = st["run_id"]
            assert st["capture_mode"] == "live_candidate_poll", st
            cfg = json.loads((h.work / "config.json").read_text())
            cfg["proc_probe"]["date +%s%3N"] = "1800005000600"
            save_device_state(h.work, cfg)
            got = None
            for _ in poll_background_events():
                r = mcp.call("hm_diagnose", {"op": "read", "run_id": rid_c, "after_seq": 0})["structuredContent"]
                if any(e["source"] == "hilog" for e in r["events"]):
                    got = r
                    break
            assert got is not None and any(e.get("candidate") is True for e in got["events"]), got
            assert any(g["reason"] == "boot_id_unreadable_candidate_only" for g in got["gaps"]), got["gaps"]
            mcp.call("hm_diagnose", {"op": "stop", "run_id": rid_c})

    print("PASS Batch Audit (2026-12-16): cross-app flow & live isolation, zero wrong-app clicks, boot_id candidate mode, spaced system_version, nested applicationInfo")


def main():
    if sys.argv[1:2] == ["--hdc"]:
        fake_hdc(sys.argv[2:])
        return
    parser = argparse.ArgumentParser()
    parser.add_argument("binary_dir", nargs="?", default=str(ROOT / "target/release"))
    parser.add_argument("--batch", choices=["A", "B", "C", "D", "audit", "all"], default="all")
    args = parser.parse_args()
    binary_dir = Path(args.binary_dir).resolve()
    if args.batch in ("A", "all"):
        run_batch_a(binary_dir)
    if args.batch in ("B", "all"):
        run_batch_b(binary_dir)
    if args.batch in ("C", "all"):
        run_batch_c(binary_dir)
    if args.batch in ("D", "all"):
        run_batch_d(binary_dir)
    if args.batch in ("audit", "all"):
        run_batch_audit(binary_dir)


if __name__ == "__main__":
    main()
