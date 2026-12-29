//! 给本机侧栏的单帧预览。与 AI 点击使用的 VisualSession 和元素快照完全分离。

use crate::driver::{layout_command, UiDriver, REMOTE_DUMP_PATH};
use crate::hdc::{Hdc, Transport};
use crate::uitest::{self, Observer};
use crate::{transport, visual::Frame, FailureKind, HmError};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

const COMMAND_SECS: u64 = 3;
const QUIET: Duration = Duration::from_millis(1000);

// 同一 MCP 进程只有一条前台操作流和一条取帧流。部分真机同时执行两条
// uitest 会失败。仅串行化单条 uitest，JPEG 截图、回传和解码均不占用它。
struct UiLane {
    last_foreground: Option<Instant>,
    waiting_for: Option<String>,
    observed: Option<Result<String, HmError>>,
}

static UITEST: Mutex<UiLane> = Mutex::new(UiLane {
    last_foreground: None,
    waiting_for: None,
    observed: None,
});
static OBSERVED: Condvar = Condvar::new();

pub(crate) fn foreground(
    args: &[&str],
    run: impl FnOnce() -> Result<String, HmError>,
) -> Result<String, HmError> {
    let (target, command) = match args {
        ["-t", id, "shell", cmd] => (Some(*id), *cmd),
        ["shell", cmd] => (None, *cmd),
        _ => return run(),
    };
    if !command.starts_with("uitest ") && !command.contains("uitest dumpLayout -p ") {
        return run();
    }
    let mut lane = UITEST.lock().unwrap();
    let result = run();
    lane.last_foreground = Some(Instant::now());
    // 单向交接。只把登记之后、同一端点的新布局交给正在等待的隐私检查。
    // AI 不读取预览的快照，任何输入命令也不会重发。
    if target.is_some()
        && lane.waiting_for.as_deref() == target
        && command == layout_command(REMOTE_DUMP_PATH)
    {
        lane.waiting_for = None;
        lane.observed = Some(result.clone());
        OBSERVED.notify_one();
    }
    result
}

fn privacy_layout(hdc: &Hdc, id: &str, active: &impl Fn() -> bool) -> Result<String, HmError> {
    let mut lane = UITEST.lock().unwrap();
    let start = Instant::now();
    while let Some(wait) = lane
        .last_foreground
        .and_then(|t| QUIET.checked_sub(t.elapsed()))
    {
        if wait.is_zero() || start.elapsed() >= Duration::from_secs(COMMAND_SECS) || !active() {
            break;
        }
        lane.waiting_for = Some(id.to_owned());
        lane = OBSERVED.wait_timeout(lane, wait).unwrap().0;
        lane.waiting_for = None;
        if let Some(fresh) = lane.observed.take() {
            return fresh;
        }
    }
    if !active() {
        return Err(HmError::invalid_action("预览已结束。", "released"));
    }
    let layout = layout_command(REMOTE_DUMP_PATH);
    hdc.direct_for(&["-t", id, "shell", &layout], COMMAND_SECS)
}

pub(crate) fn legacy_capture<T>(run: impl FnOnce() -> T) -> T {
    let _guard = UITEST.lock().unwrap();
    run()
}

#[derive(Default)]
struct Privacy {
    protected: bool,
}

impl Observer for Privacy {
    fn visit<'a>(
        &mut self,
        _: usize,
        get: &dyn Fn(&str) -> Option<&'a str>,
        class: &str,
        _: Option<&str>,
    ) {
        self.protected |= [
            "password",
            "isPassword",
            "sensitive",
            "isSensitive",
            "secure",
            "privacySensitive",
            "isPrivacyMode",
        ]
        .iter()
        .any(|k| matches!(get(k), Some("true" | "1")))
            || [Some(class), get("type"), get("class"), get("inputType")]
                .into_iter()
                .flatten()
                .any(|v| v.to_ascii_lowercase().contains("password"));
    }
}

fn check_layout(raw: &str) -> Result<(), HmError> {
    let mut privacy = Privacy::default();
    let layout = uitest::parse_with(raw, &mut privacy);
    if layout.locked {
        return Err(HmError::device_locked());
    }
    if privacy.protected {
        return Err(HmError::invalid_action("预览已隐藏。", "protected_screen"));
    }
    if layout.elements.is_empty() && layout.screen.is_none() && layout.bundle.is_none() {
        return Err(HmError::uitest_unavailable("无法确认预览画面。"));
    }
    Ok(())
}

/// 只读已核实的同一设备。切换路径、授权失效或用户接管时丢掉本帧。
pub fn capture(
    target: &str,
    owner: &str,
    active: impl Fn() -> bool,
    try_native: &mut bool,
) -> Result<(Transport, Vec<u8>), HmError> {
    let hdc = Hdc::detect()?;
    let (id, route) = transport::preview_route(&hdc, target, owner)?;
    let permitted = || {
        if !active() {
            return Err(HmError::invalid_action("预览已结束。", "released"));
        }
        let raw = privacy_layout(&hdc, &id, &active)?;
        check_layout(&raw)?;
        if !active() {
            return Err(HmError::invalid_action("预览已结束。", "released"));
        }
        Ok(())
    };
    let grab = |command, suffix| {
        let bytes = UiDriver::capture_on(&hdc, Some(&id), command, suffix, Some(COMMAND_SECS))?;
        Frame::decode(&bytes)
    };
    permitted()?;
    let native = if *try_native {
        grab("snapshot_display -f", ".jpeg").ok()
    } else {
        None
    };
    let frame = if let Some(frame) = native {
        frame
    } else {
        if *try_native {
            permitted()?;
        }
        let frame = grab("uitest screenCap -p", ".png")?;
        *try_native = false;
        frame
    };
    let jpeg = frame.jpeg()?;
    // 截图期间可能锁屏或换了持有方。禁止把刚取回的旧图当成新会话的画面。
    permitted()?;
    if transport::preview_route(&hdc, target, owner)? != (id, route) {
        return Err(HmError::new(
            FailureKind::DeviceOffline,
            "预览连接已切换。",
            "等待新画面。",
            "",
        ));
    }
    Ok((route, jpeg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_new_foreground_layout_from_the_same_endpoint_can_supply_a_check() {
        let hdc = Hdc {
            path: "no-executable".into(),
            version: String::new(),
        };
        let dump = layout_command(REMOTE_DUMP_PATH);
        let read = |id: &str, value: &str| {
            foreground(&["-t", id, "shell", &dump], || Ok(value.to_owned())).unwrap()
        };
        assert_eq!(read("phone", "previous"), "previous");
        std::thread::scope(|scope| {
            let check = scope.spawn(|| privacy_layout(&hdc, "phone", &|| true));
            let until = Instant::now() + QUIET;
            while UITEST.lock().unwrap().waiting_for.is_none() {
                assert!(Instant::now() < until);
                std::thread::yield_now();
            }
            assert_eq!(read("other", "foreign"), "foreign");
            assert_eq!(read("phone", "fresh"), "fresh");
            assert_eq!(check.join().unwrap().unwrap(), "fresh");
        });
        let lane = UITEST.lock().unwrap();
        assert!(lane.waiting_for.is_none() && lane.observed.is_none());
    }

    #[test]
    fn require_readable_screen_and_withhold_protected_windows() {
        for layout in [
            "",
            "{",
            r#"<root bundleName="com.ohos.screenlock"/>"#,
            r#"<root bundleName="com.ohos.sceneboard"><Node key="ScreenLockRootComponent"/></root>"#,
            r#"{"attributes":{"bundleName":"app"},"children":[{"type":"Keyguard"}]}"#,
            r#"<root bundleName="app"><Password/></root>"#,
            r#"{"attributes":{"bundleName":"app","isPassword":true}}"#,
            r#"{"bundleName":"app","children":[{"inputType":"NumberPassword"}]}"#,
            r#"<root bundleName="app" privacySensitive="true"/>"#,
        ] {
            assert!(check_layout(layout).is_err(), "{layout}");
        }
        for layout in [
            r#"<root bundleName="app"><Text text="Password"/><Password visible="false"/></root>"#,
            r#"{"bundleName":"app","children":[{"type":"TextInput","password":false}]}"#,
        ] {
            assert!(check_layout(layout).is_ok(), "{layout}");
        }
    }
}
