"""Optional browser exercise: python3 -B tests/screen_view.py target/debug (Playwright + Chromium)."""
from pathlib import Path
import tempfile

from playwright.sync_api import sync_playwright
from screen_panel import LAYOUT, Server

HOST = """<!doctype html><style>body {margin:0;background:#181818}
iframe{border:0;width:100vw;height:100vh;display:block}</style>
<iframe sandbox="allow-scripts"></iframe>
<script>
const panel = document.querySelector('iframe');
const send = msg => panel.contentWindow.postMessage({jsonrpc:'2.0', ...msg}, '*');
const openTool = result => send({method:'ui/notifications/tool-result',params:result});
let calls = 0, frames = 0, hold = false, held = null, ended = false;
addEventListener('message', async e => {
  if(e.source!==panel.contentWindow) return;
  const {id,method,params} = e.data;
  if(method==='ui/initialize') {
    send({id, result:{protocolVersion:'2026-01-26',hostContext:{theme:'dark'}}});
  } else if(method==='ui/notifications/initialized') {
    window.started = true;
  } else if(method==='tools/call') {
    ++calls;
    if(params.name==='hm_screen_frame') ++frames;
    const result = await runTool(params.name,params.arguments);
    if(hold) held = {id, result}; else send({id,result});
  } else if(id==='end') ended = true;
});
</script>"""
PORTRAIT = """<!doctype html><meta charset="utf-8">
<style>
body{margin:32px 22px;background:#f2f3f7;color:#18202d;font:17px -apple-system,sans-serif}
article{background:white;border-radius:20px;padding:24px 20px;margin-top:22px}
small{color:#59647a;font-size:14px} b{display:block;font-size:29px;margin:56px 0 26px}
strong{display:block;font-size:50px;font-weight:500;margin:12px 0}
section{height:10px;border-radius:6px;margin-top:20px;background:linear-gradient(90deg,#3178ed 75%,#eaf2ff 75%)}
p{display:flex;justify-content:space-between;margin:0;padding:16px 0}
p+p{border-top:1px solid #eee}
i{background:#333;height:5px;border-radius:8px;width:118px;position:fixed;bottom:10px;left:50%;transform:translateX(-50%)}
</style><small>09:41</small><b>设备测试</b>
<article><small>模拟设备 · 功能检查</small><strong>3 / 4</strong><section></section></article>
<article><p>页面显示 <small>完成</small><p>刷新画面 <small>完成</small>
<p>暂停与恢复 <small>完成</small><p>断线重连 <small>等待中</small></article><i></i>"""


def exercise(browser, d, server):
    resource = server.open()
    phone = browser.new_page(viewport={"width": 390, "height": 844}, device_scale_factor=2)
    phone.set_content(PORTRAIT)
    (d / "fixture").write_bytes(phone.screenshot(type="jpeg"))
    phone.close()
    page = browser.new_page(viewport={"width": 432, "height": 828}, device_scale_factor=2)
    errors, network = [], []
    page.on("pageerror", lambda err: errors.append(str(err)))
    page.on("request", lambda req: network.append(req.url) if req.url.startswith("http") else None)
    page.expose_function("runTool", lambda name, args: server.tool(name, **args))
    page.set_content(HOST)
    page.evaluate("source => panel.srcdoc = source", resource)
    page.wait_for_function("window.started")
    panel = page.frames[-1]
    assert page.evaluate("calls") == 0
    (d / "targets").write_text("")
    result = server.tool("hm_status")
    page.evaluate("openTool", result)
    panel.get_by_text("设备离线").wait_for(timeout=3000)
    assert page.evaluate("frames") == 0
    (d / "targets").write_text("test-one USB Connected usb hdc\n")
    panel.get_by_role("button", name="刷新").click()
    panel.locator("img:visible").wait_for(timeout=5000)
    assert panel.locator("#route").inner_text() == "USB"
    page.wait_for_function("frames>=2")
    for w,h in [(260,590),(650,1024),(432,828)]:
        page.set_viewport_size({"width":w, "height":h})
        page.wait_for_timeout(150)
        assert panel.evaluate("document.documentElement.scrollWidth <= innerWidth")
        assert panel.evaluate("document.documentElement.scrollHeight <= innerHeight"), (w,h)
    page.screenshot(path="target/harmonyos-screen-demo.png")
    print("PASS MCP Apps handshake, no speculative capture, offline -> live, three viewport sizes")
    page.evaluate("hold = true")
    page.wait_for_function("!!held")
    panel.locator("#pause").click()
    page.evaluate("send(held); hold=false; held=null")
    n = page.evaluate("frames")
    page.wait_for_timeout(760)
    assert page.evaluate("frames") == n and panel.locator("img").get_attribute("src") is None
    panel.get_by_role("button", name="继续").click()
    panel.locator("img:visible").wait_for(timeout=4500)
    page.evaluate("panel.style.display='none'")
    page.wait_for_timeout(300)
    n = page.evaluate("frames")
    page.wait_for_timeout(740)
    assert n == page.evaluate("frames")
    page.evaluate("panel.style.display='block'")
    panel.locator("img:visible").wait_for(timeout=4500)
    print("PASS paused view discards late replies, hidden iframe stops requests, visible view resumes")
    (d / "layout").write_text('<root bundleName="app"><Password/></root>')
    panel.get_by_text("隐私保护").wait_for(timeout=4000)
    assert panel.locator("img").get_attribute("src") is None
    (d / "layout").write_text(LAYOUT)
    panel.locator("img:visible").wait_for(timeout=5200)
    server.tool("hm_release")
    panel.get_by_text("预览已结束").wait_for(timeout=4000)
    assert panel.locator("img").get_attribute("src") is None
    page.evaluate("openTool",server.tool("hm_status"))
    panel.locator("img:visible").wait_for(timeout=5000)
    page.evaluate("send({method:'ui/resource-teardown',id:'end',params:{}})")
    page.wait_for_function("ended")
    n = page.evaluate("calls")
    page.wait_for_timeout(750)
    assert n == page.evaluate("calls") and not network and not errors, (network,errors)
    print("PASS sensitive screen and release clear pixels, reopen and teardown, zero network requests")
    page.close()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="hm-screen-view-") as tmp, sync_playwright() as pw:
        with Server(Path(tmp)) as server:
            chromium = pw.chromium.launch()
            try:
                exercise(chromium, Path(tmp), server)
            finally:
                chromium.close()
