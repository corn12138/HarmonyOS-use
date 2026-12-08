//! UI 注入/读屏驱动：封装 hdc shell 上的 uitest 命令。

use crate::error::{FailureKind, HmError};
use crate::hdc::Hdc;
use crate::uitest::{self, Element};

pub const REMOTE_DUMP_PATH: &str = "/data/local/tmp/hm_layout";
pub const REMOTE_CAP_PATH: &str = "/data/local/tmp/hm_screen.png";

/// 读屏 + 注入驱动（target 为 None 时用默认设备）。
pub struct UiDriver<'a> {
    pub hdc: &'a Hdc,
    pub target: Option<String>,
}

impl<'a> UiDriver<'a> {
    pub fn new(hdc: &'a Hdc, target: Option<&str>) -> UiDriver<'a> {
        UiDriver {
            hdc,
            target: target.map(str::to_string),
        }
    }

    fn sh(&self, cmd: &str) -> Result<String, HmError> {
        self.hdc.shell(self.target.as_deref(), cmd)
    }

    /// dumpLayout 并解析为紧凑元素列表。
    pub fn elements(&self) -> Result<Vec<Element>, HmError> {
        let raw = self
            .sh(&format!(
                "uitest dumpLayout -p {REMOTE_DUMP_PATH} && cat {REMOTE_DUMP_PATH}"
            ))
            .map_err(|e| {
                if matches!(
                    e.kind,
                    crate::error::FailureKind::HdcCmdFailed
                        | crate::error::FailureKind::HdcMissing
                ) {
                    HmError::uitest_unavailable(e.detail)
                } else {
                    e
                }
            })?;
        let els = uitest::parse_layout(&raw);
        if els.is_empty() {
            return Err(HmError::uitest_unavailable(
                "dumpLayout 无可交互元素（设备可能锁屏或当前页面非 UI）",
            ));
        }
        Ok(els)
    }

    /// 按坐标点击。
    pub fn click(&self, x: i32, y: i32) -> Result<(), HmError> {
        self.sh(&format!("uitest uiInput click {x} {y}")).map(|_| ())
    }

    /// 点击聚焦后向输入框注入文本（文本安全转义）。
    pub fn input_text(&self, x: i32, y: i32, text: &str) -> Result<(), HmError> {
        self.click(x, y)?;
        self.sh(&format!(
            "uitest uiInput inputText {x} {y} {}",
            shell_quote(text)
        ))
        .map(|_| ())
    }

    pub fn key_back(&self) -> Result<(), HmError> {
        self.sh("uitest uiInput keyEvent Back").map(|_| ())
    }

    pub fn key_home(&self) -> Result<(), HmError> {
        self.sh("uitest uiInput keyEvent Home").map(|_| ())
    }

    pub fn swipe(&self, x1: i32, y1: i32, x2: i32, y2: i32, speed: i32) -> Result<(), HmError> {
        self.sh(&format!("uitest uiInput swipe {x1} {y1} {x2} {y2} {speed}"))
            .map(|_| ())
    }

    /// 截图并拉取到本地（默认不截图，仅树无法判断时按需调用）。
    pub fn screen_cap(&self, local_path: &str) -> Result<(), HmError> {
        self.sh(&format!("uitest screenCap -p {REMOTE_CAP_PATH}"))?;
        self.hdc
            .file_recv(self.target.as_deref(), REMOTE_CAP_PATH, local_path)
    }
}

/// 最小 shell 转义：单引号包裹，内部单引号拆开转义。
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}
