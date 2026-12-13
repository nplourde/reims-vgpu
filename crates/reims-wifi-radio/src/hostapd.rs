//! The AP side: the "reims" network the guest joins, and the two candidate ways to get
//! the guest's MAC into the firmware so hardware ACKs unicast to it (the S2 result: an
//! associated MAC is ACKed; an arbitrary injected/monitor MAC is not).
//!
//! Method `hostapd` (the default): the helper starts hostapd on an AP vif; the guest's
//! wpa_supplicant associates, and the AP's per-STA firmware entry ACKs it. The guest's
//! AWDL MAC (a different address, enabled later) is taught the same way via
//! `hostapd_cli STA-ADD`.
//!
//! Method `join` (the fallback, and the exact mechanism the S2 spike proved): a managed
//! vif wearing the guest's MAC associates to an upstream network, which is what teaches
//! the firmware the address. Kept because STA-ADD on an entry that never 4-way
//! handshaked is the one assumption in method `hostapd` the spikes did not test; the
//! experiment list in the README runs both against an iPhone.
//!
//! hostapd is not installed on Atomic hosts (the spikes confirmed it is absent), so the
//! binary path is an option and everything here degrades to a clear error, not a panic.

use anyhow::{Context, Result, bail};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};

/// The MAC-registration mechanism in force.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Method {
    /// hostapd AP; association and `STA-ADD` teach the firmware.
    Hostapd,
    /// managed vif + wpa_supplicant joining an upstream network wearing the guest MAC.
    Join,
}

/// Owns the hostapd child and its control socket.
pub struct Ap {
    child: std::process::Child,
    ctrl: PathBuf,
    #[allow(dead_code)] // kept for the log line and future multi-BSS; read once we log
    ifname: String,
    /// MACs already STA-ADDed, so SET_MAC repeats are free.
    known: std::collections::HashSet<[u8; 6]>,
}

/// The configuration the scaffold starts with: open network (no auth - the guest joins
/// an open SSID because the plan says so), 5 GHz high band, no client isolation.
/// Everything here is one knob away from being a CLI option; the plan pinned ch 149
/// because AWDL wants the high band and CA grants TX there.
const HOSTAPD_CONF: &str = "\
ctrl_interface={ctrl_dir}
driver=nl80211
interface={ifname}
hw_mode=a
channel={channel}
ieee80211n=1
ieee80211ac=1
ssid=reims
ignore_broadcast_ssid=0
ap_isolate=0
auth_algs=1
wpa=0
";

impl Ap {
    /// Creates the AP vif (`iw`-free: nl80211 through `nl`'s owner in the caller),
    /// writes the config, and starts hostapd. `runtime_dir` holds the control socket
    /// and the config, and must be private (0700) to the user.
    pub fn start(
        hostapd: &Path,
        ifname: &str,
        channel: u16,
        runtime_dir: &Path,
    ) -> Result<Self> {
        let conf_dir = runtime_dir.join("hostapd");
        std::fs::create_dir_all(&conf_dir)
            .with_context(|| format!("create {}", conf_dir.display()))?;
        let ctrl = conf_dir.join(format!("{ifname}.ctrl"));
        let conf_path = conf_dir.join(format!("{ifname}.conf"));
        let conf = HOSTAPD_CONF
            .replace("{ctrl_dir}", &conf_dir.display().to_string())
            .replace("{ifname}", ifname)
            .replace("{channel}", &channel.to_string());
        std::fs::write(&conf_path, conf).context("write hostapd.conf")?;

        let log_path = conf_dir.join("hostapd.log");
        let log = std::fs::File::create(&log_path)
            .with_context(|| format!("create {}", log_path.display()))?;
        let log_err = log.try_clone()?;
        let child = std::process::Command::new(hostapd)
            .arg("-i")
            .arg(ifname)
            .arg(&conf_path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(log))
            .stderr(std::process::Stdio::from(log_err))
            .spawn()
            .with_context(|| format!("start hostapd at {}", hostapd.display()))?;

        // hostapd creates the ctrl socket when the BSS is up; wait, and fail with its
        // log tail if it never comes (the classic being channel not allowed to start).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut child = child;
        while !ctrl.exists() {
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                let log = std::fs::read_to_string(&log_path).unwrap_or_default();
                bail!("hostapd did not create its control socket; log:\n{log}");
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        Ok(Self {
            child,
            ctrl,
            ifname: ifname.to_string(),
            known: Default::default(),
        })
    }

    /// Teaches the firmware about `mac` by adding it as a station of the AP. Idempotent
    /// per MAC for the helper's lifetime. If STA-ADD turns out not to create an ACKing
    /// firmware entry for a never-associated STA (the open question), the answer comes
    /// from the README's experiment, not from changing this function.
    pub fn register_mac(&mut self, mac: [u8; 6]) -> Result<()> {
        if !self.known.insert(mac) {
            return Ok(());
        }
        let reply = self.ctrl_cmd(&format!("STA-ADD {}", fmt_mac(&mac)))?;
        // hostapd answers "OK" on success, "FAIL" with a reason otherwise; a duplicate
        // add is fine and answers OK anyway.
        if reply.trim() != "OK" {
            self.known.remove(&mac);
            bail!("hostapd STA-ADD {}: {reply}", fmt_mac(&mac));
        }
        Ok(())
    }

    /// Whether this MAC was registered through us (stats only: the association itself
    /// outlives our bookkeeping).
    #[allow(dead_code)] // wired to Stats.mac_registered once SetMac tracks the live one
    pub fn is_registered(&self, mac: &[u8; 6]) -> bool {
        self.known.contains(mac)
    }

    /// One command to hostapd's control interface: hostapd's ctrl socket is
    /// `SOCK_DGRAM`, a client must bind unnamed and send `ATTACH` before commands get
    /// replies routed to it - the protocol hostapd_cli speaks, implemented directly so
    /// the helper needs no extra binary at runtime.
    fn ctrl_cmd(&self, cmd: &str) -> Result<String> {
        let cli = UnixDatagram::unbound().context("unix dgram for hostapd ctrl")?;
        cli.connect(&self.ctrl).context("connect hostapd ctrl")?;
        cli.send(b"ATTACH").context("ATTACH hostapd")?;
        let mut buf = [0u8; 4096];
        let _ = cli.recv(&mut buf).unwrap_or(0); // ATTACH's "OK"
        cli.send(cmd.as_bytes()).context("send hostapd cmd")?;
        let n = cli.recv(&mut buf).context("recv hostapd reply")?;
        Ok(String::from_utf8_lossy(&buf[..n]).into_owned())
    }

    /// Stops hostapd cleanly; it deletes the AP vif it owns on exit.
    pub fn shutdown(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.ctrl);
    }
}

impl Drop for Ap {
    fn drop(&mut self) {
        // If shutdown() was not called, still stop the child: an AP broadcasting
        // "reims" after the helper died would be worse than no network.
        let _ = self.child.kill();
    }
}

/// Formats a MAC the way hostapd's control interface wants it.
pub fn fmt_mac(mac: &[u8; 6]) -> String {
    mac.iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// Parses the six colon-separated hex bytes of a [`crate::wire::MsgType::SetMac`] body.
pub fn parse_mac(b: &[u8]) -> Option<[u8; 6]> {
    if b.len() < 6 {
        return None;
    }
    let mut m = [0u8; 6];
    m.copy_from_slice(&b[..6]);
    Some(m)
}

/// The `join` method: a managed vif wearing the guest MAC, associated upstream via
/// wpa_supplicant - the exact sequence the S2 spike ran. Scaffold: shell out exactly
/// those commands; fold into nl80211 + wpa control once the experiments pick this
/// method for real.
#[allow(dead_code)] // selected by --registration join once the iPhone experiments pick it
pub fn join_with_mac(wpa_supplicant: &Path, ifname: &str, ssid: &str, psk: &str) -> Result<()> {
    let conf = format!(
        "ctrl_interface=/var/run/wpa_supplicant\nnetwork={{\n  ssid=\"{ssid}\"\n  \
         psk=\"{psk}\"\n}}\n"
    );
    let dir = std::env::temp_dir().join(format!("reims-wifi-join-{ifname}"));
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("wpa.conf");
    std::fs::write(&path, conf)?;
    std::process::Command::new(wpa_supplicant)
        .args(["-B", "-i", ifname, "-c"])
        .arg(&path)
        .status()
        .context("start wpa_supplicant for the join method")?;
    Ok(())
}
