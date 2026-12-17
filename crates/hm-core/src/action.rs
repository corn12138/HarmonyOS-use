//! 统一动作模型：一张字段表同时驱动校验、`capabilities` 输出与错误文案。
//!
//! 输入是松散 JSON（CLI 字符串 / MCP 参数），先整批校验再执行：任何一步不合法，
//! 整批一条输入都不发，错误里点名第几步、哪个字段。

use crate::error::HmError;
use crate::uitest::Element;
use serde::Serialize;
use serde_json::Value;

pub const WAIT_MAX_MS: u64 = 300_000;
pub const WAIT_DEFAULT_MS: u64 = 5_000;
pub const MAX_BATCH_STEPS: usize = 32;

#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// 快照绑定：执行前按 class+text 锚点重读屏校验，漂移即拒绝。
    Ref { snapshot: String, element: String },
    /// 语义定位：执行时在最新界面里按 label 找唯一元素。
    Label { label: String, kind: Option<String> },
    /// 空输入框可能既没有标题也没有提示，只在当前界面上该类型唯一时定位。
    Kind(String),
    /// 坐标：0..=1 视为屏幕比例，>1 视为像素。
    Point { x: f64, y: f64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Expect {
    pub app: Option<String>,
    pub label: Option<String>,
    /// 验证实际文本值，输入框的提示语和无障碍描述不参与匹配。
    pub text: Option<String>,
    pub element_kind: Option<String>,
    /// true：等 label 消失而不是出现。
    pub gone: bool,
    pub exact: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Tap(Target),
    LongPress(Target),
    Type { text: String, target: Option<Target> },
    Swipe { from: (f64, f64), to: (f64, f64), speed: i32 },
    Scroll { direction: Direction, target: Option<Target> },
    Back,
    Home,
    Enter,
    Recents,
    StopApp { app: String },
    LaunchApp { app: String, ability: Option<String> },
    WaitFor { expect: Expect, timeout_ms: u64, poll_ms: u64 },
}

impl Action {
    pub fn name(&self) -> &'static str {
        match self {
            Action::Tap(_) => "tap",
            Action::LongPress(_) => "longpress",
            Action::Type { .. } => "type",
            Action::Swipe { .. } => "swipe",
            Action::Scroll { .. } => "scroll",
            Action::Back => "back",
            Action::Home => "home",
            Action::Enter => "enter",
            Action::Recents => "recents",
            Action::StopApp { .. } => "stop_app",
            Action::LaunchApp { .. } => "launch_app",
            Action::WaitFor { .. } => "wait_for",
        }
    }

    /// 会改变设备状态的动作；wait_for 只读。
    pub fn mutates(&self) -> bool {
        !matches!(self, Action::WaitFor { .. })
    }

    /// 失败信息里的一句话描述，如 `tap label="Play"`。
    pub fn describe(&self) -> String {
        let t = |t: &Target| match t {
            Target::Ref { snapshot, element } => format!("{element}@{snapshot}"),
            Target::Label { label, kind: Some(k) } => format!("label=\"{label}\" kind={k}"),
            Target::Label { label, kind: None } => format!("label=\"{label}\""),
            Target::Kind(kind) => format!("kind={kind}"),
            Target::Point { x, y } => format!("({x},{y})"),
        };
        match self {
            Action::Tap(x) | Action::LongPress(x) => format!("{} {}", self.name(), t(x)),
            Action::Type { target: Some(x), .. } => format!("type into {}", t(x)),
            Action::Type { target: None, .. } => "type into focused".into(),
            Action::Scroll { direction, .. } => format!("scroll {direction:?}").to_lowercase(),
            Action::StopApp { app } => format!("stop_app {app}"),
            Action::LaunchApp { app, .. } => format!("launch_app {app}"),
            Action::WaitFor { expect, timeout_ms, .. } => {
                let mut parts = vec![];
                if let Some(a) = &expect.app {
                    parts.push(format!("app={a}"));
                }
                if let Some(l) = &expect.label {
                    parts.push(format!("label=\"{l}\"{}", if expect.gone { " gone" } else { "" }));
                }
                if let Some(k) = &expect.element_kind {
                    parts.push(format!("kind={k}"));
                }
                if let Some(text) = &expect.text {
                    parts.push(format!("text={text:?}"));
                }
                format!("wait_for {} ≤{timeout_ms}ms", parts.join(" "))
            }
            _ => self.name().into(),
        }
    }
}

// ---- 字段表 ----

#[derive(Debug, Clone, Serialize)]
pub struct FieldSpec {
    pub name: &'static str,
    #[serde(rename = "type")]
    pub ty: &'static str,
    pub desc: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct ActionSpec {
    #[serde(rename = "type")]
    pub name: &'static str,
    pub mutates: bool,
    pub desc: &'static str,
    pub fields: &'static [FieldSpec],
}

const fn f(name: &'static str, ty: &'static str, desc: &'static str) -> FieldSpec {
    FieldSpec { name, ty, desc }
}

const TARGET_FIELDS: &[FieldSpec] = &[
    f("snapshot", "string", "快照 ID，与 element 成对出现"),
    f("element", "string", "快照内元素 ID，如 e3"),
    f("label", "string", "按文本、提示、无障碍描述或组件标识定位"),
    f("element_kind", "string", "按类型限定候选，单独使用时要求该类型唯一"),
    f("x", "number", "0..1 为屏幕比例，>1 为像素"),
    f("y", "number", "同 x"),
];

pub const ACTIONS: &[ActionSpec] = &[
    ActionSpec { name: "tap", mutates: true, desc: "点击：snapshot+element / label / x+y 三选一", fields: TARGET_FIELDS },
    ActionSpec { name: "longpress", mutates: true, desc: "长按，定位方式同 tap", fields: TARGET_FIELDS },
    ActionSpec {
        name: "type",
        mutates: true,
        desc: "输入文本；给定位则先聚焦该元素，否则输入到当前焦点",
        fields: &[
            f("text", "string", "必填，要输入的文本（支持中文/emoji）"),
            f("snapshot", "string", "可选定位，同 tap"),
            f("element", "string", "可选定位，同 tap"),
            f("label", "string", "可选定位，同 tap"),
            f("element_kind", "string", "可选定位，同 tap"),
            f("x", "number", "可选定位，同 tap"),
            f("y", "number", "可选定位，同 tap"),
        ],
    },
    ActionSpec {
        name: "swipe",
        mutates: true,
        desc: "从 (x1,y1) 滑到 (x2,y2)，坐标规则同 tap",
        fields: &[
            f("x1", "number", "起点 x"),
            f("y1", "number", "起点 y"),
            f("x2", "number", "终点 x"),
            f("y2", "number", "终点 y"),
            f("speed", "integer", "像素/秒，默认 2000"),
        ],
    },
    ActionSpec {
        name: "scroll",
        mutates: true,
        desc: "按内容方向滚动（down = 看下面的内容）；可指定可滚动容器",
        fields: &[
            f("direction", "string", "up / down / left / right"),
            f("snapshot", "string", "可选容器定位"),
            f("element", "string", "可选容器定位"),
            f("label", "string", "可选容器定位"),
            f("element_kind", "string", "可选容器定位"),
        ],
    },
    ActionSpec { name: "back", mutates: true, desc: "系统返回键", fields: &[] },
    ActionSpec { name: "recents", mutates: true, desc: "打开最近任务界面", fields: &[] },
    ActionSpec { name: "stop_app", mutates: true, desc: "停止指定应用进程", fields: &[f("app", "string", "目标 bundleName")] },
    ActionSpec { name: "enter", mutates: true, desc: "向当前焦点发送回车键", fields: &[] },
    ActionSpec { name: "home", mutates: true, desc: "回到桌面", fields: &[] },
    ActionSpec {
        name: "launch_app",
        mutates: true,
        desc: "aa start 启动应用",
        fields: &[
            f("app", "string", "必填，bundleName"),
            f("ability", "string", "可选，省略时从设备安装信息解析主入口"),
        ],
    },
    ActionSpec {
        name: "wait_for",
        mutates: false,
        desc: "轮询读屏直到条件满足；导航后用它代替固定 sleep",
        fields: &[
            f("expect", "object", "可限定 app、element_kind。label 匹配控件名称，text 精确匹配实际文本；exact 限定 label，gone 等元素消失"),
            f("timeout_ms", "integer", "默认 5000，上限 300000"),
            f("poll_ms", "integer", "默认 300"),
        ],
    },
];

pub fn spec(name: &str) -> Option<&'static ActionSpec> {
    ACTIONS.iter().find(|s| s.name == name)
}

/// `capabilities` 的 action_schema 部分。
pub fn action_schema() -> Value {
    serde_json::to_value(ACTIONS).unwrap_or(Value::Null)
}

pub fn capabilities() -> Value {
    serde_json::json!({"action_schema": action_schema(), "max_batch_steps": MAX_BATCH_STEPS,
        "batch_options": {"observe":true,"brief":false,"settle_ms":{"default":0,"max":crate::batch::MAX_SETTLE_MS}},
        "elements":{"since":true,"query":true,"brief":true,"geometry":true,"accessibility_labels":true},
        "visual":{"tool":"hm_visual","coordinates":"preview pixel boxes [left,top,right,bottom]","max_targets":crate::visual::MAX_TARGETS},
        "read_text":{"source":"local_ocr","crop":"normalized x,y,width,height","bounds":"full-screen pixels",
            "query":true,"exact":true,"min_confidence":true,"max_wait_ms":30000},
        "apps":{"list":true,"info":true,"resolve_main_ability":true}})
}

// ---- 解析 ----

/// 接受三种形状：单个动作对象、动作数组、`{"steps":[...]}`。
pub fn parse_steps(input: &Value) -> Result<Vec<Action>, HmError> {
    let items: Vec<&Value> = match input {
        Value::Array(a) => a.iter().collect(),
        Value::Object(o) if o.contains_key("steps") => match o.get("steps") {
            Some(Value::Array(a)) => a.iter().collect(),
            _ => return Err(HmError::invalid_action("steps 必须是数组。", "")),
        },
        Value::Object(_) => vec![input],
        _ => {
            return Err(HmError::invalid_action("动作必须是 JSON 对象或数组。", input.to_string()))
        }
    };
    if items.is_empty() {
        return Err(HmError::invalid_action("steps 为空。", ""));
    }
    if items.len() > MAX_BATCH_STEPS {
        return Err(HmError::invalid_action(format!("单个批次最多 {MAX_BATCH_STEPS} 步。"), ""));
    }
    let total = items.len();
    items
        .into_iter()
        .enumerate()
        .map(|(i, v)| {
            parse_action(v).map_err(|msg| {
                let head = if total > 1 {
                    format!("第 {}/{total} 步不合法：{msg}", i + 1)
                } else {
                    format!("动作不合法：{msg}")
                };
                HmError::invalid_action(head, "")
            })
        })
        .collect()
}

pub fn parse_action(v: &Value) -> Result<Action, String> {
    let obj = v.as_object().ok_or("动作必须是对象")?;
    // `kind` 是 flow 文件里的写法，这里一并接受。
    let ty = obj
        .get("type")
        .or_else(|| obj.get("kind"))
        .and_then(Value::as_str)
        .ok_or("缺少 type 字段")?;
    let sp = spec(ty).ok_or_else(|| {
        let names: Vec<&str> = ACTIONS.iter().map(|s| s.name).collect();
        format!("未知动作类型 \"{ty}\"，可用：{}", names.join(" / "))
    })?;
    for key in obj.keys() {
        if key == "type" || key == "kind" {
            continue;
        }
        if !sp.fields.iter().any(|f| f.name == key) {
            let allowed: Vec<&str> = sp.fields.iter().map(|f| f.name).collect();
            return Err(if allowed.is_empty() {
                format!("{ty} 不接受字段 \"{key}\"")
            } else {
                format!("{ty} 不接受字段 \"{key}\"，可用：{}", allowed.join(", "))
            });
        }
    }
    let s = |k: &str| obj.get(k).and_then(Value::as_str).map(str::to_string);
    let n = |k: &str| obj.get(k).and_then(Value::as_f64);
    let need_n = |k: &str| n(k).ok_or_else(|| format!("{ty} 缺少数值字段 {k}"));

    Ok(match ty {
        "tap" => {
            Action::Tap(parse_target(obj)?.ok_or("tap 需要 snapshot+element、label 或 x+y 之一")?)
        }
        "longpress" => Action::LongPress(
            parse_target(obj)?.ok_or("longpress 需要 snapshot+element、label 或 x+y 之一")?,
        ),
        "type" => {
            Action::Type { text: s("text").ok_or("type 缺少 text")?, target: parse_target(obj)? }
        }
        "swipe" => Action::Swipe {
            from: (need_n("x1")?, need_n("y1")?),
            to: (need_n("x2")?, need_n("y2")?),
            speed: n("speed").map(|v| v as i32).unwrap_or(2000),
        },
        "scroll" => Action::Scroll {
            direction: match s("direction").as_deref() {
                Some("up") => Direction::Up,
                Some("down") => Direction::Down,
                Some("left") => Direction::Left,
                Some("right") => Direction::Right,
                _ => return Err("scroll.direction 必须是 up / down / left / right".into()),
            },
            target: parse_target(obj)?,
        },
        "back" => Action::Back,
        "home" => Action::Home,
        "enter" => Action::Enter,
        "recents" => Action::Recents,
        "stop_app" => Action::StopApp {
            app: s("app").filter(|v| !v.trim().is_empty()).ok_or("stop_app 缺少包名")?,
        },
        "launch_app" => Action::LaunchApp {
            app: s("app")
                .filter(|v| !v.trim().is_empty())
                .ok_or("launch_app 缺少 app（bundleName）")?,
            ability: obj
                .get("ability")
                .map(|v| {
                    v.as_str()
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned)
                        .ok_or("ability 必须是非空字符串")
                })
                .transpose()?,
        },
        "wait_for" => {
            let e =
                obj.get("expect").and_then(Value::as_object).ok_or("wait_for 缺少 expect 对象")?;
            for key in e.keys() {
                if !["app", "label", "text", "element_kind", "gone", "exact"]
                    .contains(&key.as_str())
                {
                    return Err(format!("expect 不接受字段 \"{key}\"，可用：app, label, text, element_kind, gone, exact"));
                }
            }
            let es = |k: &str| {
                e.get(k)
                    .map(|v| {
                        v.as_str()
                            .filter(|s| !s.trim().is_empty())
                            .map(str::to_owned)
                            .ok_or_else(|| format!("expect.{k} 必须为非空字符串"))
                    })
                    .transpose()
            };
            let flag = |k: &str| {
                e.get(k)
                    .map(|v| v.as_bool().ok_or_else(|| format!("expect.{k} 必须为布尔值")))
                    .transpose()
                    .map(|v| v.unwrap_or(false))
            };
            let expect = Expect {
                app: es("app")?,
                label: es("label")?,
                element_kind: es("element_kind")?,
                text: e
                    .get("text")
                    .map(|v| v.as_str().map(str::to_owned).ok_or("expect.text 必须是字符串"))
                    .transpose()?,
                gone: flag("gone")?,
                exact: flag("exact")?,
            };
            if expect.label.is_some() && expect.text.is_some() {
                return Err("expect.label 和 expect.text 请选择一种匹配方式。".into());
            }
            let has_element =
                expect.label.is_some() || expect.element_kind.is_some() || expect.text.is_some();
            if expect.app.is_none() && !has_element {
                return Err("expect 至少需要 app、label、text 或 element_kind".into());
            }
            if (expect.gone && !has_element) || (expect.exact && expect.label.is_none()) {
                return Err("gone 需要元素条件，exact 需要 label。".into());
            }
            let millis = |k: &str| {
                obj.get(k)
                    .map(|v| v.as_u64().ok_or_else(|| format!("{k} 必须为非负整数")))
                    .transpose()
            };
            let timeout_ms = millis("timeout_ms")?.unwrap_or(WAIT_DEFAULT_MS);
            if timeout_ms > WAIT_MAX_MS {
                return Err(format!("timeout_ms 上限 {WAIT_MAX_MS}"));
            }
            Action::WaitFor {
                expect,
                timeout_ms,
                poll_ms: millis("poll_ms")?.unwrap_or(300).max(50),
            }
        }
        _ => unreachable!("spec 表与解析分支不一致"),
    })
}

fn parse_target(obj: &serde_json::Map<String, Value>) -> Result<Option<Target>, String> {
    let s = |k: &str| obj.get(k).and_then(Value::as_str).map(str::to_string);
    let has_ref = obj.contains_key("element") || obj.contains_key("snapshot");
    let has_label = obj.contains_key("label");
    let has_point = obj.contains_key("x") || obj.contains_key("y");
    if [has_ref, has_label, has_point].iter().filter(|b| **b).count() > 1 {
        return Err("snapshot+element、label、x+y 只能选一种定位".into());
    }
    let kind = obj
        .get("element_kind")
        .map(|v| {
            v.as_str()
                .filter(|k| !k.trim().is_empty())
                .map(str::to_owned)
                .ok_or("element_kind 必须为非空字符串")
        })
        .transpose()?;
    if kind.is_some() && (has_ref || has_point) {
        return Err("element_kind 与快照或坐标定位不能同时使用".into());
    }
    if has_ref {
        return match (s("snapshot"), s("element")) {
            (Some(snapshot), Some(element)) => Ok(Some(Target::Ref { snapshot, element })),
            _ => Err("snapshot 与 element 必须同时给出（元素 ID 只在所属快照内有效）".into()),
        };
    }
    if has_label {
        let label = s("label").filter(|l| !l.trim().is_empty()).ok_or("label 不能为空")?;
        return Ok(Some(Target::Label { label, kind }));
    }
    if let Some(kind) = kind {
        return Ok(Some(Target::Kind(kind)));
    }
    if has_point {
        let x = obj.get("x").and_then(Value::as_f64);
        let y = obj.get("y").and_then(Value::as_f64);
        return match (x, y) {
            (Some(x), Some(y)) if x >= 0.0 && y >= 0.0 => Ok(Some(Target::Point { x, y })),
            _ => Err("x 与 y 必须同时给出且非负".into()),
        };
    }
    Ok(None)
}

// ---- label 定位 ----

/// 在当前界面里按 label 找唯一目标。找不到 → element_missing；多个候选 → ambiguous_element。
pub fn resolve_label<'a>(
    elements: &'a [Element],
    label: &str,
    kind: Option<&str>,
) -> Result<&'a Element, HmError> {
    let candidates: Vec<&Element> =
        elements.iter().filter(|e| kind.is_none_or(|k| e.class == k)).collect();

    // 逐级放宽，命中即停：较严格的层级有结果时绝不看更宽松的层级，
    // 否则 "登录" 会因为 "登录遇到问题？" 的存在而被判成歧义。
    let tiers: [&dyn Fn(&Element) -> bool; 5] = [
        &|e| e.text.trim() == label,
        &|e| e.hint.trim() == label,
        &|e| e.description.trim() == label,
        &|e| !e.identifier.is_empty() && e.identifier == label,
        &|e| e.text.contains(label) || e.hint.contains(label) || e.description.contains(label),
    ];
    for matches in tiers {
        let hits: Vec<&Element> = candidates.iter().copied().filter(|e| matches(e)).collect();
        match hits.as_slice() {
            [] => continue,
            [one] => return Ok(one),
            many => {
                let list: Vec<String> =
                    many.iter().map(|e| format!("{}[{}]", e.id, e.class)).collect();
                return Err(HmError::ambiguous_element(format!(
                    "label=\"{label}\" 命中 {} 个：{}",
                    many.len(),
                    list.join(", ")
                )));
            }
        }
    }
    let scope = kind.map(|k| format!("（限定 {k}）")).unwrap_or_default();
    Err(HmError::element_missing(format!("label=\"{label}\"{scope} 不在当前界面")))
}

pub fn is_editable_class(class: &str) -> bool {
    ["TextInput", "TextArea", "Search", "TextField"]
        .iter()
        .any(|k| class.contains(k))
}

/// 失败文案里列出可见 label，帮 Agent 不重新读屏也能改参数（排除可编辑输入框正文并脱敏）。
pub fn visible_labels(elements: &[Element], limit: usize) -> String {
    let mut seen: Vec<String> = Vec::new();
    for e in elements {
        let raw = if is_editable_class(&e.class) {
            [&e.hint, &e.description, &e.identifier]
                .into_iter()
                .find(|s| !s.is_empty())
                .map(String::as_str)
                .unwrap_or("")
        } else {
            e.label()
        };
        if raw.is_empty() {
            continue;
        }
        let clean = crate::redact::redact_text(raw, &[]);
        if !clean.is_empty() && !seen.contains(&clean) {
            seen.push(clean);
        }
        if seen.len() >= limit {
            break;
        }
    }
    seen.iter().map(|l| format!("\"{l}\"")).collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::fake::el;
    use serde_json::json;

    #[test]
    fn every_spec_has_a_parse_branch() {
        // 用最小合法参数逐个解析，保证字段表与解析分支同步。
        let samples = [
            json!({"type":"tap","x":0.5,"y":0.5}),
            json!({"type":"longpress","label":"A"}),
            json!({"type":"type","text":"hi"}),
            json!({"type":"swipe","x1":0,"y1":0,"x2":1,"y2":1}),
            json!({"type":"scroll","direction":"down"}),
            json!({"type":"back"}),
            json!({"type":"home"}),
            json!({"type":"enter"}),
            json!({"type":"recents"}),
            json!({"type":"stop_app","app":"com.x"}),
            json!({"type":"launch_app","app":"com.x"}),
            json!({"type":"wait_for","expect":{"app":"com.x"}}),
        ];
        assert_eq!(samples.len(), ACTIONS.len());
        for s in &samples {
            parse_action(s).unwrap_or_else(|e| panic!("{s}: {e}"));
        }
    }

    #[test]
    fn rejects_unknown_type_and_field_with_names() {
        let e = parse_action(&json!({"type":"tapp"})).unwrap_err();
        assert!(e.contains("tapp") && e.contains("tap"));
        let e = parse_action(&json!({"type":"tap","lable":"A"})).unwrap_err();
        assert!(e.contains("lable") && e.contains("label"));
    }

    #[test]
    fn element_requires_snapshot_and_targets_are_exclusive() {
        assert!(parse_action(&json!({"type":"tap","element":"e3"})).is_err());
        assert!(parse_action(&json!({"type":"tap","label":"A","x":1,"y":1})).is_err());
        assert!(parse_action(&json!({"type":"tap","element_kind":"Button","x":1,"y":1})).is_err());
    }

    #[test]
    fn batch_error_names_the_step() {
        let e = parse_steps(&json!({"steps":[{"type":"back"},{"type":"wait_for","expect":{}}]})).unwrap_err();
        assert!(e.headline.contains("第 2/2 步"), "{}", e.headline);
        assert_eq!(e.kind, crate::error::FailureKind::InvalidAction);
    }

    #[test]
    fn wait_for_caps_timeout() {
        assert!(parse_action(&json!({"type":"wait_for","expect":{"app":"a"},"timeout_ms":400000})).is_err());
    }

    #[test]
    fn label_unique_missing_ambiguous() {
        let els = vec![
            el("e1", "Button", "登录", (0, 0, 10, 10)),
            el("e2", "Text", "登录", (0, 20, 10, 30)),
            el("e3", "Button", "注册", (0, 40, 10, 50)),
        ];
        assert_eq!(resolve_label(&els, "注册", None).unwrap().id, "e3");
        assert_eq!(resolve_label(&els, "登录", Some("Button")).unwrap().id, "e1");
        let amb = resolve_label(&els, "登录", None).unwrap_err();
        assert_eq!(amb.kind, crate::error::FailureKind::AmbiguousElement);
        let miss = resolve_label(&els, "设置", None).unwrap_err();
        assert_eq!(miss.kind, crate::error::FailureKind::ElementMissing);
        assert!(amb.detail.contains("e1[Button]") && amb.detail.contains("e2[Text]"));
    }

    #[test]
    fn exact_beats_partial_and_partial_must_be_unique() {
        let mut input = el("e3", "TextInput", "", (0, 0, 1, 1));
        input.hint = "请输入手机号".into();
        let els = vec![
            el("e1", "Button", "登录", (0, 0, 10, 10)),
            el("e2", "Text", "登录遇到问题？", (0, 20, 10, 30)),
            input,
        ];
        assert_eq!(resolve_label(&els, "登录", None).unwrap().id, "e1");
        assert_eq!(resolve_label(&els, "请输入手机号", None).unwrap().id, "e3");
        assert_eq!(resolve_label(&els, "遇到问题", None).unwrap().id, "e2");
        let both = vec![el("e1", "Text", "设置 WLAN", (0, 0, 1, 1)), el("e2", "Text", "设置蓝牙", (0, 0, 1, 1))];
        let e = resolve_label(&both, "设置", None).unwrap_err();
        assert_eq!(e.kind, crate::error::FailureKind::AmbiguousElement);
    }
}
