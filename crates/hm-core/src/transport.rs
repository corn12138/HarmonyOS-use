//! A paired phone keeps its USB identity for snapshots, leases and diagnostic sessions.
//! Only the last hop to HDC uses a network address.

use crate::hdc::{bounded_output, select_target, Hdc, TargetInfo, TargetState, Transport};
use crate::lease::LeaseManager;
use crate::{FailureKind, HmError};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, Write};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pair {
    pub usb: String,
    endpoint: SocketAddrV4,
    marker: String,
    proof: String,
}

#[derive(Serialize)]
pub struct LinkStatus {
    pub enabled: bool,
    pub transport: Option<Transport>,
    pub wifi_verified: bool,
}

fn offline(reason: &str) -> HmError {
    HmError::new(
        FailureKind::DeviceOffline,
        "未能核实已绑定手机的连接。",
        "将手机和电脑接入同一 Wi-Fi，或接回 USB。地址或无线调试状态变化后执行 hmos link enable。",
        reason,
    )
}

fn invalid_pair() -> HmError {
    HmError::invalid_action(
        "本机的自动连接配置无效。",
        "请检查 hmos 状态目录中的 auto-link.json。",
    )
}

fn path() -> Result<PathBuf, HmError> {
    Ok(LeaseManager::home_dir()?.join("auto-link.json"))
}

fn config_lock() -> Result<File, HmError> {
    let f = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .open(path()?.with_extension("lock"))
        .map_err(HmError::from_io)?;
    f.lock().map_err(HmError::from_io)?;
    Ok(f)
}

fn random_id() -> Result<String, HmError> {
    let mut bytes = [0u8; 20];
    getrandom::fill(&mut bytes).map_err(|_| offline("random_unavailable"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn phone_ip(raw: &str) -> Option<Ipv4Addr> {
    let mut fields = raw.split_whitespace();
    if fields.next()?.trim_end_matches(':') != "wlan0" {
        return None;
    }
    let mut ips = fields
        .filter_map(|s| {
            s.trim_start_matches("addr:")
                .split('/')
                .next()?
                .parse::<Ipv4Addr>()
                .ok()
        })
        .filter(|ip| ip.is_private());
    let addr = ips.next()?;
    ips.next().is_none().then_some(addr)
}

fn probe(program: &str, args: &[&str]) -> Option<String> {
    let out = bounded_output(
        Command::new(program).args(args).env("LC_ALL", "C"),
        Duration::from_secs(3),
    )
    .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn same_net(ip: Ipv4Addr, local: Ipv4Addr, prefix: u32) -> bool {
    if !ip.is_private() || !local.is_private() || ip == local || !(1..=30).contains(&prefix) {
        return false;
    }
    let mask = u32::MAX << (32 - prefix);
    let host = u32::from(ip) & !mask;
    host != 0 && host != !mask && (u32::from(ip) & mask) == (u32::from(local) & mask)
}

#[cfg(target_os = "macos")]
fn wifi_route(ip: Ipv4Addr) -> Option<bool> {
    let route = probe("route", &["-n", "get", &ip.to_string()])?;
    let dev = route
        .lines()
        .find_map(|l| l.trim().strip_prefix("interface: "))?
        .trim();
    let ports = probe("networksetup", &["-listallhardwareports"])?;
    if !ports.lines().collect::<Vec<_>>().windows(2).any(|a| {
        a[0].trim() == "Hardware Port: Wi-Fi" && a[1].trim().strip_prefix("Device: ") == Some(dev)
    }) {
        return Some(false);
    }
    let raw = probe("ifconfig", &[dev])?;
    Some(raw.lines().any(|line| {
        let mut f = line.split_whitespace();
        if f.next() != Some("inet") {
            return false;
        }
        let Some(local) = f.next().and_then(|v| v.parse().ok()) else {
            return false;
        };
        if f.next() != Some("netmask") {
            return false;
        }
        let Some(mask) = f
            .next()
            .and_then(|v| u32::from_str_radix(v.trim_start_matches("0x"), 16).ok())
        else {
            return false;
        };
        mask.leading_ones() == mask.count_ones() && same_net(ip, local, mask.leading_ones())
    }))
}

#[cfg(target_os = "linux")]
fn wifi_route(ip: Ipv4Addr) -> Option<bool> {
    let route = probe("ip", &["-4", "route", "get", &ip.to_string()])?;
    let fields: Vec<_> = route.split_whitespace().collect();
    let dev = fields.windows(2).find(|f| f[0] == "dev")?[1];
    if fields.contains(&"via")
        || dev.contains('/')
        || !std::path::Path::new("/sys/class/net")
            .join(dev)
            .join("wireless")
            .exists()
    {
        return Some(false);
    }
    let addr = probe("ip", &["-o", "-4", "addr", "show", "dev", dev])?;
    Some(
        addr.split_whitespace()
            .filter_map(|field| field.split_once('/'))
            .any(|(a, b)| {
                a.parse()
                    .ok()
                    .zip(b.parse().ok())
                    .is_some_and(|(local, mask)| same_net(ip, local, mask))
            }),
    )
}

#[cfg(windows)]
fn wifi_route(ip: Ipv4Addr) -> Option<bool> {
    let script = format!(
        r#"$ErrorActionPreference='Stop'
$r=Find-NetRoute -RemoteIPAddress '{ip}'
$a=$r | Where-Object IPAddress | Select-Object -First 1
$n=Get-NetAdapter -InterfaceIndex $a.InterfaceIndex
if (($n.NdisPhysicalMedium -in 1,9) -and ($r.NextHop -contains '0.0.0.0')) {{ "$($a.IPAddress)/$($a.PrefixLength)" }}"#
    );
    let out = probe(
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-Command", &script],
    )?;
    let (a, p) = out.split_once('/')?;
    Some(same_net(ip, a.parse().ok()?, p.parse().ok()?))
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn wifi_route(_: Ipv4Addr) -> Option<bool> {
    None
}

fn require_wifi(ip: Ipv4Addr) -> Result<(), HmError> {
    if !ip.is_private() || wifi_route(ip) != Some(true) {
        return Err(offline("wifi_route_unverified"));
    }
    Ok(())
}

fn connected(all: &[TargetInfo], id: &str, kind: Transport) -> bool {
    all.iter()
        .any(|d| d.serial == id && d.transport == kind && d.state == TargetState::Connected)
}

impl Pair {
    fn load() -> Result<Option<Self>, HmError> {
        let bytes = match fs::read(path()?) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(HmError::from_io(e)),
        };
        let p: Self = serde_json::from_slice(&bytes).map_err(|_| invalid_pair())?;
        if p.usb.is_empty()
            || p.usb.contains(':')
            || !p.endpoint.ip().is_private()
            || p.endpoint.port() < 49152
            || [&p.marker, &p.proof]
                .iter()
                .any(|s| s.len() != 40 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(invalid_pair());
        }
        Ok(Some(p))
    }

    fn matches(&self, target: Option<&str>) -> bool {
        target.is_none_or(|s| s == self.usb || s == self.endpoint.to_string())
    }

    pub(crate) fn for_target(target: Option<&str>) -> Result<Option<Self>, HmError> {
        Ok(Self::load()?.filter(|p| p.matches(target)))
    }

    fn save(&self) -> Result<(), HmError> {
        let dst = path()?;
        let mut tmp =
            tempfile::NamedTempFile::new_in(dst.parent().unwrap()).map_err(HmError::from_io)?;
        tmp.write_all(&serde_json::to_vec(self).map_err(HmError::from_json)?)
            .map_err(HmError::from_io)?;
        tmp.as_file().sync_all().map_err(HmError::from_io)?;
        tmp.persist(dst).map_err(|e| HmError::from_io(e.error))?;
        Ok(())
    }

    fn remote(&self) -> String {
        format!("/data/local/tmp/hmos-link-{}", self.marker)
    }

    fn verify(&self, hdc: &Hdc, addr: &str) -> Result<bool, HmError> {
        let check = format!("cat {} && ifconfig wlan0", self.remote());
        let response = hdc
            .direct(&["-t", addr, "shell", &check])
            .map_err(|_| offline("wifi_probe_unavailable"))?;
        Ok(response.split_once('\n').is_some_and(|(first, rest)| {
            first.trim() == self.proof && phone_ip(rest) == Some(*self.endpoint.ip())
        }))
    }

    fn wifi(&self, hdc: &Hdc, targets: &[TargetInfo]) -> Result<(), HmError> {
        require_wifi(*self.endpoint.ip())?;
        let addr = self.endpoint.to_string();
        let existing = connected(targets, &addr, Transport::Tcp);
        if !existing {
            if targets
                .iter()
                .any(|t| t.serial == addr && t.state == TargetState::Unauthorized)
            {
                return Err(HmError::device_unauthorized("Wi-Fi"));
            }
            hdc.direct(&["tconn", &addr])
                .map_err(|_| offline("wifi_connect_failed"))?;
            if !connected(&hdc.list_targets()?, &addr, Transport::Tcp) {
                return Err(offline("wifi_not_connected"));
            }
        }
        if !self.verify(hdc, &addr)? {
            if !existing {
                let _ = hdc.direct(&["tconn", &addr, "-remove"]);
            }
            return Err(offline("wifi_identity_unverified"));
        }
        Ok(())
    }

    fn choose(&self, hdc: &Hdc, targets: &[TargetInfo]) -> Result<Transport, HmError> {
        if connected(targets, &self.usb, Transport::Usb) {
            return Ok(Transport::Usb);
        }
        if targets
            .iter()
            .any(|d| d.serial == self.usb && d.state == TargetState::Unauthorized)
        {
            return Err(HmError::device_unauthorized(&self.usb));
        }
        self.wifi(hdc, targets)?;
        Ok(Transport::Tcp)
    }

    pub(crate) fn route(&self, hdc: &Hdc, targets: &[TargetInfo]) -> Result<Transport, HmError> {
        // 拔线时 HDC 可能先丢失两个端点。只重试建立通道，身份或网络不符时立即停止。
        let mut result = self.choose(hdc, targets);
        for delay in [250, 650] {
            if !result.as_ref().is_err_and(|e| {
                matches!(
                    e.detail.as_str(),
                    "wifi_connect_failed" | "wifi_not_connected" | "wifi_probe_unavailable"
                )
            }) {
                break;
            }
            std::thread::sleep(Duration::from_millis(delay));
            result = self.choose(hdc, &hdc.list_targets()?);
        }
        result
    }

    pub(crate) fn execute(&self, hdc: &Hdc, args: &[&str]) -> Result<String, HmError> {
        self.with_route(hdc, is_observation(&args[2..]), |id| {
            let mut cmd = args.to_vec();
            cmd[1] = id;
            hdc.direct(&cmd)
        })
    }

    pub(crate) fn with_route<T>(
        &self,
        hdc: &Hdc,
        read_only: bool,
        send: impl Fn(&str) -> Result<T, HmError>,
    ) -> Result<T, HmError> {
        let addr = self.endpoint.to_string();
        let run = || {
            let route = self.route(hdc, &hdc.list_targets()?)?;
            send(if route == Transport::Usb {
                &self.usb
            } else {
                &addr
            })
        };
        let result = run();
        // 只允许在切换路径后重取观测。输入和安装即使丢失回执也不能重发。
        if let Err(e) = &result {
            if read_only
                && e.kind == FailureKind::HdcCmdFailed
                && [
                    "not match target",
                    "disconnect",
                    "offline",
                    "connect server failed",
                ]
                .iter()
                .any(|v| e.detail.to_lowercase().contains(v))
            {
                return run();
            }
        }
        result
    }
}

fn is_observation(args: &[&str]) -> bool {
    match args {
        ["file", "recv", ..] => true,
        ["shell", cmd] => {
            *cmd == "date +%s%3N"
                || [
                    "layout=$(mktemp ",
                    "bm dump ",
                    "pidof ",
                    "cat /proc/",
                    "param get ",
                    "hilog -x ",
                    "snapshot_display -f /data/local/tmp/hmos-",
                    "uitest screenCap -p /data/local/tmp/hmos-",
                ]
                .iter()
                .any(|prefix| cmd.starts_with(prefix))
        }
        _ => false,
    }
}

pub fn canonical_target(id: &str) -> Result<String, HmError> {
    Ok(Pair::for_target(Some(id))?.map_or_else(|| id.to_string(), |p| p.usb))
}

/// 只确定帧所属的设备。取图时会即时核实路径，帧之间不复用无线验证结果。
pub fn capture_target(hdc: &Hdc, id: Option<&str>) -> Result<String, HmError> {
    match Pair::for_target(id)? {
        Some(pair) => Ok(pair.usb),
        None => hdc.select_target(id),
    }
}

fn ensure_owner(pair: &Pair, owner: &str) -> Result<(), HmError> {
    let mgr = LeaseManager::new()?;
    mgr.check_free_or_owned(&pair.usb, owner)?;
    mgr.check_free_or_owned(&pair.endpoint.to_string(), owner)
}

/// 旁路预览只使用已经连通的端点，不能和正在执行的命令竞争 tconn 或移除转发。
pub(crate) fn preview_route(
    hdc: &Hdc,
    target: &str,
    owner: &str,
) -> Result<(String, Transport), HmError> {
    let targets = hdc.list_targets()?;
    if let Some(pair) = Pair::for_target(Some(target))? {
        if pair.usb != target {
            return Err(offline("wifi_identity_unverified"));
        }
        ensure_owner(&pair, owner)?;
        if !connected(&targets, &pair.usb, Transport::Usb)
            && !connected(&targets, &pair.endpoint.to_string(), Transport::Tcp)
        {
            return Err(offline("wifi_not_connected"));
        }
        let route = pair.choose(hdc, &targets)?;
        let id = if route == Transport::Usb { pair.usb } else { pair.endpoint.to_string() };
        return Ok((id, route));
    }
    LeaseManager::new()?.check_free_or_owned(target, owner)?;
    let id = select_target(&targets, Some(target))?;
    let route = targets.iter().find(|t| t.serial == id).map_or(Transport::Other, |t| t.transport);
    Ok((id, route))
}

fn link_status(pair: &Pair, hdc: &Hdc, verified: bool) -> Result<LinkStatus, HmError> {
    let route = pair.route(hdc, &hdc.list_targets()?)?;
    Ok(LinkStatus {
        enabled: true,
        transport: Some(route),
        wifi_verified: verified || route == Transport::Tcp,
    })
}

pub fn status(hdc: &Hdc, target: Option<&str>) -> Result<LinkStatus, HmError> {
    if let Some(p) = Pair::for_target(target)? {
        return link_status(&p, hdc, false);
    }
    let targets = hdc.list_targets()?;
    let (_, route) = hdc.select_route(target, &targets)?;
    Ok(LinkStatus {
        enabled: false,
        transport: Some(route),
        wifi_verified: false,
    })
}

pub fn enable(hdc: &Hdc, target: Option<&str>, owner: &str) -> Result<LinkStatus, HmError> {
    let _guard = config_lock()?;
    let all = hdc.list_targets()?;
    let previous = Pair::load()?;
    if previous.as_ref().is_some_and(|p| !p.matches(target)) {
        return Err(HmError::invalid_action(
            "已绑定另一台手机。",
            "先对原手机执行 hmos link disable。",
        ));
    }
    let wired: Vec<_> = all
        .iter()
        .filter(|d| d.transport == Transport::Usb)
        .cloned()
        .collect();
    let usb = select_target(&wired, previous.as_ref().map(|p| p.usb.as_str()).or(target))?;
    if usb.contains(':') {
        return Err(invalid_pair());
    }
    let ip = phone_ip(&hdc.direct(&["-t", &usb, "shell", "ifconfig wlan0"])?)
        .ok_or_else(|| offline("phone_wifi_unavailable"))?;
    require_wifi(ip)?;
    let new_pair = previous.is_none();
    let mut pair = match previous {
        Some(p) => p,
        None => {
            let mut bytes = [0u8; 2];
            getrandom::fill(&mut bytes).map_err(|_| offline("random_unavailable"))?;
            Pair {
                usb,
                endpoint: SocketAddrV4::new(ip, 49152 + (u16::from_le_bytes(bytes) % 16384)),
                marker: random_id()?,
                proof: random_id()?,
            }
        }
    };
    if pair.endpoint.ip() != &ip {
        ensure_owner(&pair, owner)?;
    }
    pair.endpoint.set_ip(ip);
    ensure_owner(&pair, owner)?;
    if all.iter().any(|t| {
        t.transport == Transport::Tcp
            && t.serial.starts_with(&format!("{ip}:"))
            && (new_pair || t.serial != pair.endpoint.to_string())
    }) {
        return Err(HmError::invalid_action(
            "该手机已有其他无线调试连接。",
            "保留原连接，结束它后再启用自动切换。",
        ));
    }
    let file = pair.remote();
    let write = format!("umask 077 && echo {} > {file} && cat {file}", pair.proof);
    let confirmed = hdc
        .direct(&["-t", &pair.usb, "shell", &write])
        .is_ok_and(|v| v.trim() == pair.proof);
    if !confirmed {
        return Err(offline("usb_pairing_unconfirmed"));
    }
    if !new_pair && pair.wifi(hdc, &all).is_ok() {
        pair.save()?;
        return link_status(&pair, hdc, true);
    }
    // Write recovery data before switching channels. The device daemon restarts during tmode.
    if let Err(e) = pair.save() {
        if new_pair {
            let _ = hdc.direct(&["-t", &pair.usb, "shell", &format!("rm -f {file}")]);
        }
        return Err(e);
    }
    let opened = hdc.direct(&[
        "-t",
        &pair.usb,
        "tmode",
        "port",
        &pair.endpoint.port().to_string(),
    ]);
    if opened
        .as_ref()
        .is_ok_and(|s| s.to_lowercase().contains("success"))
    {
        std::thread::sleep(Duration::from_millis(1100));
    }
    let mut result = Err(offline("wifi_connect_failed"));
    for _ in 0..3 {
        std::thread::sleep(Duration::from_millis(400));
        result = pair.wifi(hdc, &hdc.list_targets()?);
        if result.is_ok() {
            break;
        }
    }
    if let Err(e) = result {
        return Err(HmError::new(
            e.kind,
            "已保存恢复信息，尚未核实无线通道。",
            "连接 USB 后运行 hmos link enable 复核，或用 hmos link disable 清理。",
            e.detail,
        ));
    }
    link_status(&pair, hdc, true)
}

pub fn disable(hdc: &Hdc, target: Option<&str>, owner: &str) -> Result<LinkStatus, HmError> {
    let _guard = config_lock()?;
    let off = LinkStatus {
        enabled: false,
        transport: None,
        wifi_verified: false,
    };
    let Some(pair) = Pair::load()? else {
        return Ok(off);
    };
    if !pair.matches(target) {
        return Err(HmError::invalid_action(
            "目标与绑定的手机不一致。",
            "请指定已绑定的设备。",
        ));
    }
    ensure_owner(&pair, owner)?;
    let route = pair.route(hdc, &hdc.list_targets()?)?;
    let addr = pair.endpoint.to_string();
    let id = if route == Transport::Usb {
        &pair.usb
    } else {
        &addr
    };
    let remove = format!("rm -f {}", pair.remote());
    hdc.direct(&["-t", id, "shell", &remove])?;
    let response = hdc.direct(&["-t", id, "tmode", "port", "close"]);
    if response.is_err()
        || response
            .as_ref()
            .is_ok_and(|r| !r.trim().is_empty() && !r.to_ascii_lowercase().contains("success"))
    {
        return Err(offline("close_unconfirmed_reconnect_usb"));
    }
    fs::remove_file(path()?).map_err(HmError::from_io)?;
    Ok(off)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_wifi_ip_requires_an_unambiguous_private_address() {
        let ip = Ipv4Addr::new(192, 168, 1, 32);
        assert_eq!(phone_ip("wlan0 Link encap:Ethernet\n inet addr:192.168.1.32  Bcast:192.168.1.255 Mask:255.255.255.0"),Some(ip));
        assert_eq!(
            phone_ip("wlan0: flags\n  inet 192.168.1.32 netmask 0xffffff00"),
            Some(ip)
        );
        assert_eq!(phone_ip("eth0 inet 192.168.1.32"), None);
        assert_eq!(phone_ip("wlan0 inet 203.0.113.2"), None);
        assert_eq!(phone_ip("wlan0 inet 10.0.0.1 inet 10.0.0.2"), None);
    }

    #[test]
    fn wifi_subnet_excludes_self_nonlocal_and_broadcast() {
        let a = Ipv4Addr::new(192, 168, 10, 2);
        let b = Ipv4Addr::new(192, 168, 11, 2);
        assert!(same_net(a, b, 23));
        assert!(!same_net(a, b, 24));
        assert!(!same_net(a, b, 0));
        assert!(!same_net(a, a, 24));
        assert!(!same_net(Ipv4Addr::new(192, 168, 10, 255), a, 24));
    }
}
