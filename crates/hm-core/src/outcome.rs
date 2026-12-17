//! 动作结果语义：Applied / Rejected / Unknown + retry_safe + 增量观测。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// 确定已生效。
    Applied,
    /// 确定被拒绝（防呆规则拦截，未对设备做任何注入）。
    Rejected,
    /// 不确定（断线/超时/进程异常）。调用方必须先读屏确认，禁止重放。
    Unknown,
}

/// 单个动作返回值：`sensible defaults` —— 变更动作自带增量 UI 观测。
#[derive(Debug, Clone, Serialize)]
pub struct ActionResult {
    pub action: String,
    pub outcome: Outcome,
    pub retry_safe: bool,
    pub headline: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observation: Option<Observation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<serde_json::Value>,
}

/// 增量 UI 观测：动作后自动重读屏，报告新增/消失的元素与最新快照 ID。
#[derive(Debug, Clone, Serialize)]
pub struct Observation {
    pub snapshot: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundle: Option<String>,
    pub element_count: usize,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub elements: Vec<crate::uitest::Element>,
}

impl ActionResult {
    /// outcome 的人类可读名（applied/rejected/unknown）。
    pub fn outcome_dbg(&self) -> &'static str {
        match self.outcome {
            Outcome::Applied => "applied",
            Outcome::Rejected => "rejected",
            Outcome::Unknown => "unknown",
        }
    }

    pub fn applied(action: &str, headline: impl Into<String>, observation: Option<Observation>) -> Self {
        Self {
            action: action.to_string(),
            outcome: Outcome::Applied,
            retry_safe: true,
            headline: headline.into(),
            observation,
            error: None,
        }
    }

    pub fn rejected(
        action: &str,
        headline: impl Into<String>,
        error: serde_json::Value,
    ) -> Self {
        Self {
            action: action.to_string(),
            outcome: Outcome::Rejected,
            retry_safe: false,
            headline: headline.into(),
            observation: None,
            error: Some(error),
        }
    }

    /// 不确定结果：严格 retry_safe = false，绝不静默重放。
    pub fn unknown(action: &str, err: &crate::error::HmError) -> Self {
        Self {
            action: action.to_string(),
            outcome: Outcome::Unknown,
            retry_safe: false,
            headline: err.headline.clone(),
            observation: None,
            error: Some(err.to_json()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::HmError;

    #[test]
    fn unknown_is_never_retry_safe() {
        let err = HmError::outcome_unknown("hdc 连接中断");
        let res = ActionResult::unknown("tap", &err);
        assert!(!res.retry_safe, "不确定结果绝不允许重放");
        assert!(matches!(res.outcome, Outcome::Unknown));
    }

    #[test]
    fn rejected_carries_error_and_no_observation() {
        let res = ActionResult::rejected(
            "tap",
            "引用的快照不存在",
            serde_json::json!({"error": "snapshot_unknown"}),
        );
        assert!(!res.retry_safe);
        assert!(res.observation.is_none());
        assert!(res.error.is_some());
    }

    #[test]
    fn applied_is_retry_safe_with_observation() {
        let obs = Observation {
            snapshot: "s1".into(),
            bundle: None,
            element_count: 3,
            added: vec![],
            removed: vec![],
            elements: vec![],
        };
        let res = ActionResult::applied("tap", "已点击", Some(obs));
        assert!(res.retry_safe);
        assert!(res.observation.is_some());
    }
}
