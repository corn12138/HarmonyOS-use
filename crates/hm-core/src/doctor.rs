//! doctor：一条命令检测 hdc / 设备 / 授权 / uitest，直接给出可复制的修复命令。

use crate::hdc::{Hdc, TargetState, Transport};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    pub detail: String,
    /// 可直接复制的修复命令（ok 时为空）。
    pub fix: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub checks: Vec<Check>,
    pub target: Option<String>,
    pub transport: Option<Transport>,
}

/// 执行全部体检项。不要求设备在线——逐项报告真实状态。
pub fn run(target: Option<&str>) -> DoctorReport {
    let mut checks = Vec::new();

    let hdc = match Hdc::detect() {
        Ok(h) => {
            checks.push(Check {
                name: "hdc".into(),
                ok: true,
                detail: format!("{} ({})", h.path.display(), h.version),
                fix: String::new(),
            });
            Some(h)
        }
        Err(e) => {
            checks.push(Check {
                name: "hdc".into(),
                ok: false,
                detail: e.detail,
                fix: e.next_step,
            });
            None
        }
    };

    let Some(hdc) = hdc else {
        return DoctorReport { checks, ok: false, target: None, transport: None };
    };

    let mut transport = None;
    let selected = hdc.list_targets().and_then(|targets| {
        if crate::transport::Pair::for_target(target)?.is_some() {
            let (id, route) = hdc.select_route(target, &targets)?;
            transport = Some(route);
            checks.push(Check {
                name: "device".into(),
                ok: true,
                detail: if route == Transport::Usb { "USB" } else { "Wi-Fi" }.into(),
                fix: String::new(),
            });
            return Ok(id);
        }
        for t in targets.iter().filter(|t| target.is_none_or(|id| id == t.serial)) {
            let fix = match t.state {
                TargetState::Connected => "",
                TargetState::Unauthorized => "解锁手机并确认 USB 调试授权",
                TargetState::Offline => "重新连接设备后运行 hmos doctor",
            };
            checks.push(Check {
                name: format!("device {}", t.serial),
                ok: fix.is_empty(),
                detail: format!("{:?}", t.state),
                fix: fix.into(),
            });
        }
        let (id, route) = hdc.select_route(target, &targets)?;
        transport = Some(route);
        Ok(id)
    });
    let selected = match selected {
        Ok(id) => {
            // 传输已连接时再读一次布局，区分设备可见与 UI 自动化真正可用。
            match crate::driver::UiDriver::new(&hdc, Some(&id)).read_layout() {
                Ok(layout) => {
                    let locked = matches!(
                        layout.bundle.as_deref(),
                        Some("com.ohos.screenlock" | "com.huawei.hmos.screenlock")
                    );
                    checks.push(Check {
                        name: "uitest".into(),
                        ok: !locked,
                        detail: if locked {
                            "当前是锁屏界面".into()
                        } else {
                            format!("已读取 {} 个元素", layout.elements.len())
                        },
                        fix: if locked {
                            "解锁手机后运行 hmos doctor".into()
                        } else {
                            String::new()
                        },
                    });
                }
                Err(e) => checks.push(Check {
                    name: "uitest".into(),
                    ok: false,
                    detail: e.detail,
                    fix: e.next_step,
                }),
            }
            Some(id)
        }
        Err(e) => {
            checks.push(Check {
                name: "target".into(),
                ok: false,
                detail: if e.detail.is_empty() {
                    e.headline
                } else {
                    format!("{} {}", e.headline, e.detail)
                },
                fix: e.next_step,
            });
            None
        }
    };
    DoctorReport { ok: checks.iter().all(|c| c.ok), checks, target: selected, transport }
}

impl DoctorReport {
    /// 首句结论 + 逐条修复命令的人类可读输出。
    pub fn render(&self) -> String {
        if self.ok {
            let route = match self.transport {
                Some(Transport::Usb) => "USB",
                Some(Transport::Tcp) => "TCP",
                _ => "hdc",
            };
            return format!("环境就绪，{route} 已连接，设备读屏成功。");
        }
        let mut out = String::from("环境未就绪，按顺序执行以下修复：\n");
        for c in &self.checks {
            if !c.ok {
                out.push_str(&format!("- [{}] {} → {}\n", c.name, c.detail, c.fix));
            }
        }
        out
    }
}
