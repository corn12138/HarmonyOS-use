"""Verify client registration and use each configured stdio command in isolation."""
import json
import os
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path


def check(binaries, work):
    exe = ".exe" if os.name == "nt" else ""
    cli = binaries / ("hmos" + exe)
    env = dict(os.environ, HOME=str(work), USERPROFILE=str(work), CODEX_HOME=str(work / "codex"),
               DSH_HOME=str(work / "dsh"), HMOS_USE_HOME=str(work / "state"),
               HM_HDC_PATH=str(work / "disabled-hdc"), CLAUDE_CONFIG_DIR=str(work / "claude-code"))
    env.pop("HMOS_TARGET", None)

    def setup(client, *argv, ok=True):
        p = subprocess.run([str(cli), "setup", client, *map(str,argv)], env=env, cwd=work,
                           capture_output=True, encoding="utf-8", timeout=10)
        assert (p.returncode == 0) == ok, (client, p.stdout, p.stderr)
        return p.stdout

    def handshake(server):
        assert Path(server).samefile(binaries / ("hm-mcp" + exe))
        requests = [{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}},
                    {"jsonrpc":"2.0","method":"notifications/initialized"},
                    {"jsonrpc":"2.0","id":2,"method":"tools/list"},
                    {"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"hm_capabilities","arguments":{}}}]
        requests.extend([
            {"jsonrpc":"2.0","id":4,"method":"resources/list","params":{}},
            {"jsonrpc":"2.0","id":5,"method":"resources/templates/list","params":{}},
        ])
        p = subprocess.run([server], cwd=work, env=env, input="".join(json.dumps(i)+"\n" for i in requests),
                           capture_output=True,encoding="utf-8",timeout=8,check=True)
        replies = [json.loads(row) for row in p.stdout.splitlines()]
        assert [r["id"] for r in replies] == [1,2,3,4,5]
        hello, tools, caps, resources, templates = [r["result"] for r in replies]
        resource, = resources["resources"]
        assert "resources" in hello["capabilities"]
        assert resource["mimeType"] == "text/html;profile=mcp-app"
        assert resource["uri"].startswith("ui://harmonyos-use/screen-")
        registry = {t["name"]: t for t in tools["tools"]}
        for name in ("hm_status", "hm_screen"):
            assert registry[name]["_meta"]["ui"]["resourceUri"] == resource["uri"]
        assert registry["hm_screen_frame"]["_meta"]["ui"] == {"visibility":["app"]}
        assert templates == {"resourceTemplates": []}
        assert "tools" in hello["capabilities"] and not caps.get("isError",False)
        schemas = {tool["name"]: tool["inputSchema"] for tool in tools["tools"]}
        assert {"hm_elements", "hm_debug_logs", "hm_dev_deploy", "hm_diagnose", "hm_mirror"} <= schemas.keys()
        assert schemas["hm_diagnose"]["properties"]["manual_stop"]["type"] == "boolean"
        assert set(schemas["hm_mirror"]["properties"]["op"]["enum"]) == {"status", "reset-stats", "stop"}
        assert "brief" in schemas["hm_flow_report"]["properties"]

    codex = work / "codex/config.toml"
    codex.parent.mkdir()
    codex.write_text('# keep comment\n[mcp_servers.other]\ncommand = "another"\n',encoding="utf-8")
    setup("codex")
    data = tomllib.loads(codex.read_text(encoding="utf-8"))
    assert data["mcp_servers"]["other"]["command"] == "another" and "# keep comment" in codex.read_text()
    handshake(data["mcp_servers"]["harmonyos"]["command"])
    saved = codex.read_bytes()
    setup("codex")
    assert saved == codex.read_bytes()
    generic = json.loads(setup("generic"))["mcpServers"]["harmonyos"]
    handshake(generic["command"])
    for client in ["claude-code","claude-desktop","antigravity"]:
        dest = work / (client + ".json")
        dest.write_text('{"mcpServers":{"other":{"command":"other"}},"theme":"dark"}')
        setup(client,"--config",dest)
        result = json.loads(dest.read_text())
        assert result["theme"] == "dark" and result["mcpServers"]["other"] == {"command":"other"}
        handshake(result["mcpServers"]["harmonyos"]["command"])
        before = dest.read_bytes()
        setup(client,"--config",dest)
        assert before == dest.read_bytes()
        dest.write_text('{"mcpServers":{"harmonyos":{"command":"someone-else"}}}')
        before = dest.read_bytes()
        setup(client,"--config",dest,ok=False)
        assert before == dest.read_bytes()

    patch = work / "dsh/cordis.patch.yml"
    patch.parent.mkdir()
    original = '# other plugin\n- id: previous\n  config: {enabled: true}\n'
    patch.write_text(original,encoding="utf-8")
    setup("deepseek-harness")
    combined = patch.read_text(encoding="utf-8")
    assert combined.startswith(original)
    row = json.loads(combined.splitlines()[-1][2:])["insert"][0]
    assert row["name"] == "@deepseek-ai/dsh-mcp-client" and row["config"]["transport"] == "stdio"
    handshake(row["config"]["command"])
    setup("deepseek-harness")
    assert patch.read_text(encoding="utf-8") == combined
    print("PASS Codex, Claude Code/Desktop, Antigravity and DeepSeek Harness configuration; actual MCP handshakes")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="hmos-clients-") as d:
        check(Path(sys.argv[1]).resolve(), Path(d))
