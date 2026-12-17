//! 从设备已安装的 bundle 查询启动入口，避免把示例应用的 EntryAbility 当成通用入口。

use crate::driver::shell_quote;
use crate::{FailureKind, Hdc, HmError};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize)]
pub struct AppInfo {
    pub bundle: String,
    pub version_name: Option<String>,
    pub version_code: Option<u64>,
    pub module: Option<String>,
    pub ability: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hap_hash: Option<String>,
}

impl AppInfo {
    pub fn compact(&self) -> String {
        format!(
            "{} version={} module={} ability={}",
            self.bundle,
            self.version_name.as_deref().unwrap_or("?"),
            self.module.as_deref().unwrap_or("-"),
            self.ability.as_deref().unwrap_or("-")
        )
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Bundle {
    name: String,
    version_name: Option<String>,
    version_code: Option<u64>,
    entry_module_name: Option<String>,
    main_entry: Option<String>,
    #[serde(default)]
    hap_module_infos: Vec<Module>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Module {
    module_name: String,
    main_element_name: Option<String>,
    main_ability: Option<String>,
    hash_value: Option<String>,
}

impl Module {
    fn ability(&self) -> Option<&str> {
        [self.main_element_name.as_deref(), self.main_ability.as_deref()]
            .into_iter()
            .flatten()
            .find(|s| !s.is_empty())
    }
}

pub fn list(hdc: &Hdc, target: Option<&str>, filter: Option<&str>) -> Result<Vec<String>, HmError> {
    let raw = hdc.shell(target, "bm dump -a")?;
    let mut names: Vec<String> = raw
        .lines()
        .map(str::trim)
        .filter(|s| {
            s.contains('.')
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_')
        })
        .map(str::to_owned)
        .collect();
    if names.is_empty() && !raw.trim_start().starts_with("ID:") {
        return Err(HmError::new(
            FailureKind::HdcCmdFailed,
            "设备未返回应用列表。",
            "运行 hmos doctor 检查设备。",
            raw.trim(),
        ));
    }
    let needle = filter.unwrap_or_default().to_ascii_lowercase();
    names.retain(|s| s.to_ascii_lowercase().contains(&needle));
    names.sort_unstable();
    names.dedup();
    Ok(names)
}

pub fn info(hdc: &Hdc, target: Option<&str>, bundle: &str) -> Result<AppInfo, HmError> {
    let raw = hdc.shell(target, &format!("bm dump -n {}", shell_quote(bundle)))?;
    parse_info(&raw, bundle)
}

fn parse_info(raw: &str, bundle: &str) -> Result<AppInfo, HmError> {
    // bm 在 JSON 之前输出包名。只使用与请求一致的 bundle 和入口模块。
    let parsed: Bundle = raw
        .find('{')
        .and_then(|i| serde_json::from_str(&raw[i..]).ok())
        .filter(|b: &Bundle| b.name == bundle)
        .ok_or_else(|| {
            HmError::new(
                FailureKind::StartFailed,
                format!("未能读取 {bundle} 的安装信息。"),
                "用 hmos apps 核对包名。",
                "",
            )
        })?;
    let entry_name = parsed
        .entry_module_name
        .as_deref()
        .filter(|s| !s.is_empty())
        .or(parsed.main_entry.as_deref().filter(|s| !s.is_empty()));
    let entry = match entry_name {
        Some(name) => parsed.hap_module_infos.iter().find(|m| m.module_name == name),
        None if parsed.hap_module_infos.len() == 1 => parsed.hap_module_infos.first(),
        None => None,
    };
    Ok(AppInfo {
        module: entry.map(|m| m.module_name.clone()),
        ability: entry.and_then(Module::ability).map(str::to_owned),
        hap_hash: entry
            .and_then(|m| m.hash_value.as_deref())
            .filter(|s| !s.trim().is_empty())
            .map(|h| format!("bm_hap_hash:{}", h.trim())),
        bundle: parsed.name,
        version_name: parsed.version_name,
        version_code: parsed.version_code,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_belongs_to_the_entry_module() {
        let raw = r#"demo.video:
        {"name":"demo.video","entryModuleName":"app","hapModuleInfos":[
          {"moduleName":"plugin","mainElementName":"OtherAbility"},
          {"moduleName":"app","mainElementName":"","mainAbility":"AppAbility"}]}"#;
        assert_eq!(parse_info(raw, "demo.video").unwrap().ability.as_deref(), Some("AppAbility"));
        assert!(parse_info(raw, "another.app").is_err());
        assert!(parse_info(&raw.replace("entryModuleName", "unknown"), "demo.video")
            .unwrap()
            .ability
            .is_none());
    }
}
