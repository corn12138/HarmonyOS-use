//! 设备抽象：会话与批处理只依赖这个 trait，真机走 `UiDriver`，单测走 `FakeDevice`。

use crate::error::HmError;
use crate::uitest::Layout;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Back,
    Home,
    Enter,
    Recents,
}

pub trait Device {
    /// 读屏。失败只说明「读不到」，不代表设备上发生了什么。
    fn layout(&self) -> Result<Layout, HmError>;
    fn click(&self, x: i32, y: i32) -> Result<(), HmError>;
    fn long_click(&self, x: i32, y: i32) -> Result<(), HmError>;
    /// 有坐标时先聚焦再输入；无坐标时输入到当前焦点。
    fn input_text(&self, at: Option<(i32, i32)>, text: &str) -> Result<(), HmError>;
    fn swipe(&self, from: (i32, i32), to: (i32, i32), speed: i32) -> Result<(), HmError>;
    fn key(&self, key: Key) -> Result<(), HmError>;
    fn stop(&self, _bundle: &str) -> Result<(), HmError> {
        Err(HmError::new(
            crate::FailureKind::StopFailed,
            "设备后端不支持停止应用。",
            "检查 hmos capabilities。",
            "",
        ))
    }
    fn main_ability(&self, _bundle: &str) -> Result<String, HmError> {
        Ok("EntryAbility".into())
    }
    fn launch(&self, bundle: &str, ability: &str) -> Result<(), HmError>;
    /// 截图保存到本机路径。
    fn screenshot(&self, local: &std::path::Path) -> Result<(), HmError>;
    /// 最近的错误日志与崩溃栈（紧凑文本），用于失败现场。
    fn recent_errors(&self) -> Result<String, HmError>;
}

#[cfg(test)]
pub mod fake {
    //! 脚本化假设备：按顺序返回预置布局，并记录收到的每条输入。

    use super::*;
    use crate::uitest::Element;
    use std::cell::RefCell;

    pub struct FakeDevice {
        /// 每次 layout() 弹出一个；只剩最后一个时保持不变。
        pub layouts: RefCell<Vec<Layout>>,
        pub sent: RefCell<Vec<String>>,
        /// 第 N 条输入（从 0 计）返回错误，模拟断线。
        pub fail_input_at: Option<usize>,
    }

    impl FakeDevice {
        pub fn new(layouts: Vec<Layout>) -> Self {
            FakeDevice { layouts: RefCell::new(layouts), sent: RefCell::new(vec![]), fail_input_at: None }
        }

        fn record(&self, s: String) -> Result<(), HmError> {
            let idx = self.sent.borrow().len();
            self.sent.borrow_mut().push(s);
            if self.fail_input_at == Some(idx) {
                return Err(HmError::outcome_unknown("fake: connection lost"));
            }
            Ok(())
        }
    }

    pub fn el(id: &str, class: &str, text: &str, bounds: (i32, i32, i32, i32)) -> Element {
        Element {
            id: id.into(),
            class: class.into(),
            text: text.into(),
            hint: String::new(),
            description: String::new(),
            identifier: String::new(),
            window_bundle: None,
            bounds,
            clickable: true,
            scrollable: false,
        }
    }

    pub fn layout(bundle: &str, elements: Vec<Element>) -> Layout {
        Layout { bundle: Some(bundle.into()), screen: Some((1000, 2000)), elements, locked: false }
    }

    impl Device for FakeDevice {
        fn layout(&self) -> Result<Layout, HmError> {
            let mut ls = self.layouts.borrow_mut();
            if ls.len() > 1 {
                Ok(ls.remove(0))
            } else {
                ls.first().cloned().ok_or_else(|| HmError::uitest_unavailable("fake: empty"))
            }
        }
        fn click(&self, x: i32, y: i32) -> Result<(), HmError> {
            self.record(format!("click {x} {y}"))
        }
        fn long_click(&self, x: i32, y: i32) -> Result<(), HmError> {
            self.record(format!("longClick {x} {y}"))
        }
        fn input_text(&self, at: Option<(i32, i32)>, text: &str) -> Result<(), HmError> {
            self.record(format!("text {at:?} {text}"))
        }
        fn swipe(&self, from: (i32, i32), to: (i32, i32), speed: i32) -> Result<(), HmError> {
            self.record(format!("swipe {from:?} {to:?} {speed}"))
        }
        fn key(&self, key: Key) -> Result<(), HmError> {
            self.record(format!("key {key:?}"))
        }
        fn main_ability(&self, _bundle: &str) -> Result<String, HmError> {
            Ok("AppAbility".into())
        }
        fn launch(&self, bundle: &str, ability: &str) -> Result<(), HmError> {
            self.record(format!("launch {bundle}/{ability}"))
        }
        fn screenshot(&self, local: &std::path::Path) -> Result<(), HmError> {
            std::fs::write(local, b"fake-png").map_err(HmError::from_io)
        }
        fn recent_errors(&self) -> Result<String, HmError> {
            Ok("fake: no errors".into())
        }
    }
}
