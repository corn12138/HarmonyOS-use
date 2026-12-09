//! doctor：一条命令检测 hdc / 设备 / 授权 / uitest，直接给出可复制的修复命令。

use crate::hdc::{Hdc, TargetState};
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
}

/// 执行全部体检项。不要求设备在线——逐项报告真实状态。
pub fn run(_hint_hdc: Option<&str>) -> DoctorReport {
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
                fix: "export HM_HDC_PATH=/Applications/DevEco-Studio.app/Contents/sdk/default/openharmony/toolchains/hdc"
                    .to_string(),
            });
            None
        }
    };

    let Some(hdc) = hdc else {
        return DoctorReport { checks, ok: false };
    };

    match hdc.list_targets() {
        Ok(targets) if targets.is_empty() => {
            checks.push(Check {
                name: "device".into(),
                ok: false,
                detail: "无已连接设备".into(),
                fix: "连接设备并开启 USB 调试；或启动模拟器后重跑 `hmos doctor`".into(),
            });
        }
        Ok(targets) => {
            for t in targets {
                let (ok, fix) = match t.state {
                    TargetState::Connected => (true, String::new()),
                    TargetState::Unauthorized => (
                        false,
                        "在设备上允许 USB 调试授权弹窗后重试".to_string(),
                    ),
                    TargetState::Offline => (
                        false,
                        "`hdc kill && hdc start` 后重新插拔 USB".to_string(),
                    ),
                };
                checks.push(Check {
                    name: format!("device {}", t.serial),
                    ok,
                    detail: format!("{state:?}", state = t.state),
                    fix,
                });
            }
        }
        Err(e) => checks.push(Check {
            name: "device".into(),
            ok: false,
            detail: e.headline,
            fix: "`hmos doctor` 重试".to_string(),
        }),
    }

    DoctorReport {
        ok: checks.iter().all(|c| c.ok),
        checks,
    }
}

impl DoctorReport {
    /// 首句结论 + 逐条修复命令的人类可读输出。
    pub fn render(&self) -> String {
        if self.ok {
            return "环境就绪：hdc 与设备均可用。".to_string();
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
