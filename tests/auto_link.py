#!/usr/bin/env python3
"""Exercise a single stdio session, two HDC paths and a simulated Wi-Fi route."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from offline_device import sample_png

ROOT = Path(__file__).resolve().parents[1]
BIN = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else ROOT / "target/release"
PHONE = "test-usb-one"
APP = "com.example.transport"
HDC = r"""
set -eu
cd "$LINK_SIM"
case "$1" in
  version) echo Ver:3.2.0f; exit;;
  list)
    if test -f wired; then echo "test-usb-one USB Connected usb hdc"; fi
    if test -f foreign; then echo "other-phone USB Connected usb hdc"; fi
    if test -f wifi; then echo "$(cat wifi) TCP Connected tcp hdc"; fi
    exit;;
  tconn)
    if test "${3:-}" = -remove; then rm -f wifi; exit; fi
    echo try >> connects
    if test -f restarting; then
        rm restarting
        echo '[Fail]Connect failed'
        exit 1
    fi
    echo "$2" > wifi
    echo 'Connect OK'
    exit;;
esac
test "$1" = -t
dest="$2"
shift 2
if test "$dest" = test-usb-one; then test -f wired; else test "$dest" = "$(cat wifi)"; fi
if test "$1" = file; then
    test "$2" = recv && test -f remote
    echo "$dest" >> frame
    cp remote "$4"
    exit
fi
if test "$1" = tmode; then
    if test "$3" = close; then rm -f wifi; fi
    echo 'Set device run mode successful.'
    exit
fi
test "$1" = shell
case "$2" in
  'ifconfig wlan0') echo 'wlan0 inet addr:192.168.33.27 Mask:255.255.255.0';;
  'umask 077 && echo '*)
    echo "$2" | awk '{print $5}' > marker
    cat marker;;
  'cat /data/local/tmp/hmos-link-'*)
    echo probe >> probes
    cat marker
    echo 'wlan0 inet addr:192.168.33.27 Mask:255.255.255.0';;
  'rm -f /data/local/tmp/hmos-link-'*) rm -f marker;;
  'snapshot_display -f /data/local/tmp/hmos-'*|'uitest screenCap -p /data/local/tmp/hmos-'*)
    echo "$dest" >> frame
    cp fixture remote;;
  'rm -f /data/local/tmp/hmos-'*)
    echo "$dest" >> frame
    rm -f remote;;
  'bm dump -n '*)
    echo "$dest" >> calls
    echo '{"name":"com.example.transport","versionName":"1.0","versionCode":1,"entryModuleName":"entry","hapModuleInfos":[{"moduleName":"entry","mainElementName":"EntryAbility"}]}' ;;
  'uitest uiInput '*)
    echo "$dest" >> sent
    echo '[Fail] transport disconnected after input'
    exit 1;;
  *) echo 'unexpected request' >&2; exit 1;;
esac
"""

def main():
    if sys.platform != "darwin":
        print("SKIP synthetic macOS Wi-Fi interface")
        return
    with tempfile.TemporaryDirectory(prefix="hm-route-") as name:
        tmp = Path(name)
        env = dict(HOME=name, LINK_SIM=name, HMOS_USE_HOME=str(tmp / "home"),
                   PATH=f"{name}:/usr/bin:/bin", HM_HDC_PATH=str(tmp / "hdc"), HMOS_OWNER="watch")
        for exe, src in {
            "hdc": HDC,
            "route": "echo 'interface: en0'",
            "networksetup": "echo 'Hardware Port: Wi-Fi'\necho 'Device: en0'",
            "ifconfig": 'echo "inet $(cat "$LINK_SIM/local") netmask 0xffffff00"',
        }.items():
            (tmp / exe).write_text("#!/bin/sh\n" + src + "\n")
            (tmp / exe).chmod(0o700)
        (tmp / "wired").touch()
        (tmp / "local").write_text("192.168.33.16")
        (tmp / "fixture").write_bytes(sample_png())

        def cli(*args, ok=True):
            p = subprocess.run([BIN / "hmos", "--json", *args], env=env, text=True,
                               capture_output=True, timeout=25)
            assert (p.returncode == 0) == ok, (p.stdout, p.stderr)
            return p.stdout if "lease" in args else json.loads(p.stdout)

        assert cli("link", "enable")["wifi_verified"]
        addr = (tmp / "wifi").read_text().strip()
        profile = tmp / "home/auto-link.json"
        assert profile.stat().st_mode & 0o077 == 0
        assert cli("link", "status")["transport"] == "usb"
        proc = subprocess.Popen([BIN / "hm-mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                env=env, text=True)
        def rpc(tool="hm_app_info", args=None):
            msg = dict(jsonrpc="2.0", id=1, method="tools/call",
                       params=dict(name=tool, arguments=args if args is not None else {"bundle": APP}))
            proc.stdin.write(json.dumps(msg) + "\n")
            proc.stdin.flush()
            return json.loads(proc.stdout.readline())["result"]

        try:
            assert not rpc()["isError"]
            (tmp / "wired").unlink()
            (tmp / "wifi").unlink()
            (tmp / "restarting").touch()
            (tmp / "foreign").touch()
            assert not rpc()["isError"]
            assert len((tmp / "connects").read_text().splitlines()) == 3
            assert cli("link", "status")["transport"] == "tcp"
            assert (tmp / "calls").read_text().splitlines() == [PHONE, addr]
            (tmp / "probes").write_text("")
            for index, (tool, params) in enumerate([("hm_visual", {}), ("hm_screenshot", {"save": False})], 1):
                result = rpc(tool, params)
                assert not result["isError"] and any(i["type"] == "image" for i in result["content"])
                assert (tmp / "probes").read_text().splitlines() == ["probe"] * index
                assert (tmp / "frame").read_text().splitlines() == [addr] * (3 * index)
                assert not (tmp / "remote").exists()
            (tmp / "local").write_text("192.168.99.7")
            (tmp / "wifi").unlink()
            assert rpc()["isError"]
            assert rpc("hm_visual", {})["isError"]
            assert len((tmp / "connects").read_text().splitlines()) == 3
            (tmp / "local").write_text("192.168.33.16")
            marker = (tmp / "marker").read_text()
            (tmp / "marker").write_text("a-different-phone\n")
            assert rpc()["isError"]
            assert rpc("hm_screenshot", {"save": False})["isError"]
            assert not (tmp / "wifi").exists()
            assert (tmp / "frame").read_text().splitlines() == [addr] * 6
            assert len((tmp / "calls").read_text().splitlines()) == 2
            (tmp / "marker").write_text(marker)
            cli("--target", addr, "--owner", "someone", "lease", "acquire")
            action = dict(steps=[dict(type="back")], observe=False)
            assert rpc("hm_run_steps", action)["isError"] and not (tmp / "sent").exists()
            cli("--target", PHONE, "--owner", "someone", "lease", "release")
            r = rpc("hm_run_steps", action)
            assert r["isError"] and r["structuredContent"]["retry_safe"] is False
            assert (tmp / "sent").read_text().splitlines() == [addr]
            (tmp / "wired").touch()
            assert not rpc()["isError"]
            assert (tmp / "calls").read_text().splitlines()[-1] == PHONE
        finally:
            proc.stdin.close()
            proc.wait(timeout=10)
        assert not cli("link", "disable")["enabled"]
        assert not profile.exists() and not (tmp / "marker").exists()
        print("PASS USB -> Wi-Fi -> USB, subnet, identity, owner isolation, no replay, cleanup")

if __name__ == "__main__":
    main()
