//! UI 注入/读屏驱动：封装 hdc shell 上的 uitest 命令。

use crate::device::{Device, Key};
use crate::error::HmError;
use crate::hdc::Hdc;
use crate::uitest::{self, Element, Layout};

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
        self.read_layout().map(|l| l.elements)
    }

    /// dumpLayout 并解析为完整布局（含前台 bundle 与屏幕尺寸）。
    pub fn read_layout(&self) -> Result<Layout, HmError> {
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
        let layout = uitest::parse_layout_full(&raw);
        if layout.elements.is_empty() {
            return Err(HmError::uitest_unavailable(
                "dumpLayout 无可交互元素（设备可能锁屏或当前页面非 UI）",
            ));
        }
        Ok(layout)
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

impl Device for UiDriver<'_> {
    fn screenshot(&self, local: &std::path::Path) -> Result<(), HmError> {
        self.screen_cap(&local.to_string_lossy())
    }
    fn recent_errors(&self) -> Result<String, HmError> {
        crate::hilog::collect(self.hdc, self.target.as_deref(), 50).map(|r| r.compact())
    }
    fn layout(&self) -> Result<Layout, HmError> {
        self.read_layout()
    }
    fn click(&self, x: i32, y: i32) -> Result<(), HmError> {
        UiDriver::click(self, x, y)
    }
    fn long_click(&self, x: i32, y: i32) -> Result<(), HmError> {
        self.sh(&format!("uitest uiInput longClick {x} {y}")).map(|_| ())
    }
    fn input_text(&self, at: Option<(i32, i32)>, text: &str) -> Result<(), HmError> {
        match at {
            Some((x, y)) => UiDriver::input_text(self, x, y, text),
            None => self
                .sh(&format!("uitest uiInput text {}", shell_quote(text)))
                .map(|_| ()),
        }
    }
    fn swipe(&self, from: (i32, i32), to: (i32, i32), speed: i32) -> Result<(), HmError> {
        UiDriver::swipe(self, from.0, from.1, to.0, to.1, speed)
    }
    fn key(&self, key: Key) -> Result<(), HmError> {
        match key {
            Key::Back => self.key_back(),
            Key::Home => self.key_home(),
        }
    }
    fn launch(&self, bundle: &str, ability: &str) -> Result<(), HmError> {
        let out = self.sh(&format!(
            "aa start -a {} -b {}",
            shell_quote(ability),
            shell_quote(bundle)
        ))?;
        // aa 失败时退出码仍可能为 0，只能看输出文案。
        if out.to_ascii_lowercase().contains("error") || out.contains("失败") {
            return Err(HmError::new(
                crate::error::FailureKind::StartFailed,
                format!("启动 {bundle}/{ability} 失败。"),
                "确认应用已安装（`hdc shell bm dump -n <bundle>`）且 ability 名正确。",
                out.trim().to_string(),
            ));
        }
        Ok(())
    }
}

/// 最小 shell 转义：单引号包裹，内部单引号拆开转义。
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}
