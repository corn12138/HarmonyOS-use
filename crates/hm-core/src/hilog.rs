//! hilog 与 faultlog 聚合：调 Bug 时的错误与崩溃栈一站式读取。

use crate::error::HmError;
use crate::hdc::Hdc;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct LogReport {
    /// 聚合出的错误行（hilog 中 E/F 级别或含 error/fatal 关键字）。
    pub errors: Vec<String>,
    /// 最近崩溃文件名（/data/log/faultlog/temp）。
    pub fault_files: Vec<String>,
    /// 最新崩溃栈内容（最多 200 行）。
    pub fault_stack: Vec<String>,
}

impl LogReport {
    pub fn is_clean(&self) -> bool {
        self.errors.is_empty() && self.fault_files.is_empty()
    }

    pub fn compact(&self) -> String {
        let mut s = String::new();
        if self.errors.is_empty() {
            s.push_str("hilog：未发现错误级日志。\n");
        } else {
            s.push_str(&format!("hilog 错误 {} 条（最近在前）：\n", self.errors.len()));
            for e in self.errors.iter().take(20) {
                s.push_str("  ");
                s.push_str(e);
                s.push('\n');
            }
        }
        if !self.fault_files.is_empty() {
            s.push_str(&format!("发现崩溃文件：{}\n", self.fault_files.join(", ")));
            for l in self.fault_stack.iter().take(40) {
                s.push_str("  ");
                s.push_str(l);
                s.push('\n');
            }
        }
        s
    }
}

/// 拉取并聚合 hilog 错误与 faultlog 崩溃栈。
pub fn collect(hdc: &Hdc, target: Option<&str>, errors_limit: usize) -> Result<LogReport, HmError> {
    let hilog_raw = hdc.shell(target, "hilog -x")?;
    let errors: Vec<String> = hilog_raw
        .lines()
        .rev()
        .filter(|l| is_error_line(l))
        .take(errors_limit)
        .map(str::to_string)
        .collect();

    // faultlog：列出并读取最近一个崩溃栈。
    let mut fault_files = Vec::new();
    let mut fault_stack = Vec::new();
    if let Ok(ls) = hdc.shell(target, "ls -1t /data/log/faultlog/temp 2>/dev/null") {
        let names: Vec<&str> = ls
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.contains('/') && *l != "." && *l != "..")
            .collect();
        fault_files = names.iter().take(5).map(|s| s.to_string()).collect();
        if let Some(latest) = names.first() {
            if let Ok(stack) = hdc.shell(
                target,
                &format!(
                    "head -c 8000 {}",
                    crate::driver::shell_quote(&format!("/data/log/faultlog/temp/{latest}"))
                ),
            ) {
                fault_stack = stack.lines().map(str::to_string).collect();
            }
        }
    }

    Ok(LogReport { errors, fault_files, fault_stack })
}

fn is_error_line(line: &str) -> bool {
    // hilog 行级判定：错误级别标记或常见错误关键词。
    let lower = line.to_ascii_lowercase();
    line.split_whitespace().take(7).any(|field| matches!(field, "F" | "E"))
        || ["error", "fatal", "panic"].iter().any(|word| lower.contains(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hilog_severity_is_case_sensitive_and_most_recent_comes_first() {
        assert!(is_error_line("12-08 10:04:00.000 120 121 E A01/App: failed"));
        assert!(!is_error_line("12-08 10:04:00.000 120 121 I A01/App: ready"));
        let report = LogReport {
            errors: vec!["newest".into(), "oldest".into()],
            fault_files: vec![],
            fault_stack: vec![],
        };
        let text = report.compact();
        assert!(text.find("newest") < text.find("oldest"));
    }
}
