//! uitest 封装：dumpLayout 读屏解析 + uiInput 注入。
//!
//! Phase 1 策略（已拍板）：`uitest dumpLayout` + `uiInput` 起步保证可用性；
//! 常驻 daemon socket RPC 是后续性能优化路径（读屏目标 < 150ms）。
//! dumpLayout 在不同系统版本可能产出 XML 或 JSON 布局树，解析层两者都支持。

use serde::{Deserialize, Serialize};

type Bounds = (i32, i32, i32, i32);

/// 从布局中提取的元素（紧凑语义，省上下文 Token）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Element {
    /// 快照内稳定短 ID，如 "e12"。
    pub id: String,
    pub class: String,
    pub text: String,
    pub hint: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub identifier: String,
    /// 布局可同时包含输入法、状态栏等窗口。只额外记录已知属于其他包的行。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_bundle: Option<String>,
    /// 解析后的 bounds：(x1, y1, x2, y2)。
    pub bounds: (i32, i32, i32, i32),
    pub clickable: bool,
    pub scrollable: bool,
}

impl Element {
    pub fn label(&self) -> &str {
        [&self.text, &self.hint, &self.description, &self.identifier]
            .into_iter()
            .find(|s| !s.is_empty())
            .map(String::as_str)
            .unwrap_or("")
    }

    pub fn center(&self) -> (i32, i32) {
        (self.bounds.0.midpoint(self.bounds.2), self.bounds.1.midpoint(self.bounds.3))
    }

    /// 一行紧凑描述：`e3 [Button] "登录" @(540,950) clickable`。
    pub fn compact_line(&self) -> String {
        let label = if !self.text.is_empty() {
            format!("\"{}\"", self.text)
        } else if !self.hint.is_empty() {
            format!("hint:{}", self.hint)
        } else if !self.label().is_empty() {
            format!("〈{}〉", self.label())
        } else {
            "—".to_string()
        };
        let mut flags: Vec<&str> = Vec::new();
        if self.clickable {
            flags.push("clickable");
        }
        if self.scrollable {
            flags.push("scrollable");
        }
        let flag_sfx =
            if flags.is_empty() { String::new() } else { format!(" ({})", flags.join(",")) };
        let c = self.center();
        format!("{} [{}] {} @({},{}){}", self.id, self.class, label, c.0, c.1, flag_sfx)
    }
}

/// 一次读屏的完整结果：元素 + 前台应用 + 屏幕尺寸。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Layout {
    /// 前台应用包名（布局根节点的 bundleName；旧系统可能缺失）。
    pub bundle: Option<String>,
    /// 根节点 bounds 推出的屏幕宽高，用于归一化坐标与 scroll。
    pub screen: Option<(i32, i32)>,
    pub elements: Vec<Element>,
    #[serde(skip)]
    pub(crate) locked: bool,
}

/// 解析完整布局：元素清单之外，额外取根节点的 bundleName 与屏幕尺寸。
pub fn parse_layout_full(raw: &str) -> Layout {
    parse_with(raw, &mut ())
}

pub(crate) trait Observer {
    fn visit<'a>(&mut self, _depth: usize, _get: &dyn Fn(&str) -> Option<&'a str>,
        _class: &str, _bundle: Option<&str>) {}
}

impl Observer for () {}

pub(crate) fn parse_with(raw: &str, observer: &mut impl Observer) -> Layout {
    let mut layout = Layout::default();
    let raw = raw.trim();
    if raw.starts_with('<') {
        if let Ok(doc) = roxmltree::Document::parse(raw) {
            let root = doc.root_element();
            let viewport = screen_bounds(root.attribute("bounds"), &mut layout);
            walk_xml(root, viewport, None, &mut layout, 0, observer);
        }
    } else if let Ok(root) = serde_json::from_str::<serde_json::Value>(raw) {
        let attrs = root.get("attributes").unwrap_or(&root);
        let viewport = screen_bounds(attrs["bounds"].as_str(), &mut layout);
        walk_json(&root, viewport, None, &mut layout, 0, observer);
    }
    layout
}

pub fn parse_layout(raw: &str) -> Vec<Element> {
    parse_layout_full(raw).elements
}

fn screen_bounds(raw: Option<&str>, layout: &mut Layout) -> Option<Bounds> {
    let (x1, y1, x2, y2) = parse_bounds(raw?)?;
    let (width, height) = (x2.checked_sub(x1)?, y2.checked_sub(y1)?);
    if width <= 0 || height <= 0 {
        return None;
    }
    layout.screen = Some((width, height));
    Some((x1, y1, x2, y2))
}

fn walk_xml(
    node: roxmltree::Node,
    viewport: Option<Bounds>,
    parent_bundle: Option<&str>,
    layout: &mut Layout,
    depth: usize,
    observer: &mut impl Observer,
) {
    if !node.is_element() || depth > 128 {
        return;
    }
    if node.attribute("visible") == Some("false") {
        return;
    }
    let bundle = node
        .attribute("bundleName")
        .filter(|s| !s.is_empty())
        .or(parent_bundle);
    observer.visit(depth, &|k| node.attribute(k), node.tag_name().name(), bundle);
    read_node(
        |key| node.attribute(key),
        node.tag_name().name(),
        viewport,
        bundle,
        layout,
    );
    for child in node.children().filter(|c| c.is_element()) {
        walk_xml(child, viewport, bundle, layout, depth + 1, observer);
    }
}

fn walk_json(
    node: &serde_json::Value,
    viewport: Option<Bounds>,
    parent_bundle: Option<&str>,
    layout: &mut Layout,
    depth: usize,
    observer: &mut impl Observer,
) {
    let attrs = node.get("attributes").unwrap_or(node);
    let get = |key: &str| match attrs.get(key)? {
        serde_json::Value::String(s) => Some(s.as_str()),
        serde_json::Value::Bool(true) => Some("true"),
        serde_json::Value::Bool(false) => Some("false"),
        _ => None,
    };
    if get("visible") == Some("false") {
        return;
    }
    let bundle = get("bundleName")
        .filter(|s| !s.is_empty())
        .or(parent_bundle);
    observer.visit(depth, &get, "Node", bundle);
    read_node(get, "Node", viewport, bundle, layout);
    if let Some(children) = node.get("children").and_then(|v| v.as_array()) {
        for child in children {
            walk_json(child, viewport, bundle, layout, depth + 1, observer);
        }
    }
}

fn read_node<'a>(
    get: impl Fn(&str) -> Option<&'a str>,
    default_class: &str,
    viewport: Option<Bounds>,
    bundle: Option<&str>,
    layout: &mut Layout,
) {
    let attr = |names: &[&str]| {
        names.iter().find_map(|k| get(k).filter(|s| !s.trim().is_empty())).unwrap_or("")
    };
    if layout.bundle.is_none() {
        layout.bundle = bundle.map(str::to_owned);
    }
    let class = attr(&["type", "class"]);
    let class = if class.is_empty() { default_class } else { class };
    layout.locked |= matches!(bundle, Some("com.ohos.screenlock" | "com.huawei.hmos.screenlock"))
        || matches!(class, "Keyguard" | "LockScreen")
        || (bundle == Some("com.ohos.sceneboard")
            && ["id", "key"].iter().any(|k| get(k) == Some("ScreenLockRootComponent")));
    let Some(mut bounds) = get("bounds").and_then(parse_bounds) else { return };
    if let Some((left, top, right, bottom)) = viewport {
        bounds = (bounds.0.max(left), bounds.1.max(top), bounds.2.min(right), bounds.3.min(bottom));
    }
    if bounds.0 >= bounds.2 || bounds.1 >= bounds.3 {
        return;
    }
    let text = attr(&["text"]);
    let hint = attr(&["hint", "placeholder"]);
    // 自绘搜索框常把名字放在无障碍描述里，可点击节点也可能只提供组件标识。
    let description = attr(&["description", "accessibilityText"]);
    let identifier = attr(&["id", "key"]);
    let clickable = get("clickable") == Some("true");
    let scrollable = get("scrollable") == Some("true");
    let editable = matches!(class, "TextInput" | "TextArea" | "Search" | "Web" | "ArkWeb");
    if text.is_empty()
        && hint.is_empty()
        && description.is_empty()
        && !clickable
        && !scrollable
        && !editable
    {
        return;
    }
    layout.elements.push(Element {
        id: format!("e{}", layout.elements.len() + 1),
        class: class.into(),
        text: text.into(),
        hint: hint.into(),
        description: description.into(),
        identifier: identifier.into(),
        window_bundle: bundle
            .filter(|name| Some(*name) != layout.bundle.as_deref())
            .map(str::to_owned),
        bounds,
        clickable,
        scrollable,
    });
}

/// 解析 "[x1,y1][x2,y2]" 或 "x1,y1,x2,y2" 形式的 bounds。
pub fn parse_bounds(s: &str) -> Option<(i32, i32, i32, i32)> {
    let mut nums: Vec<i32> = Vec::new();
    let mut cur = String::new();
    for ch in s.chars() {
        if ch.is_ascii_digit() || (ch == '-' && cur.is_empty()) {
            cur.push(ch);
        } else if !cur.is_empty() {
            if let Ok(v) = cur.parse() {
                nums.push(v);
            }
            cur.clear();
        }
    }
    if !cur.is_empty() {
        if let Ok(v) = cur.parse() {
            nums.push(v);
        }
    }
    if nums.len() < 4 {
        return None;
    }
    Some((nums[0], nums[1], nums[2], nums[3]))
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<harmonyostree bounds="[0,0][1080,2400]">
  <node type="Button" text="登录" bounds="[400,900][680,1000]" clickable="true"/>
  <node type="TextInput" text="" hint="请输入用户名" bounds="[100,300][980,380]" clickable="true"/>
  <node type="Image" text="" bounds="[0,0][1080,100]"/>
</harmonyostree>"#;

    #[test]
    fn parses_xml_and_skips_noise() {
        let els = parse_layout(XML);
        assert_eq!(els.len(), 2, "无文本且不可点的节点应被过滤");
        assert_eq!(els[0].id, "e1");
        assert_eq!(els[0].class, "Button");
        assert_eq!(els[0].center(), (540, 950));
        assert!(els[0].clickable);
        assert_eq!(els[1].hint, "请输入用户名");
    }

    #[test]
    fn accessible_names_survive_and_hidden_subtrees_are_removed() {
        let xml = r#"<root bounds="[0,0][100,200]">
            <node type="Custom" accessibilityText="搜索框" key="search" bounds="[2,4][12,14]" clickable="true"/>
            <node visible="false"><node text="不可见" bounds="[2,4][12,14]"/></node>
            <node text="无面积" bounds="[2,4][2,14]"/>
        </root>"#;
        let json = r#"{"bounds":"[0,0][100,200]","children":[
            {"type":"Custom","description":"搜索框","id":"search","bounds":"[2,4][12,14]","clickable":true},
            {"visible":false,"children":[{"text":"不可见","bounds":"[2,4][12,14]"}]},
            {"text":"无面积","bounds":"[2,4][2,14]"}]}"#;
        let l = parse_layout_full(xml);
        assert_eq!(l, parse_layout_full(json));
        assert_eq!(l.elements.len(), 1);
        assert_eq!(l.elements[0].label(), "搜索框");
        assert_eq!(l.elements[0].identifier, "search");
        assert!(l.elements[0].clickable);
    }

    #[test]
    fn empty_input_is_visible_and_offscreen_duplicates_cannot_capture_a_tap() {
        let layout = parse_layout_full(
            r#"<root bounds="[0,0][100,200]">
            <TextInput bounds="[-50,10][30,20]"/>
            <TextInput bounds="[2,201][12,214]"/>
        </root>"#,
        );
        assert_eq!(layout.elements.len(), 1);
        assert_eq!(layout.elements[0].class, "TextInput");
        assert_eq!(layout.elements[0].center(), (15, 15));
    }

    #[test]
    fn bounds_parsing() {
        assert_eq!(parse_bounds("[0,0][1080,2400]"), Some((0, 0, 1080, 2400)));
        assert_eq!(parse_bounds("garbage"), None);
        assert_eq!(parse_bounds("12,34,56,78"), Some((12, 34, 56, 78)));
    }

    #[test]
    fn json_layout_fallback() {
        let json = r#"{"attributes":{"type":"Button","text":"确定","bounds":"[1,2][3,4]","clickable":"true"},"children":[]}"#;
        let els = parse_layout(json);
        assert_eq!(els.len(), 1);
        assert_eq!(els[0].class, "Button");
        assert_eq!(els[0].center(), (2, 3));
    }

    #[test]
    fn layout_meta_from_json_root() {
        let json = r#"{"attributes":{"bounds":"[0,0][1260,2720]"},"children":[{"attributes":{"bundleName":"com.example.app","type":"Button","text":"OK","bounds":"[1,2][3,4]","clickable":"true"},"children":[]}]}"#;
        let l = parse_layout_full(json);
        assert_eq!(l.bundle.as_deref(), Some("com.example.app"));
        assert_eq!(l.screen, Some((1260, 2720)));
        assert_eq!(l.elements.len(), 1);
    }

    #[test]
    fn compact_line_is_compact() {
        let els = parse_layout(XML);
        let line = els[0].compact_line();
        assert!(line.contains("e1") && line.contains("Button"));
    }
}
