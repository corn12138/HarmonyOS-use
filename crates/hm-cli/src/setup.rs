use clap::ValueEnum;
use hm_core::HmError;
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use toml_edit::{value, DocumentMut};

#[derive(Clone, Copy, ValueEnum)]
pub enum Client {
    Codex,
    #[value(alias = "claude")]
    ClaudeCode,
    ClaudeDesktop,
    DeepseekHarness,
    Antigravity,
    Generic,
}

fn problem(message: impl Into<String>) -> HmError {
    HmError::invalid_action(message, "用 hmos setup <client> --print 查看配置片段。")
}

fn server_path() -> Result<PathBuf, HmError> {
    let exe = std::env::current_exe().map_err(HmError::from_io)?;
    let arg = PathBuf::from(std::env::args_os().next().unwrap_or_default());
    // 安装器可能通过稳定的 bin 符号链接启动，升级后客户端应继续使用该路径。
    let invoked = if arg.components().count() > 1 {
        std::path::absolute(&arg).ok()
    } else {
        std::env::var_os("PATH").and_then(|paths| {
            let name = format!("hmos{}", std::env::consts::EXE_SUFFIX);
            std::env::split_paths(&paths)
                .map(|p| p.join(&name))
                .find(|p| p.canonicalize().ok().as_ref() == Some(&exe))
                .and_then(|p| std::path::absolute(p).ok())
        })
    };
    let name = format!("hm-mcp{}", std::env::consts::EXE_SUFFIX);
    let server = invoked
        .map(|p| p.with_file_name(&name))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| exe.with_file_name(name));
    if !server.is_file() {
        return Err(problem("请把 hmos 和 hm-mcp 安装到同一目录。"));
    }
    Ok(server)
}

fn config_path(client: Client) -> Result<PathBuf, HmError> {
    let home = std::env::home_dir().ok_or_else(|| problem("找不到用户主目录。"))?;
    let from_env = |name: &str, fallback: PathBuf| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or(fallback)
    };
    Ok(match client {
        Client::Codex => from_env("CODEX_HOME", home.join(".codex")).join("config.toml"),
        Client::ClaudeCode => from_env("CLAUDE_CONFIG_DIR", home.clone()).join(".claude.json"),
        Client::ClaudeDesktop => {
            let base = if cfg!(target_os = "macos") {
                home.join("Library/Application Support")
            } else if cfg!(windows) {
                from_env("APPDATA", home.join("AppData/Roaming"))
            } else {
                from_env("XDG_CONFIG_HOME", home.join(".config"))
            };
            base.join("Claude/claude_desktop_config.json")
        }
        Client::DeepseekHarness => from_env("DSH_HOME", home.join(".dsh")).join("cordis.patch.yml"),
        Client::Antigravity => home.join(".gemini/config/mcp_config.json"),
        Client::Generic => return Err(problem("通用客户端请导入输出的 JSON。")),
    })
}

fn conflict() -> HmError {
    problem("配置中已有不同的 harmonyos 服务，请先核对原有入口。")
}

fn edit(client: Client, raw: &str, server: &str) -> Result<String, HmError> {
    match client {
        Client::Codex => {
            let mut doc: DocumentMut = raw
                .parse()
                .map_err(|_| problem("原有配置不是有效 TOML。"))?;
            if let Some(servers) = doc.get("mcp_servers") {
                let servers = servers
                    .as_table_like()
                    .ok_or_else(|| problem("mcp_servers 需要是 TOML 表。"))?;
                if let Some(entry) = servers.get("harmonyos") {
                    if entry.get("command").and_then(|v| v.as_str()) == Some(server) {
                        return Ok(raw.into());
                    }
                    return Err(conflict());
                }
            }
            let mut entry = toml_edit::Table::new();
            entry["command"] = value(server);
            entry["tool_timeout_sec"] = value(300);
            if !doc.contains_key("mcp_servers") {
                let mut table = toml_edit::Table::new();
                table.set_implicit(true);
                doc["mcp_servers"] = toml_edit::Item::Table(table);
            }
            let servers = doc["mcp_servers"].as_table_like_mut().unwrap();
            servers.insert("harmonyos", toml_edit::Item::Table(entry));
            Ok(doc.to_string())
        }
        Client::DeepseekHarness => edit_deepseek(raw, server),
        _ => {
            let mut doc: Value = if raw.trim().is_empty() {
                json!({})
            } else {
                serde_json::from_str(raw).map_err(|_| problem("原有配置不是有效 JSON。"))?
            };
            let root = doc
                .as_object_mut()
                .ok_or_else(|| problem("配置根节点需要是 JSON 对象。"))?;
            let servers = root
                .entry("mcpServers")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .ok_or_else(|| problem("mcpServers 需要是 JSON 对象。"))?;
            if let Some(entry) = servers.get("harmonyos") {
                return if entry["command"].as_str() == Some(server) {
                    Ok(raw.into())
                } else {
                    Err(conflict())
                };
            }
            servers.insert("harmonyos".into(), json!({"command":server,"args":[]}));
            Ok(format!(
                "{}\n",
                serde_json::to_string_pretty(&doc).map_err(HmError::from_json)?
            ))
        }
    }
}

fn edit_deepseek(raw: &str, server: &str) -> Result<String, HmError> {
    use serde_yaml_ng::Value as Yaml;
    let entry = json!({"insert":[{"id":"harmonyos-mcp","name":"@deepseek-ai/dsh-mcp-client",
        "config":{"serverName":"harmonyos","transport":"stdio","command":server,"toolCallTimeoutMs":300000}}]});
    let new = serde_yaml_ng::to_value(&entry).map_err(|_| problem("无法生成 Cordis 配置。"))?;
    let malformed = || {
        problem("无法无损追加原有 Cordis patch。可将 --print 输出保存为文件并通过 dsh web --patch 载入。")
    };
    let original: Yaml = serde_yaml_ng::from_str(raw).map_err(|_| malformed())?;
    let mut expected = match original {
        Yaml::Null => Vec::new(),
        Yaml::Sequence(s) => s,
        _ => return Err(malformed()),
    };
    if expected.contains(&new) {
        return Ok(raw.into());
    }
    for patch in &expected {
        if let Some(rows) = patch["insert"].as_sequence() {
            if rows.iter().any(|row| {
                row["id"].as_str() == Some("harmonyos-mcp")
                    || row["config"]["serverName"].as_str() == Some("harmonyos")
            }) {
                return Err(conflict());
            }
        }
    }
    // Cordis 允许其他插件使用 !!js 和 YAML 注释。保留原文字节，并复核新文档只新增一项。
    let mut output = format!("{}\n- {}\n", raw.trim_end(), entry);
    if let Some(pos) = raw.rfind(']') {
        if raw.trim_start().starts_with('[') {
            let comma = if expected.is_empty() { "" } else { "," };
            output = format!("{}{comma}{}{}", &raw[..pos], entry, &raw[pos..]);
        }
    }
    expected.push(new);
    if serde_yaml_ng::from_str::<Yaml>(&output).ok() != Some(Yaml::Sequence(expected)) {
        return Err(malformed());
    }
    Ok(output)
}

pub fn configure(client: Client, print: bool, custom: Option<&Path>) -> Result<String, HmError> {
    let server = server_path()?;
    let server = server
        .to_str()
        .ok_or_else(|| problem("MCP 程序路径需要使用 UTF-8。"))?;
    if print || matches!(client, Client::Generic) {
        return edit(client, "", server);
    }
    let path = match custom {
        Some(p) => p.to_owned(),
        None => config_path(client)?,
    };
    let path = if path.is_symlink() {
        fs::canonicalize(path).map_err(HmError::from_io)?
    } else {
        path
    };
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent).map_err(HmError::from_io)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(parent.join(".harmonyos-use-setup.lock"))
        .map_err(HmError::from_io)?;
    lock.lock().map_err(HmError::from_io)?;
    let raw = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        Err(e) => return Err(HmError::from_io(e)),
    };
    let updated = edit(client, &raw, server)?;
    if updated != raw {
        let mut file = tempfile::NamedTempFile::new_in(parent).map_err(HmError::from_io)?;
        if let Ok(metadata) = fs::metadata(&path) {
            file.as_file()
                .set_permissions(metadata.permissions())
                .map_err(HmError::from_io)?;
        }
        file.write_all(updated.as_bytes())
            .map_err(HmError::from_io)?;
        file.persist(&path).map_err(|e| HmError::from_io(e.error))?;
    }
    Ok(format!(
        "已配置 harmonyos MCP（{}）。重新加载客户端后即可使用 hm_status 和 hm_dev_deploy。",
        path.display()
    ))
}
