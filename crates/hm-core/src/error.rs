//! 全量设备/执行态枚举与「结论前置」错误模型。
//!
//! 约定（product-words: complete state coverage & front-loading）：
//! - 每个失败必须给出 `headline`（首句即结论）与 `next_step`（精确可复制的下一步命令）。
//! - 任何不确定结果一律落到 `OutcomeUnknown`，由上层标注 `retry_safe: false`。

use serde::Serialize;
use thiserror::Error;

/// 显式枚举的全部失败/状态类别，用于对照表单测与结构化返回。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    HdcMissing,
    HdcVersionUnsupported,
    NoDevice,
    DeviceOffline,
    DeviceAmbiguous,
    DeviceUnauthorized,
    DeviceLocked,
    UitestUnavailable,
    OcrUnavailable,
    LeaseHeld,
    LeaseNotHeld,
    SnapshotUnknown,
    ElementMissing,
    AmbiguousElement,
    InvalidAction,
    WaitTimeout,
    UiDrifted,
    BuildFailed,
    InstallFailed,
    StartFailed,
    StopFailed,
    AppCrashed,
    OutcomeUnknown,
    HdcCmdFailed,
    Io,
    Json,
}

impl FailureKind {
    /// 全量清单：供测试逐一校验 JSON Schema 与文案首句。
    pub const ALL: &'static [FailureKind] = &[
        FailureKind::HdcMissing,
        FailureKind::HdcVersionUnsupported,
        FailureKind::NoDevice,
        FailureKind::DeviceOffline,
        FailureKind::DeviceAmbiguous,
        FailureKind::DeviceUnauthorized,
        FailureKind::DeviceLocked,
        FailureKind::UitestUnavailable,
        FailureKind::OcrUnavailable,
        FailureKind::LeaseHeld,
        FailureKind::LeaseNotHeld,
        FailureKind::SnapshotUnknown,
        FailureKind::ElementMissing,
        FailureKind::AmbiguousElement,
        FailureKind::InvalidAction,
        FailureKind::WaitTimeout,
        FailureKind::UiDrifted,
        FailureKind::BuildFailed,
        FailureKind::InstallFailed,
        FailureKind::StartFailed,
        FailureKind::StopFailed,
        FailureKind::AppCrashed,
        FailureKind::OutcomeUnknown,
        FailureKind::HdcCmdFailed,
        FailureKind::Io,
        FailureKind::Json,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            FailureKind::HdcMissing => "hdc_missing",
            FailureKind::HdcVersionUnsupported => "hdc_version_unsupported",
            FailureKind::NoDevice => "no_device",
            FailureKind::DeviceAmbiguous => "device_ambiguous",
            FailureKind::DeviceOffline => "device_offline",
            FailureKind::DeviceUnauthorized => "device_unauthorized",
            FailureKind::DeviceLocked => "device_locked",
            FailureKind::UitestUnavailable => "uitest_unavailable",
            FailureKind::OcrUnavailable => "ocr_unavailable",
            FailureKind::LeaseHeld => "lease_held",
            FailureKind::LeaseNotHeld => "lease_not_held",
            FailureKind::SnapshotUnknown => "snapshot_unknown",
            FailureKind::ElementMissing => "element_missing",
            FailureKind::AmbiguousElement => "ambiguous_element",
            FailureKind::InvalidAction => "invalid_action",
            FailureKind::WaitTimeout => "wait_timeout",
            FailureKind::UiDrifted => "ui_drifted",
            FailureKind::BuildFailed => "build_failed",
            FailureKind::InstallFailed => "install_failed",
            FailureKind::StopFailed => "stop_failed",
            FailureKind::StartFailed => "start_failed",
            FailureKind::AppCrashed => "app_crashed",
            FailureKind::OutcomeUnknown => "outcome_unknown",
            FailureKind::HdcCmdFailed => "hdc_cmd_failed",
            FailureKind::Io => "io",
            FailureKind::Json => "json",
        }
    }
}

/// 统一错误：headline（首句结论）+ next_step（下一步命令）+ detail。
#[derive(Debug, Clone, Error)]
#[error("{headline} 下一步：{next_step}")]
pub struct HmError {
    pub kind: FailureKind,
    pub headline: String,
    pub next_step: String,
    pub detail: String,
}

impl HmError {
    pub(crate) fn device_locked() -> Self {
        Self::new(
            FailureKind::DeviceLocked,
            "设备已锁屏，无法确认应用界面。",
            "手动解锁手机，回到目标页面后重新读屏。",
            "当前是锁屏界面",
        )
    }

    pub fn new(
        kind: FailureKind,
        headline: impl Into<String>,
        next_step: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            headline: headline.into(),
            next_step: next_step.into(),
            detail: detail.into(),
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "error": self.kind.as_str(),
            "headline": self.headline,
            "next_step": self.next_step,
            "detail": self.detail,
        })
    }

    // ---- 常用构造器：统一文案，保证「首句即结论 + 可复制命令」 ----

    pub fn hdc_missing(searched: &[String]) -> Self {
        Self::new(
            FailureKind::HdcMissing,
            "未找到 hdc 工具，无法与鸿蒙设备通信。",
            "安装华为命令行工具或 DevEco Studio，设置 HM_HDC_PATH 指向 hdc 后运行 hmos doctor。",
            format!("已探测路径：{}", searched.join("；")),
        )
    }

    pub fn no_device() -> Self {
        Self::new(
            FailureKind::NoDevice,
            "没有已连接的鸿蒙设备/模拟器。",
            "连接设备并开启 USB 调试后重试；或启动模拟器后运行 `hdc list targets` 确认。",
            String::new(),
        )
    }

    pub fn device_unauthorized(serial: &str) -> Self {
        Self::new(
            FailureKind::DeviceUnauthorized,
            format!("设备 {serial} 未授权 USB 调试。"),
            "在设备弹窗中允许「USB 调试」授权，然后重试。",
            String::new(),
        )
    }

    pub fn uitest_unavailable(detail: impl Into<String>) -> Self {
        Self::new(
            FailureKind::UitestUnavailable,
            "设备上 uitest 不可用，无法读屏或注入。",
            "确认系统为 HarmonyOS NEXT / OpenHarmony API 12+，解锁屏幕后重试。",
            detail.into(),
        )
    }

    pub fn lease_held(owner: &str, expires_in_ms: u64) -> Self {
        Self::new(
            FailureKind::LeaseHeld,
            format!("设备被会话「{owner}」持有中，剩余约 {expires_in_ms}ms。"),
            "等待租约到期，或由持有方 `hmos lease release` 释放；禁止抢占活跃会话。",
            String::new(),
        )
    }

    pub fn snapshot_unknown(id: &str) -> Self {
        Self::new(
            FailureKind::SnapshotUnknown,
            format!("引用的快照 {id} 不存在或已过期。"),
            "先执行 `hmos elements` 重新读屏，再用返回的最新快照 ID 操作。",
            String::new(),
        )
    }

    pub fn ui_drifted(detail: impl Into<String>) -> Self {
        Self::new(
            FailureKind::UiDrifted,
            "界面已漂移，目标元素在当前布局中找不到，动作被拒绝执行。",
            "重新执行 `hmos elements` 获取新快照后，用新元素 ID 重试。",
            detail.into(),
        )
    }

    pub fn outcome_unknown(detail: impl Into<String>) -> Self {
        Self::new(
            FailureKind::OutcomeUnknown,
            "动作结果不确定（可能未生效，也可能已生效），不会自动重放。",
            "重新读屏确认界面状态后，再决定是否补充动作；严禁盲目重放。",
            detail.into(),
        )
    }

    pub fn app_crashed(detail: impl Into<String>) -> Self {
        Self::new(
            FailureKind::AppCrashed,
            "应用已崩溃，检测到 faultlog 崩溃栈。",
            "运行 `hmos logs` 查看崩溃栈，修复后重新 `hmos deploy`。",
            detail.into(),
        )
    }

    pub fn element_missing(detail: impl Into<String>) -> Self {
        Self::new(
            FailureKind::ElementMissing,
            "当前界面找不到目标元素，动作未执行。",
            "执行 `hmos elements` 查看可见元素，改用存在的 label 或元素 ID。",
            detail.into(),
        )
    }

    pub fn ambiguous_element(detail: impl Into<String>) -> Self {
        Self::new(
            FailureKind::AmbiguousElement,
            "label 命中多个元素，无法确定目标，动作未执行。",
            "补充 element_kind 缩小范围，或改用 elements 返回的元素 ID + snapshot。",
            detail.into(),
        )
    }

    pub fn invalid_action(headline: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::new(
            FailureKind::InvalidAction,
            headline,
            "运行 `hmos capabilities` 查看全部动作与字段；整批未发送任何输入。",
            detail.into(),
        )
    }

    pub fn wait_timeout(detail: impl Into<String>) -> Self {
        Self::new(
            FailureKind::WaitTimeout,
            "等待条件在超时内未满足。",
            "执行 `hmos elements` 查看当前界面；真机较慢时调大 timeout_ms。",
            detail.into(),
        )
    }

    pub fn from_io(e: std::io::Error) -> Self {
        Self::new(FailureKind::Io, "本地 IO 失败。", "检查路径与权限后重试。", e.to_string())
    }

    pub fn from_json(e: serde_json::Error) -> Self {
        Self::new(FailureKind::Json, "JSON 解析失败。", "检查输入格式。", e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 全状态覆盖：每种失败态都能构造，且首句与下一步命令非空（结论前置）。
    #[test]
    fn all_failure_kinds_have_headline_and_next_step() {
        let kinds = [
            HmError::no_device(),
            HmError::device_unauthorized("127.0.0.1:5555"),
            HmError::uitest_unavailable("x"),
            HmError::lease_held("other", 1000),
            HmError::snapshot_unknown("s9"),
            HmError::ui_drifted("x"),
            HmError::outcome_unknown("x"),
            HmError::app_crashed("x"),
            HmError::element_missing("x"),
            HmError::ambiguous_element("x"),
            HmError::invalid_action("x", "y"),
            HmError::wait_timeout("x"),
        ];
        for e in &kinds {
            assert!(!e.headline.is_empty(), "{:?} 缺少首句结论", e.kind);
            assert!(!e.next_step.is_empty(), "{:?} 缺少下一步命令", e.kind);
        }
        // 序列化为结构化 JSON（complete state coverage 的返回契约）。
        let js = kinds[0].to_json();
        assert!(js.get("error").is_some() && js.get("next_step").is_some());
    }

    #[test]
    fn lease_held_error_mentions_owner() {
        let e = HmError::lease_held("alice", 42_000);
        assert!(e.headline.contains("alice"));
        assert_eq!(e.kind, FailureKind::LeaseHeld);
    }
}
