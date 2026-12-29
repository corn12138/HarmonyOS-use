//! MCP Apps 侧栏只在页面请求时取图。会话凭据通过工具结果的 _meta 交给当前视图。

use base64::{engine::general_purpose::STANDARD, Engine};
use hm_core::{doctor::DoctorReport, FailureKind, HmError};
use serde_json::{json, Value};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const URI: &str = concat!(
    "ui://harmonyos-use/screen-",
    env!("CARGO_PKG_VERSION"),
    ".html"
);
const MIME: &str = "text/html;profile=mcp-app";
pub const FRAME: &str = "hm_screen_frame";
const INTERVAL: Duration = Duration::from_millis(500);

#[derive(Clone)]
struct Binding {
    key: String,
    target: String,
    owner: String,
}

#[derive(Default)]
struct State {
    binding: Option<Binding>,
    last_start: Option<Instant>,
    foreground: Option<Instant>,
}

pub struct Screen {
    pub enabled: bool,
    state: Mutex<State>,
}

impl Screen {
    pub fn new() -> Self {
        Self {
            enabled: std::env::var("HMOS_SCREEN").as_deref() != Ok("0"),
            state: Mutex::default(),
        }
    }

    pub fn resources(&self) -> Value {
        if !self.enabled {
            return json!({"resources":[]});
        }
        json!({"resources":[{
            "uri":URI, "name":"harmonyos-screen", "title":"HarmonyOS Screen",
            "description":"通过 HDC 查看当前鸿蒙设备，可暂停或刷新。",
            "mimeType":MIME, "_meta":{"ui":{"prefersBorder":false}}
        }]})
    }

    pub fn read(&self, uri: &Value) -> Result<Value, Value> {
        if !self.enabled || uri != URI {
            return Err(json!({"code":-32002, "message":"未找到该资源"}));
        }
        Ok(json!({"contents":[{
            "uri":URI, "mimeType":MIME, "_meta":{"ui":{"prefersBorder":false}},
            "text":include_str!("screen.html").replace("__HM_VERSION__", env!("CARGO_PKG_VERSION"))
        }]}))
    }

    pub fn tools(&self, mut tools: Value) -> Value {
        if !self.enabled {
            return tools;
        }
        let list = tools.as_array_mut().unwrap();
        let status = list.iter_mut().find(|t| t["name"] == "hm_status").unwrap();
        let read = json!({"readOnlyHint":true,"openWorldHint":true});
        status["annotations"] = read.clone();
        status["_meta"] = json!({"ui":{"resourceUri":URI}});
        status["inputSchema"]["properties"]["screen"] = json!({
            "type":"boolean", "default":true, "description":"设为 false 关闭本次侧栏预览，不抓取画面。"
        });
        list.push(json!({
            "name":"hm_screen","title":"HarmonyOS Screen",
            "description":"重新打开当前设备的只读侧栏。hm_status 已自动打开，不用反复调用。仅返回连接状态。",
            "annotations":read, "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
            "_meta":{"ui":{"resourceUri":URI},"openai/ui":{"entrypoints":[{"type":"thread"}]}}
        }));
        list.push(json!({
            "name":FRAME, "description":"仅供 HarmonyOS Screen 取一帧，模型请使用 hm_elements 或 hm_visual。",
            "annotations":read,
            "inputSchema":{"type":"object","additionalProperties":false,"required":["view"],
                "properties":{"view":{"type":"string","pattern":"^[a-f0-9]{32}$"}}},
            "_meta":{"ui":{"visibility":["app"]}}
        }));
        tools
    }

    pub fn close(&self) {
        self.state.lock().unwrap().binding = None;
    }

    pub fn foreground(&self, running: bool) {
        self.state.lock().unwrap().foreground = running.then(Instant::now);
    }

    pub fn attach(&self, result: &mut Value, report: &DoctorReport, owner: &str, show: bool) {
        if !self.enabled {
            return;
        }
        let mut state = self.state.lock().unwrap();
        let mut reason = report
            .checks
            .iter()
            .rev()
            .find_map(|c| c.reason.as_deref())
            .unwrap_or("unavailable");
        if !show {
            reason = "disabled";
        }
        let target = report.target.as_deref().filter(|_| show && report.ok);
        if state
            .binding
            .as_ref()
            .is_none_or(|b| Some(b.target.as_str()) != target || b.owner != owner)
        {
            state.last_start = None;
            state.binding = target.and_then(|target| {
                let mut nonce = [0u8; 16];
                getrandom::fill(&mut nonce).ok()?;
                Some(Binding {
                    key: format!("{:032x}", u128::from_be_bytes(nonce)),
                    target: target.to_owned(),
                    owner: owner.to_owned(),
                })
            });
        }
        let view = state.binding.as_ref().map(|b| b.key.as_str());
        result["_meta"] = json!({
            "openai/widgetSessionId":"harmonyos-use-screen",
            "harmonyos/preview":{"view":view,"state":if view.is_some() {"ready"} else {reason}}
        });
    }

    fn current(&self, key: &str) -> bool {
        self.state
            .lock()
            .unwrap()
            .binding
            .as_ref()
            .is_some_and(|b| b.key == key)
    }

    pub fn frame(&self, args: &Value, native: &mut bool) -> Value {
        let Some(view) = args["view"]
            .as_str()
            .filter(|_| args.as_object().is_some_and(|a| a.len() == 1))
        else {
            return super::tool_error("需要已打开的侧栏。");
        };
        let binding = {
            let mut state = self.state.lock().unwrap();
            let Some(binding) = state.binding.as_ref().filter(|b| b.key == view).cloned() else {
                return unavailable("released");
            };
            // 操作刚开始时让出本轮；长批次仍可观看，中间帧不会排队。
            if state.foreground.is_some_and(|t| t.elapsed() < INTERVAL)
                || state.last_start.is_some_and(|t| t.elapsed() < INTERVAL)
            {
                return unavailable("busy");
            }
            state.last_start = Some(Instant::now());
            binding
        };
        let active = || self.current(view);
        let frame = hm_core::preview::capture(&binding.target, &binding.owner, active, native);
        if !active() {
            return unavailable("released");
        }
        match frame {
            Ok((route, bytes)) => super::structured(
                "HarmonyOS Screen".into(),
                json!({"state":"live","transport":route,"frame":{
                    "mime_type":"image/jpeg", "data":STANDARD.encode(bytes)
                }}),
                true,
            ),
            Err(err) => unavailable(reason(&err)),
        }
    }
}

fn reason(e: &HmError) -> &str {
    match e.kind {
        FailureKind::InvalidAction if e.detail == "protected_screen" => "protected_screen",
        FailureKind::DeviceOffline if e.detail == "wifi_identity_unverified" => {
            "wifi_identity_unverified"
        }
        _ => e.kind.as_str(),
    }
}

pub fn unavailable(state: &str) -> Value {
    super::structured(
        "HarmonyOS Screen".into(),
        json!({"state":state,"frame":null}),
        true,
    )
}
