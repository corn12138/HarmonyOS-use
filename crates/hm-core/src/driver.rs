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

    fn ui_input(&self, action: &str) -> Result<(), HmError> {
        let out = self.sh(&format!("uitest uiInput {action}"))?;
        let failed = out.lines().any(|line| {
            let line = line.trim().to_ascii_lowercase();
            ["error", "[error]", "usage:", "invalid ", "unknown ", "failed"]
                .iter()
                .any(|prefix| line.starts_with(prefix))
        });
        if failed {
            // 部分系统在输入出错时返回 0，诊断也可能回显键入的文本。
            return Err(HmError::outcome_unknown("uitest 返回输入错误，请先读屏核实。"));
        }
        Ok(())
    }

    /// dumpLayout 并解析为紧凑元素列表。
    pub fn elements(&self) -> Result<Vec<Element>, HmError> {
        self.read_layout().map(|l| l.elements)
    }

    pub fn app_info(&self, bundle: Option<&str>) -> Result<crate::apps::AppInfo, HmError> {
        let foreground;
        let name = match bundle {
            Some(name) => name,
            None => {
                foreground = self.read_layout()?.bundle.ok_or_else(|| {
                    HmError::invalid_action("界面没有返回前台包名。", "请显式传入 bundle。")
                })?;
                &foreground
            }
        };
        crate::apps::info(self.hdc, self.target.as_deref(), name)
    }

    /// dumpLayout 并解析为完整布局（含前台 bundle 与屏幕尺寸）。
    pub fn read_layout(&self) -> Result<Layout, HmError> {
        let raw = self.sh(&layout_command(REMOTE_DUMP_PATH)).map_err(|e| {
            if matches!(
                e.kind,
                crate::error::FailureKind::HdcCmdFailed | crate::error::FailureKind::HdcMissing
            ) {
                HmError::uitest_unavailable(e.detail)
            } else {
                e
            }
        })?;
        let layout = uitest::parse_layout_full(&raw);
        if layout.locked {
            return Err(HmError::device_locked());
        }
        if layout.elements.is_empty() && layout.screen.is_none() && layout.bundle.is_none() {
            return Err(HmError::uitest_unavailable(
                "dumpLayout 无可交互元素（设备可能锁屏或当前页面非 UI）",
            ));
        }
        Ok(layout)
    }

    /// 按坐标点击。
    pub fn click(&self, x: i32, y: i32) -> Result<(), HmError> {
        self.ui_input(&format!("click {x} {y}"))
    }

    /// 点击聚焦后向输入框注入文本（文本安全转义）。
    pub fn input_text(&self, x: i32, y: i32, text: &str) -> Result<(), HmError> {
        // inputText 本身会点击给定坐标取得焦点，再点一次可能把输入框内的光标移走。
        self.ui_input(&format!("inputText {x} {y} {}", shell_quote(text)))
    }

    pub fn key_back(&self) -> Result<(), HmError> {
        self.ui_input("keyEvent Back")
    }

    pub fn key_home(&self) -> Result<(), HmError> {
        self.ui_input("keyEvent Home")
    }

    pub fn swipe(&self, x1: i32, y1: i32, x2: i32, y2: i32, speed: i32) -> Result<(), HmError> {
        self.ui_input(&format!("swipe {x1} {y1} {x2} {y2} {speed}"))
    }

    /// 截图并拉取到本地（默认不截图，仅树无法判断时按需调用）。
    pub fn screen_cap(&self, local_path: &str) -> Result<(), HmError> {
        let png = self.screenshot_png(crate::screenshot::ScreenshotOptions::default())?;
        crate::screenshot::save(std::path::Path::new(local_path), &png)
    }

    pub fn screenshot_png(
        &self,
        options: crate::screenshot::ScreenshotOptions,
    ) -> Result<Vec<u8>, HmError> {
        options.validate()?;
        options.render(self.capture_png()?)
    }

    pub fn capture_png(&self) -> Result<Vec<u8>, HmError> {
        self.capture_file("uitest screenCap -p", ".png")
    }

    pub fn visual_frame(&self, try_native: &mut bool) -> Result<crate::visual::Frame, HmError> {
        // snapshot_display 在设备上编码 JPEG。旧系统缺少此命令时，沿用已验证的 PNG 截屏路径。
        if *try_native {
            let native = self.capture_file("snapshot_display -f", ".jpeg")
                .and_then(|bytes| crate::visual::Frame::decode(&bytes));
            if let Ok(frame) = native {
                return Ok(frame);
            }
        }
        let frame = crate::visual::Frame::decode(&self.capture_png()?)?;
        *try_native = false;
        Ok(frame)
    }

    fn capture_file(&self, command: &str, suffix: &str) -> Result<Vec<u8>, HmError> {
        if let Some(pair) = crate::transport::Pair::for_target(self.target.as_deref())? {
            // 截图、回传和清理必须走同一路径。断线重取时换随机文件名。
            pair.with_route(self.hdc, true, |id| {
                Self::capture_on(self.hdc, Some(id), command, suffix, None)
            })
        } else {
            Self::capture_on(self.hdc, self.target.as_deref(), command, suffix, None)
        }
    }

    pub(crate) fn capture_on(
        hdc: &Hdc,
        target: Option<&str>,
        command: &str,
        suffix: &str,
        timeout_secs: Option<u64>,
    ) -> Result<Vec<u8>, HmError> {
        let temp = tempfile::Builder::new()
            .prefix("hmos-")
            .suffix(suffix)
            .tempfile()
            .map_err(HmError::from_io)?;
        // 文件名由宿主机随机创建；并发截图及失败重试都不会读取上一次的图片。
        let filename = temp.path().file_name().unwrap().to_string_lossy();
        let remote = format!("/data/local/tmp/{filename}");
        let capture = format!("{command} {remote}");
        let remove = format!("rm -f {remote}");
        let local = temp.path().to_string_lossy();
        let run = |args: &[&str]| {
            let mut cmd = Vec::new();
            if let Some(id) = target {
                cmd.extend(["-t", id]);
            }
            cmd.extend_from_slice(args);
            match timeout_secs {
                Some(secs) if args == ["shell", capture.as_str()] && command.starts_with("uitest ") => {
                    crate::preview::legacy_capture(|| hdc.direct_for(&cmd, secs))
                }
                Some(secs) => hdc.direct_for(&cmd, secs),
                None => hdc.direct(&cmd),
            }
        };
        let received = run(&["shell", &capture])
            .and_then(|_| run(&["file", "recv", &remote, &local]));
        let _ = run(&["shell", &remove]);
        received?;
        std::fs::read(temp.path()).map_err(HmError::from_io)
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
        self.ui_input(&format!("longClick {x} {y}"))
    }
    fn input_text(&self, at: Option<(i32, i32)>, text: &str) -> Result<(), HmError> {
        match at {
            Some((x, y)) => UiDriver::input_text(self, x, y, text),
            None => self.ui_input(&format!("text {}", shell_quote(text))),
        }
    }
    fn swipe(&self, from: (i32, i32), to: (i32, i32), speed: i32) -> Result<(), HmError> {
        UiDriver::swipe(self, from.0, from.1, to.0, to.1, speed)
    }
    fn key(&self, key: Key) -> Result<(), HmError> {
        match key {
            Key::Back => self.key_back(),
            Key::Home => self.key_home(),
            Key::Enter => self.ui_input("keyEvent 2054"),
            Key::Recents => self.ui_input("keyEvent 2210"),
        }
    }
    fn stop(&self, bundle: &str) -> Result<(), HmError> {
        let out = self.sh(&format!("aa force-stop {}", shell_quote(bundle)))?;
        let status = out.trim().to_ascii_lowercase();
        if status.contains("force stop process successfully") {
            return Ok(());
        }
        if status.starts_with("error:") || status.contains("failed to force stop") {
            return Err(HmError::new(
                crate::FailureKind::StopFailed,
                format!("系统拒绝停止 {bundle}。"),
                "检查包名和系统进程限制。",
                out.trim(),
            ));
        }
        Err(HmError::outcome_unknown("aa 未确认停止结果。"))
    }
    fn main_ability(&self, bundle: &str) -> Result<String, HmError> {
        crate::apps::info(self.hdc, self.target.as_deref(), bundle)?.ability.ok_or_else(|| {
            HmError::new(
                crate::FailureKind::StartFailed,
                format!("{bundle} 没有可识别的启动入口。"),
                "用 hmos app-info 检查入口，或显式指定 ability。",
                "",
            )
        })
    }
    fn launch(&self, bundle: &str, ability: &str) -> Result<(), HmError> {
        let out =
            self.sh(&format!("aa start -a {} -b {}", shell_quote(ability), shell_quote(bundle)))?;
        // aa 失败时退出码仍可能为 0，只能看输出文案。
        let status = out.trim().to_ascii_lowercase();
        if status.contains("10106101") || status.contains("placed in the queue") {
            return Err(HmError::outcome_unknown("启动请求已排队，请先核实前台应用。"));
        }
        if status.starts_with("error")
            || status.contains("error:")
            || status.contains("failed")
            || out.contains("失败")
        {
            return Err(HmError::new(
                crate::error::FailureKind::StartFailed,
                format!("启动 {bundle}/{ability} 失败。"),
                "确认应用已安装（`hdc shell bm dump -n <bundle>`）且 ability 名正确。",
                out.trim().to_string(),
            ));
        }
        if status.contains("start ability successfully") || out.contains("启动成功") {
            Ok(())
        } else {
            Err(HmError::outcome_unknown("aa 未确认启动结果，请先核实前台应用。"))
        }
    }
}

pub(crate) fn layout_command(prefix: &str) -> String {
    // 真机会把保存提示写到 stdout。只回传本次 dump 的文件，避免并发读屏串用快照。
    let template = shell_quote(&format!("{prefix}.XXXXXX"));
    format!(
        r#"layout=$(mktemp {template}) || exit 1
trap 'rm -f "$layout"' 0
uitest dumpLayout -p "$layout" >/dev/null && cat "$layout""#
    )
}

/// 最小 shell 转义：单引号包裹，内部单引号拆开转义。
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn dump_returns_only_the_current_document() {
        let prefix = std::env::temp_dir().join(format!("hmos dump {}", std::process::id()));
        let dump = layout_command(prefix.to_str().unwrap());
        let fake_uitest = r#"uitest() {
            printf '%s\n' 'DumpLayout saved to:'"$3"
            printf '%s' '{"attributes":{"text":"OK","bounds":"[0,0][10,20]"}}' > "$3"
        }"#;
        let output =
            Command::new("sh").args(["-c", &format!("{fake_uitest}\n{dump}")]).output().unwrap();
        assert!(output.status.success());
        let layout = uitest::parse_layout_full(std::str::from_utf8(&output.stdout).unwrap());
        assert_eq!(layout.elements[0].text, "OK");
        assert_eq!(layout.screen, Some((10, 20)));
    }
}
