//! uitest 封装：dumpLayout 读屏解析 + uiInput 注入。
//!
//! Phase 1 策略（已拍板）：`uitest dumpLayout` + `uiInput` 起步保证可用性；
//! 常驻 daemon socket RPC 是后续性能优化路径（读屏目标 < 150ms）。
//! dumpLayout 在不同系统版本可能产出 XML 或 JSON 布局树，解析层两者都支持。

use crate::error::HmError;
use serde::Serialize;

/// 从布局中提取的元素（紧凑语义，省上下文 Token）。
#[derive(Debug, Clone, Serialize)]
pub struct Element {
    /// 快照内稳定短 ID，如 "e12"。
    pub id: String,
    pub class: String,
    pub text: String,
    pub hint: String,
    /// 解析后的 bounds：(x1, y1, x2, y2)。
    pub bounds: (i32, i32, i32, i32),
    pub clickable: bool,
    pub scrollable: bool,
}

impl Element {
    pub fn center(&self) -> (i32, i32) {
        ((self.bounds.0 + self.bounds.2) / 2, (self.bounds.1 + self.bounds.3) / 2)
    }

    /// 一行紧凑描述：`e3 [Button] "登录" @(540,950) clickable`。
    pub fn compact_line(&self) -> String {
        let label = if !self.text.is_empty() {
            format!("\"{}\"", self.text)
        } else if !self.hint.is_empty() {
            format!("hint:{}", self.hint)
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
        let flag_sfx = if flags.is_empty() {
            String::new()
        } else {
            format!(" ({})", flags.join(","))
        };
        let c = self.center();
        format!("{} [{}] {} @({},{}){}", self.id, self.class, label, c.0, c.1, flag_sfx)
    }
}

/// 解析 dumpLayout 输出：先按 XML 解析，失败再按 JSON 布局树解析。
pub fn parse_layout(raw: &str) -> Vec<Element> {
    if let Some(els) = parse_xml_layout(raw) {
        return els;
    }
    if let Some(els) = parse_json_layout(raw) {
        return els;
    }
    Vec::new()
}

fn parse_xml_layout(raw: &str) -> Option<Vec<Element>> {
    let doc = roxmltree::Document::parse(raw.trim()).ok()?;
    let mut out = Vec::new();
    let mut seq = 0usize;
    for node in doc.descendants() {
        if !node.is_element() {
            continue;
        }
        let get = |names: &[&str]| -> String {
            names
                .iter()
                .find_map(|n| node.attribute(*n))
                .unwrap_or("")
                .to_string()
        };
        let bounds_raw = get(&["bounds"]);
        let Some(bounds) = parse_bounds(&bounds_raw) else {
            continue;
        };
        let text = get(&["text"]);
        let hint = get(&["hint", "placeholder"]);
        let clickable = get(&["clickable"]) == "true";
        let scrollable = get(&["scrollable"]) == "true";
        if !keep(&text, &hint, clickable, scrollable) {
            continue;
        }
        seq += 1;
        let mut class = get(&["type", "class"]);
        if class.is_empty() {
            class = node.tag_name().name().to_string();
        }
        out.push(Element {
            id: format!("e{seq}"),
            class,
            text,
            hint,
            bounds,
            clickable,
            scrollable,
        });
    }
    Some(out)
}

fn keep(text: &str, hint: &str, clickable: bool, scrollable: bool) -> bool {
    !text.trim().is_empty() || !hint.trim().is_empty() || clickable || scrollable
}

fn parse_json_layout(raw: &str) -> Option<Vec<Element>> {
    let root: serde_json::Value = serde_json::from_str(raw.trim()).ok()?;
    let mut out = Vec::new();
    let mut seq = 0usize;
    walk_json(&root, &mut seq, &mut out);
    Some(out)
}

fn walk_json(node: &serde_json::Value, seq: &mut usize, out: &mut Vec<Element>) {
    let attrs = node.get("attributes").unwrap_or(node);
    let bounds_raw = json_attr(attrs, &["bounds"]);
    if let Some(bounds) = parse_bounds(&bounds_raw) {
        let text = json_attr(attrs, &["text"]);
        let hint = json_attr(attrs, &["hint", "placeholder"]);
        let clickable = json_attr(attrs, &["clickable"]) == "true";
        let scrollable = json_attr(attrs, &["scrollable"]) == "true";
        if keep(&text, &hint, clickable, scrollable) {
            *seq += 1;
            let mut class = json_attr(attrs, &["type", "class"]);
            if class.is_empty() {
                class = "Node".to_string();
            }
            out.push(Element {
                id: format!("e{seq}"),
                class,
                text,
                hint,
                bounds,
                clickable,
                scrollable,
            });
        }
    }
    if let Some(children) = node.get("children").and_then(|c| c.as_array()) {
        for child in children {
            walk_json(child, seq, out);
        }
    }
}

fn json_attr(attrs: &serde_json::Value, names: &[&str]) -> String {
    for n in names {
        if let Some(v) = attrs.get(*n).and_then(|v| v.as_str()) {
            return v.to_string();
        }
    }
    String::new()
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
    fn compact_line_is_compact() {
        let els = parse_layout(XML);
        let line = els[0].compact_line();
        assert!(line.contains("e1") && line.contains("Button"));
    }
}
