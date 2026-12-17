//! Control the local viewer without opening a device connection or receiving video.

use crate::HmError;
use serde_json::Value;

pub fn control(op: &str) -> Result<Value, HmError> {
    if !matches!(op, "status" | "reset-stats" | "stop") {
        return Err(HmError::invalid_action(
            "不支持该投屏命令。",
            "可用 status、reset-stats、stop。",
        ));
    }
    #[cfg(unix)]
    {
        let root = crate::lease::LeaseManager::home_dir()?.join("mirror");
        let Some(path) = socket_path(&root).map_err(HmError::from_io)? else {
            return Ok(serde_json::json!({"state": "offline"}));
        };
        request(&path, op)
    }
    #[cfg(not(unix))]
    Err(HmError::invalid_action(
        "此系统不支持本地投屏控制。",
        "在运行 Mirror Lab 的 Mac 上执行。",
    ))
}

#[cfg(unix)]
fn socket_path(root: &std::path::Path) -> std::io::Result<Option<std::path::PathBuf>> {
    use std::os::unix::fs::MetadataExt;
    use std::{fs, io, path::Path};

    if !root.try_exists()? {
        return Ok(None);
    }
    let root = root.canonicalize()?;
    let path = root.join("control.sock");
    // Match monitor.py. On macOS the pathname must fit in 104 bytes including NUL.
    if path.as_os_str().len() < 104 {
        return Ok(Some(path));
    }
    let m = root.metadata()?;
    let dir = Path::new("/tmp").join(format!(
        "hmos-mirror-{}-{:x}-{:x}",
        m.uid(),
        m.dev(),
        m.ino()
    ));
    if !dir.try_exists()? {
        return Ok(None);
    }
    let info = fs::symlink_metadata(&dir)?;
    if !info.is_dir() || info.uid() != m.uid() || info.mode() & 0o077 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(Some(dir.join("control.sock")))
}

#[cfg(unix)]
fn request(path: &std::path::Path, op: &str) -> Result<Value, HmError> {
    use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let mut socket = match UnixStream::connect(path) {
        Ok(s) => s,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
            return Ok(serde_json::json!({"state": "offline"}));
        }
        Err(e) => return Err(HmError::from_io(e)),
    };
    let timeout = Some(Duration::from_secs(2));
    socket.set_read_timeout(timeout).map_err(HmError::from_io)?;
    socket
        .set_write_timeout(timeout)
        .map_err(HmError::from_io)?;
    let uncertain =
        || HmError::outcome_unknown("未确认投屏控制结果，请先执行 hmos mirror status。");
    let mut line = Vec::new();
    socket
        .write_all(format!("{op}\n").as_bytes())
        .map_err(|_| uncertain())?;
    BufReader::new(socket.take(4096))
        .read_until(b'\n', &mut line)
        .map_err(|_| uncertain())?;
    let data: Value = serde_json::from_slice(&line).map_err(|_| uncertain())?;
    if !matches!(
        data["state"].as_str(),
        Some("waiting" | "streaming" | "stopping" | "closed")
    ) || (op == "stop" && data["state"] != "stopping")
    {
        return Err(uncertain());
    }
    let mut result = serde_json::json!({"state": data["state"]});
    for key in [
        "seconds",
        "bytes",
        "frames",
        "changes",
        "errors",
        "region_samples",
        "region_motion",
        "last_frame_ms",
        "window_s",
        "fps",
        "gaps_over_100ms",
    ] {
        if data[key].is_number() {
            result[key] = data[key].clone();
        }
    }
    if let Some(v) = data["interval_ms"].as_array() {
        if v.len() == 3 && v.iter().all(Value::is_number) {
            result["interval_ms"] = data["interval_ms"].clone();
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_unrecognized_commands() {
        assert!(control("start").is_err());
        assert!(control("status\nstop").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn filter_viewer_response_and_check_stop_ack() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let path = root.path().join("mirror.sock");
        assert_eq!(request(&path, "status").unwrap()["state"], "offline");
        let server = UnixListener::bind(&path).unwrap();
        let worker = std::thread::spawn(move || {
            for op in ["status", "stop"] {
                let (mut conn, _) = server.accept().unwrap();
                let mut req = String::new();
                BufReader::new(&conn).read_line(&mut req).unwrap();
                assert_eq!(req, format!("{op}\n"));
                conn.write_all(b"{\"state\":\"streaming\",\"frames\":311,\"private\":\"x\"}\n")
                    .unwrap();
            }
        });
        assert_eq!(
            request(&path, "status").unwrap(),
            serde_json::json!({"state":"streaming","frames":311})
        );
        assert!(request(&path, "stop").is_err());
        worker.join().unwrap();
    }
}
