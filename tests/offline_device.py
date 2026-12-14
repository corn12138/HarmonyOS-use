#!/usr/bin/env python3
"""Exercise the built CLI and stdio MCP against a temporary, isolated HDC device."""
import base64
import json
import os
import shlex
import subprocess
import struct
import sys
import tempfile
import zlib
from pathlib import Path

APP = "com.tencent.videohm"
ROOT = Path(__file__).resolve().parents[1]


def node(kind, bounds, children=(), **attrs):
    return {"attributes": {"type": kind, "bounds": bounds, **attrs}, "children": list(children)}


def layout(state):
    page = state["page"]
    if page == "home":
        rows = [node("CustomFrameNode", "[0,100][200,200]", description="搜索框", clickable="true")]
    elif page == "search":
        rows = [node("TextInput", "[0,200][200,300]", hint="请输入片名", text=state["query"])]
    else:
        rows = [node("Button", "[0,300][200,400]", text="电视剧"),
                node("Button", "[0,400][200,500]", text="动漫")]
        if page in ("tv", "animation"):
            category = "电视剧" if page == "tv" else "动漫"
            rows.append(node("Text", "[0,500][200,600]", text=f"{state['query']}（{category}样例）"))
    return node("", "[0,0][1080,2400]", [node("root", "[0,0][1080,2400]", rows, bundleName=state["bundle"])])


def sample_png():
    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))
    header = struct.pack(">2I5B", 24, 12, 8, 2, 0, 0, 0)
    pixels = (b"\0" + bytes([42, 90, 160]) * 24) * 12
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header)
            + chunk(b"IDAT", zlib.compress(pixels)) + chunk(b"IEND", b""))


def png_size(data):
    assert data[:8] == b"\x89PNG\r\n\x1a\n"
    return struct.unpack_from(">2I", data, 16)


def fake_hdc(args):
    work = Path(os.environ["FAKE_DEVICE_DIR"])
    state_path = work / "state.json"
    state = json.loads(state_path.read_text())
    if args == ["version"]:
        print("Ver: offline")
        return
    if args == ["list", "targets", "-v"]:
        inventory = work / "target-list"
        print(inventory.read_text() if inventory.exists() else os.environ.get("FAKE_TARGETS", "unit-one USB Connected usb hdc"))
        return
    if args[:4] == ["-t", "unit-one", "file", "recv"]:
        source = work / "remote" / Path(args[4]).name
        Path(args[5]).write_bytes(source.read_bytes())
        return
    if args[:4] == ["-t", "unit-one", "install", "-r"]:
        assert Path(args[4]).read_bytes() == b"fixture"
        print("install bundle successfully.")
        return
    assert args[:3] == ["-t", "unit-one", "shell"], args
    command = args[3]
    if "uitest dumpLayout -p" in command:
        if os.environ.get("FAKE_READ_FAILURE"):
            print("[Fail] transport disconnected")
            return
        (work / "layout.json").write_text(json.dumps(layout(state), ensure_ascii=False))
        # Execute the production shell pipeline. The fake uitest writes the file and its stdout banner.
        command = command.replace("/data/local/tmp/hm_layout", shlex.quote(str(work / "layout")))
        subprocess.run(["/bin/sh", "-c", command], check=True)
        return
    fields = shlex.split(command)
    if fields[:2] == ["snapshot_display", "-f"]:
        source = os.environ.get("FAKE_NATIVE_SCREEN")
        if source:
            (work / "remote" / Path(fields[2]).name).write_bytes(Path(source).read_bytes())
        else:
            print("[Fail] snapshot_display unavailable")
        return
    if fields[:3] == ["uitest", "screenCap", "-p"]:
        image = os.environ.get("FAKE_SCREEN_IMAGE")
        (work / "remote" / Path(fields[3]).name).write_bytes(Path(image).read_bytes() if image else sample_png())
        return
    if fields[:2] == ["rm", "-f"]:
        (work / "remote" / Path(fields[2]).name).unlink(missing_ok=True)
        return
    if fields == ["bm", "dump", "-a"]:
        print(f"ID: 100:\n  {APP}\n  example.settings")
        return
    if fields[:1] in (["hilog"], ["ls"]):
        return
    if fields[:3] == ["bm", "dump", "-n"]:
        if fields[3] != APP:
            print("error: bundle not installed")
            return
        print(APP + ":")
        print(json.dumps({"name": APP, "versionName": "1.0", "versionCode": 7, "entryModuleName": "app",
                          "hapModuleInfos": [{"moduleName": "app", "mainElementName": "AppAbility"}]}))
        return

    with (work / "mutations").open("a") as log:
        print(json.dumps(fields, ensure_ascii=False), file=log)
    if os.environ.get("FAKE_SEND_FAILURE"):
        print("[Fail] transport disconnected")
        return
    if os.environ.get("FAKE_INPUT_ERROR"):
        print("Error: uiInput failed for " + fields[-1])
        return
    if fields == ["aa", "start", "-a", "AppAbility", "-b", APP]:
        if os.environ.get("FAKE_LAUNCH_FAILURE"):
            print("error: failed to start ability.")
            return
        state.update(page="home", bundle=APP)
        print("start ability successfully.")
    elif fields == ["aa", "force-stop", APP]:
        state.update(page="home", bundle="example.launcher")
        print("force stop process successfully.")
    elif fields == ["uitest", "uiInput", "keyEvent", "Home"]:
        state.update(page="home", bundle="example.launcher")
    elif fields[:3] == ["uitest", "uiInput", "click"]:
        state["page"] = {("100", "150"): "search", ("100", "350"): "tv", ("100", "450"): "animation"}[tuple(fields[3:])]
    elif fields[:3] == ["uitest", "uiInput", "inputText"]:
        assert state["page"] == "search" and fields[3:5] == ["100", "250"]
        state["query"] = "" if os.environ.get("FAKE_DROP_TEXT") else fields[5]
    elif fields == ["uitest", "uiInput", "keyEvent", "2054"]:
        assert state["query"] and state["page"] == "search"
        state["page"] = "results"
    else:
        raise AssertionError(fields)
    state_path.write_text(json.dumps(state, ensure_ascii=False))


def run(binary_dir, work):
    env = dict(os.environ, FAKE_DEVICE_DIR=str(work), HM_HDC_PATH=str(work / "hdc"),
               HMOS_USE_HOME=str(work / "sessions"), HOME=str(work), PATH=f"{work}:/usr/bin:/bin")
    for key in ("HMOS_TARGET", "HMOS_OWNER", "HMOS_USE_FLOWS_DIR", "HMOS_USE_FLOWS_REPO", "GIT_CONFIG_COUNT",
                "FAKE_READ_FAILURE", "FAKE_SEND_FAILURE", "FAKE_TARGETS", "FAKE_INPUT_ERROR",
                "FAKE_DROP_TEXT", "FAKE_LAUNCH_FAILURE", "FAKE_SCREEN_IMAGE"):
        env.pop(key, None)
    env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
    (work / "remote").mkdir()
    launcher = f"#!/bin/sh\nexec {shlex.quote(sys.executable)} {shlex.quote(str(Path(__file__).resolve()))} --hdc \"$@\"\n"
    (work / "hdc").write_text(launcher)
    (work / "uitest").write_text('#!/bin/sh\n[ "$1" = dumpLayout ] && [ "$2" = -p ] || exit 1\n'
                                  'cp "$FAKE_DEVICE_DIR/layout.json" "$3" && echo "DumpLayout saved to:$3"\n')
    for name in ("hdc", "uitest"):
        (work / name).chmod(0o700)
    (work / "state.json").write_text(json.dumps({"page": "home", "query": "", "bundle": "example.launcher"}))
    mutations = work / "mutations"
    mutations.touch()

    def cli(*args, code=0, extra=None, owner="fixture"):
        p = subprocess.run([str(binary_dir / "hmos"), "--owner", owner, "--json", *args],
                           env=env | (extra or {}), cwd=work, capture_output=True, text=True, timeout=12)
        assert p.returncode == code, (args, p.returncode, p.stdout, p.stderr)
        try:
            return json.loads(p.stdout)
        except ValueError:
            return p.stdout

    def batch(steps, **kwargs):
        return cli("act", json.dumps(steps, ensure_ascii=False), **kwargs)

    health = cli("doctor")
    assert health["ok"], health
    assert cli("apps", "--filter", "video") == [APP]
    assert cli("app-info", APP)["ability"] == "AppAbility"
    assert batch([{"type": "launch_app", "app": APP}, {"type": "wait_for", "expect": {"app": APP}}])["ok"]
    screen = cli("elements")
    assert screen["elements"][0]["description"] == "搜索框"
    empty_delta = cli("elements", "--since", screen["snapshot"])
    assert empty_delta["baseline"] == screen["snapshot"] and empty_delta["elements"] == []
    query = "诛仙"
    steps = [{"type": "tap", "snapshot": screen["snapshot"], "element": screen["elements"][0]["id"]},
             {"type": "type", "label": "请输入片名", "text": query},
             {"type": "wait_for", "expect": {"label": query, "element_kind": "TextInput", "exact": True}},
             {"type": "enter"},
             {"type": "wait_for", "expect": {"label": "电视剧", "exact": True}}]
    assert batch({"steps": steps, "settle_ms": 1000})["settled"]
    for category in ("电视剧", "动漫"):
        assert batch([{"type": "tap", "label": category},
                      {"type": "wait_for", "expect": {"label": f"{query}（{category}样例）", "exact": True}}])["ok"]
    assert len(mutations.read_text().splitlines()) == 6
    print("PASS CLI launch, accessible search, Unicode input, both category fixtures, stable and delta reads")

    before = mutations.read_bytes()
    bad = batch([{"type": "home"}, {"type": "wait_for", "expect": {"app": APP}, "timeout_ms": -3}], code=1)
    assert bad["error"] == "invalid_action"
    ambiguous = cli("elements", code=1, extra={"FAKE_TARGETS": "unit-one USB Connected usb hdc\nunit-two USB Connected usb hdc"})
    assert ambiguous["error"] == "device_ambiguous"
    denied = batch({"type": "home"}, code=2, owner="other")
    assert denied["steps"][0]["error"]["error"] == "lease_held"
    explicit = cli("--target", "unit-one", "key", "home", owner="other", code=2)
    assert explicit["steps"][0]["error"]["error"] == "lease_held"
    assert mutations.read_bytes() == before
    failed = batch([{"type": "enter"}, {"type": "home"}], code=2, extra={"FAKE_SEND_FAILURE": "1"})
    assert not failed["retry_safe"] and failed["steps"][0]["outcome"] == "unknown"
    assert len(mutations.read_text().splitlines()) == 7
    cli("lease", "release")
    print("PASS invalid batch sends nothing, ambiguous devices, owner isolation, unknown result never replayed")

    dest = work / "crop.png"
    cli("screenshot", str(dest), "--max-width", "6", "--crop", "0.5,0,0.5,1")
    assert png_size(dest.read_bytes()) == (6, 6)
    assert not list((work / "remote").iterdir())

    flow = {"version": 1, "name": "已到搜索结果", "app": APP,
            "steps": [{"kind": "wait_for", "expect": {"label": "动漫", "exact": True}}]}
    draft = work / "draft.json"
    draft.write_text(json.dumps(flow, ensure_ascii=False))
    cli("flow", "publish", str(draft), "--as", "demo/search")
    assert "dry-run" in cli("flow", "run", "demo/search", "--dry-run")
    assert cli("flow", "run", "demo/search")["ok"]
    latest = cli("flow", "report", "demo/search")
    assert latest["complete"] and latest["ok"] and latest["last_step"] == 1
    assert cli("flow", "update") == {"action": "indexed", "count": 1, "invalid": 0}

    def request(i, method, **params):
        return json.dumps({"jsonrpc": "2.0", "id": i, "method": method, "params": params})
    requests = [request(1, "initialize", protocolVersion="2025-06-18"), request(2, "tools/list")]
    for i, (name, args) in enumerate([
        ("hm_apps", {"filter": "video"}), ("hm_app_info", {}), ("hm_elements", {}),
        ("hm_elements", {"since": "s1"}), ("hm_run_steps", {"steps": [{"type": "wait_for", "expect": {"app": APP}}]}),
        ("hm_run_steps", {"steps": [{"type": "tap", "label": "不存在"}]}),
        ("hm_screenshot", {}), ("hm_screenshot", {"max_width": 6, "save": False}),
        ("hm_flow_info", {"flow": "demo/search"}), ("hm_flow_report", {"flow": "demo/search"}),
        ("hm_flow_update", {}),
    ], 3):
        requests.append(request(i, "tools/call", name=name, arguments=args))
    p = subprocess.run([str(binary_dir / "hm-mcp")], input="\n".join(requests)+"\n", cwd=work,
                       env=env, capture_output=True, text=True, check=True, timeout=18)
    replies = [json.loads(line)["result"] for line in p.stdout.splitlines()]
    assert len(replies) == len(requests)
    assert {"hm_apps","hm_elements","hm_flow_info"} <= {v["name"] for v in replies[1]["tools"]}
    assert replies[2]["structuredContent"]["apps"] == [APP]
    assert replies[3]["structuredContent"]["ability"] == "AppAbility"
    assert replies[4]["structuredContent"]["bundle"] == APP
    assert replies[5]["structuredContent"]["elements"] == []
    assert replies[6]["structuredContent"]["completed"] == 1
    assert replies[7]["isError"] and replies[7]["structuredContent"]["steps"][0]["outcome"] == "rejected"
    saved, displayed = replies[8]["content"]
    png = base64.b64decode(displayed["data"], validate=True)
    assert displayed["mimeType"] == "image/png" and png == sample_png()
    assert Path(saved["text"].split("：", 1)[1]).read_bytes() == png
    only_image, = replies[9]["content"]
    assert png_size(base64.b64decode(only_image["data"], validate=True)) == (6, 3)
    assert len(list(work.glob("hmos-*.png"))) == 1 and not list((work / "remote").iterdir())
    assert replies[10]["structuredContent"]["steps"] == 1
    assert replies[11]["structuredContent"]["run_dir"] == latest["run_dir"]
    assert replies[12]["structuredContent"]["count"] == 1
    assert len(mutations.read_text().splitlines()) == 7
    print("PASS CLI and MCP screenshots, structured reads, partial results, saved Flow and latest report")

    incomplete = Path(latest["run_dir"]).parent / "99990101-000000-000"
    incomplete.mkdir()
    (incomplete / "events.jsonl").write_text('{"event":"step_end","step":1,"ok":true}\n{"event":')
    latest = cli("flow", "report", "demo/search")
    assert not latest["complete"] and latest["ok"] is None and latest["last_step"] == 1

    source, checkout = work / "source", work / "checkout"
    source.mkdir()
    def git(*args):
        subprocess.run(["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", *args],
                       env=env, cwd=source, capture_output=True, check=True)
    git("init", "-q")
    (source / "flow.json").write_text(json.dumps(flow))
    git("add", "flow.json")
    git("commit", "-qm", "sample")
    local_repo = {"HMOS_USE_FLOWS_DIR": str(checkout), "HMOS_USE_FLOWS_REPO": str(source)}
    assert cli("flow", "update", extra=local_repo)["action"] == "cloned"
    (source / "second.json").write_text(json.dumps(flow))
    git("add", "second.json")
    git("commit", "-qm", "more flows")
    assert cli("flow", "update", extra=local_repo) == {"action": "updated", "count": 2, "invalid": 0}
    (checkout / "flow.json").write_text("local edit")
    assert cli("flow", "update", extra=local_repo, code=1)["error"] == "invalid_action"
    assert (checkout / "flow.json").read_text() == "local edit"
    print("PASS incomplete Flow reporting, local Git clone and fast-forward, preservation of local changes")

    started = cli("restart", APP)
    assert started["completed"] == 3 and started["applied_actions"] == 2
    before_restart = len(mutations.read_text().splitlines())
    partial = cli("restart", APP, code=2, extra={"FAKE_LAUNCH_FAILURE": "1"})
    assert partial["applied_actions"] == 1 and partial["stopped_at"] == 2 and not partial["retry_safe"]
    assert len(mutations.read_text().splitlines()) == before_restart + 2
    observed = batch({"type": "home"}, extra={"FAKE_READ_FAILURE": "1"})
    assert observed["applied_actions"] == 1 and observed["observation_error"]
    private = "不应进入错误报告的内容"
    typing = batch({"type": "type", "text": private}, code=2, extra={"FAKE_INPUT_ERROR": "1"})
    assert typing["steps"][0]["outcome"] == "unknown" and private not in json.dumps(typing, ensure_ascii=False)
    print("PASS partial restart, observation loss after confirmed input, redacted zero-exit uitest error")

    example = str(ROOT / "examples/tencent-video/zhuxian.json")
    assert cli("flow", "run", example)["ok"]
    current = json.loads((work / "state.json").read_text())
    assert current["query"] == query and current["page"] == "results"
    before = len(mutations.read_text().splitlines())
    blocked = cli("flow", "run", example, "--timeout-scale", "0.1", code=2, extra={"FAKE_DROP_TEXT": "1"})
    assert blocked["failed_step"] == 6 and not blocked["retry_safe"]
    sent = [json.loads(line) for line in mutations.read_text().splitlines()[before:]]
    assert [cmd[:2] for cmd in sent] == [["aa", "start"], ["uitest", "uiInput"], ["uitest", "uiInput"]]
    assert all("keyEvent" not in cmd for cmd in sent)
    print("PASS shipped Tencent search Flow verifies actual field value before submitting")

    wrapper = '#!/bin/sh\n[ "$1" = assembleHap ] || exit 1\nmkdir -p entry/build\nprintf fixture > entry/build/sample.hap\n'
    app_dir = work / "harmony-project"
    app_dir.mkdir()
    (app_dir / "hvigorw").write_text(wrapper)
    assert cli("deploy", "--project", app_dir.name, "--bundle", APP)["ok"]
    (app_dir / "hvigorw").unlink()
    (app_dir / "build-profile.json5").write_text("{}")
    (work / "hvigorw").write_text(wrapper)
    (work / "hvigorw").chmod(0o700)
    assert cli("deploy", "--project", app_dir.name, "--bundle", APP)["ok"]
    print("PASS relative project and standalone build tool through simulated install, entry and first screen")

    with (app_dir / "entry/build/other.hap").open("wb") as package:
        package.write(b"fixture")
    assert not cli("deploy","--project",app_dir.name,"--bundle",APP,code=2)["ok"]
    single = {"project":str(app_dir), "bundle":APP, "hap":"entry/build/sample.hap"}
    calls = [request(1,"tools/call",name="hm_dev_deploy",arguments=single),
             request(2,"tools/call",name="hm_elements",arguments={}),
             request(3,"tools/call",name="hm_debug_logs",arguments={"limit":10})]
    p = subprocess.run([str(binary_dir/"hm-mcp")],input="\n".join(calls)+"\n",env=env|{"HMOS_OWNER":"fixture"},
                       cwd=work,capture_output=True,text=True,timeout=18,check=True)
    deploy, elements, logs = [json.loads(line)["result"] for line in p.stdout.splitlines()]
    report = deploy["structuredContent"]
    assert report["ok"] and report["snapshot"] and report["logs"] is not None
    assert elements["structuredContent"]["bundle"] == APP and not logs["isError"]
    print("PASS AI tools deploy selected HAP, verify foreground, read elements and logs")

    before = mutations.read_bytes()
    with subprocess.Popen([str(binary_dir / "hm-mcp")], env=env, cwd=work, text=True,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as process:
        def call(i, tool, args):
            process.stdin.write(request(i, "tools/call", name=tool, arguments=args) + "\n")
            process.stdin.flush()
            return json.loads(process.stdout.readline())["result"]
        assert call(1, "hm_status", {})["structuredContent"]["target"] == "unit-one"
        (work / "target-list").write_text("unit-two USB Connected usb hdc")
        result = call(2, "hm_run_steps", {"steps": [{"type": "home"}]})
        assert result["isError"] and result["structuredContent"]["error"] == "no_device"
        process.stdin.close()
        assert process.wait(timeout=5) == 0
    assert mutations.read_bytes() == before
    (work / "target-list").unlink()
    print("PASS MCP status pins the observed phone across a USB device replacement")

    image = ROOT / "tests/fixtures/sparse-input.png"
    native = work / "native-image.jpeg"
    preview = request(1, "tools/call", name="hm_visual", arguments={}) + "\n"
    for source in [image, native]:
        visual_env = dict(env, FAKE_SCREEN_IMAGE=str(image))
        if source == native:
            visual_env["FAKE_NATIVE_SCREEN"] = str(native)
        p = subprocess.run([str(binary_dir / "hm-mcp")], input=preview, env=visual_env,
                           cwd=work, capture_output=True, text=True, timeout=10, check=True)
        result = json.loads(p.stdout)["result"]
        metadata, picture = result["content"]
        observation = json.loads(metadata["text"])
        assert not result["isError"] and observation["frame"]
        assert observation["screen"] == observation["preview"] == [460, 250]
        assert observation["device_image_bytes"] == source.stat().st_size
        assert picture["mimeType"] == "image/jpeg"
        data = base64.b64decode(picture["data"])
        assert data.startswith(b"\xff\xd8") and data.endswith(b"\xff\xd9")
        if source == image:
            native.write_bytes(data)
    assert mutations.read_bytes() == before and not list((work / "remote").iterdir())
    print("PASS MCP visual preview on native JPEG and PNG fallback, geometry, clean device storage")

    if sys.platform == "darwin":
        # 图上只有候选区显示片名，顶部输入框仍是提示语。候选词不能通过输入框的精确回读。
        image = ROOT / "tests/fixtures/sparse-input.png"
        explicit = {"query":"诛仙","exact":True,"min_confidence":0.5}
        calls = [request(1,"tools/call",name="hm_read_text",arguments={**explicit,"crop":[0,0,1,0.4]}),
                 request(2,"tools/call",name="hm_read_text",arguments={**explicit,"crop":[0,0.6,1,0.4]})]
        p = subprocess.run([str(binary_dir/"hm-mcp")],input="\n".join(calls)+"\n",
                           env=env|{"FAKE_SCREEN_IMAGE":str(image)},
                           cwd=work,capture_output=True,text=True,timeout=90,check=True)
        replies = [json.loads(row)["result"] for row in p.stdout.splitlines()]
        assert all(not r["isError"] and len(r["content"]) == 1 and r["content"][0]["type"] == "text" for r in replies)
        empty, candidate = [json.loads(r["content"][0]["text"]) for r in replies]
        assert not empty["found"] and empty["lines"] == []
        assert candidate["found"] and candidate["lines"][0]["text"] == "诛仙"
        bounds = candidate["lines"][0]["bounds"]
        assert 0 <= bounds[0] < bounds[2] <= 460 and 150 <= bounds[1] < bounds[3] <= 250
        assert not list((work / "remote").iterdir())
        print("PASS sparse UI OCR reads within the requested region, returns original screen coordinates and no image payload")


if __name__ == "__main__":
    if sys.argv[1:2] == ["--hdc"]:
        fake_hdc(sys.argv[2:])
    else:
        with tempfile.TemporaryDirectory(prefix="hmos-offline-") as directory:
            run(Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else ROOT / "target/debug", Path(directory))
