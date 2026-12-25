//! A host Wi-Fi radio given to a VM, `set --wifi host[:iface]`: QEMU's `reims-wlan-pci`
//! (vendor/qemu's `hw/net/reims-wlan-pci.c`), a Wi-Fi card in the guest whose 802.11 frames go
//! to the host's wireless card through the helper `reims-wifi-radio`. The helper owns a monitor
//! vif of its own on the card's phy, named for the VM (`reims<vm>mon`, created by the helper and
//! deleted when it ends), and answers the guest's association on a synthetic open AP that the
//! QEMU device itself serves; frames that are not the BSS's, AWDL among them, go to the air as
//! they are. The card stays the host's otherwise: unlike Bluetooth (bluetooth.rs), nothing is
//! taken from the host's drivers - the host's own interface keeps its name, type and
//! association, and the guest's Wi-Fi and the host's share the radio.
//!
//! A start runs the helper before QEMU and waits for its readiness the way the helper
//! promises it: the helper binds its socket once the radio is up, and the start watches for
//! that socket to appear (a fresh inode, so a crashed run's leftover does not count) rather
//! than for a fixed sleep. The helper's life is the VM's: the VM's stop ends it with SIGTERM,
//! which releases its vif, and so does thirty seconds with QEMU gone - the device reconnects
//! within two seconds of any real return, so a link that stays down means the VM ended. The
//! helper needs CAP_NET_ADMIN and CAP_NET_RAW as file capabilities, which is
//! scripts/install-ctl.sh's doing; reims-ctl starts it as the user and roots nothing.
//!
//! The device answers the BSS itself, so the socket's absence is not a broken VM: it is a VM
//! whose Wi-Fi reaches no air, which is why a helper that will not start is an error at a start,
//! not a quiet pass.

use crate::vm::{HostWifi, Vm};
use anyhow::{Context, Result, bail};
#[cfg(target_os = "linux")] // only the helper's socket check in mod linux reads an inode
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Why a VM cannot be given a host Wi-Fi radio.
pub const ONLY: &str = "a host Wi-Fi radio is for x86-64 VMs on Linux hosts";

/// The QEMU id of the device, and of its netdev.
pub const QEMU_ID: &str = "wlan";
pub const NETDEV_ID: &str = "wifi0";

/// The card's PCI slot: the first no other device of the profile takes. USB controllers reach
/// 0x1a at the very most (usb::MORE_XHCI_SLOTS), ICH9's own sound sits at 0x1b.
pub const PCI_SLOT: &str = "0x1c";

/// The netdev of the synthetic BSS: by default a user-mode stack of its own, clear of net0's
/// slirp (which keeps 10.0.2; this one takes 192.168.108, the plan's); with `[wifi] bridge`,
/// the host's bridge, so the guest's Airport rides the LAN itself and gets its lease from the
/// router as from any AP. The helper's setuid qemu-bridge-helper creates the tap and enslaves
/// it, so QEMU itself stays unprivileged.
pub fn netdev(wifi: Option<&HostWifi>) -> Result<String> {
    match wifi.and_then(|w| w.bridge.as_deref()) {
        None => Ok(format!("user,id={NETDEV_ID},ipv6=off,net=192.168.108.0/24")),
        Some(br) => {
            bridge_check(br)?;
            let helper = bridge_helper()?;
            Ok(bridge_netdev(br, helper))
        }
    }
}

/// The bridge netdev's arguments, given what the host's checks resolved.
pub fn bridge_netdev(br: &str, helper: &str) -> String {
    format!("bridge,id={NETDEV_ID},br={br},helper={helper}")
}

/// Where the host's setuid qemu-bridge-helper lives, if it has one: `-netdev bridge` hands tap
/// creation and the enslave to it, and it serves only the bridges /etc/qemu/bridge.conf lists.
const BRIDGE_HELPERS: &[&str] = &[
    "/usr/libexec/qemu-bridge-helper",
    "/usr/lib/qemu/qemu-bridge-helper",
];

pub fn bridge_helper() -> Result<&'static str> {
    BRIDGE_HELPERS
        .iter()
        .copied()
        .find(|p| Path::new(p).is_file())
        .with_context(|| {
            format!(
                "no qemu-bridge-helper found (looked in {}); the bridge needs one",
                BRIDGE_HELPERS.join(", ")
            )
        })
}

/// That `[wifi] bridge` names something the guest can ride: a name, a bridge that exists, and
/// one the host's setuid helper is allowed to enslave to.
pub fn bridge_check(br: &str) -> Result<()> {
    let bad = || format!("--wifi-bridge takes a bridge's name, not {br:?}");
    if br.is_empty()
        || !br
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        bail!("{}", bad());
    }
    if !Path::new(&format!("/sys/class/net/{br}")).exists() {
        bail!("the host has no bridge named {br:?}");
    }
    let conf = Path::new("/etc/qemu/bridge.conf");
    if conf.is_file() {
        let text = std::fs::read_to_string(conf)
            .with_context(|| format!("cannot read {}", conf.display()))?;
        if !text.lines().any(|l| l.trim() == format!("allow {br}")) {
            bail!(
                "the host's qemu-bridge-helper only enslaves to the bridges /etc/qemu/bridge.conf \
                 lists; add 'allow {br}' to that file, as root"
            );
        }
    }
    Ok(())
}

/// `--wifi`'s value: `host` (the default card, `wlo1`), or `host:iface`; `off` for none.
pub fn parse(s: &str) -> Result<Option<HostWifi>> {
    let bad = || format!("--wifi takes host, host:iface or off, not {s:?}");
    match s {
        "off" | "none" => Ok(None),
        "host" => Ok(Some(HostWifi {
            iface: crate::vm::default_wifi_iface(),
            bridge: None,
        })),
        _ => {
            let iface = s.strip_prefix("host:").with_context(bad)?;
            if iface.is_empty()
                || !iface
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            {
                bail!("{}", bad());
            }
            Ok(Some(HostWifi {
                iface: iface.into(),
                bridge: None,
            }))
        }
    }
}

/// How a VM's info names its radio.
pub fn describe(w: &HostWifi) -> String {
    match &w.bridge {
        Some(br) => format!(
            "the host's {}, on the host's bridge {br}, while the VM runs",
            w.iface
        ),
        None => format!("the host's {}, while the VM runs", w.iface),
    }
}

/// The socket between the helper and QEMU's device, named for the VM, in the runtime directory
/// with the QMP sockets. Unix sockets have 108 bytes for a whole path, the QMP sockets' rule
/// (vm::qmp_socket_outside) applied here too.
pub fn socket_path(vm_name: &str) -> PathBuf {
    let name = format!("wifi-{vm_name}.sock");
    let p = crate::paths::runtime_dir().join(&name);
    if p.to_string_lossy().len() <= 100 {
        return p;
    }
    crate::paths::short_runtime_dir().join(name)
}

/// The QEMU `-device` arguments of the card: the netdev of its BSS, and the helper's socket
/// beside the device, which connects at its realize and retries every two seconds besides.
pub fn device_arg(vm_name: &str) -> String {
    format!(
        "reims-wlan-pci,id={QEMU_ID},bus=pcie.0,addr={PCI_SLOT},netdev={NETDEV_ID},radio={}",
        crate::qemu::opt(&socket_path(vm_name).to_string_lossy())
    )
}

/// Where the helper program is: `$REIMS_WIFI_RADIO` where set, else beside reims-ctl itself,
/// which is where `cargo install --path crates/reims-wifi-radio` and scripts/install-ctl.sh
/// leave it. The file capabilities it needs are the install's doing, never a setuid bit.
#[cfg(target_os = "linux")] // only the Linux helper runs it
#[cfg(target_os = "linux")] // only the Linux helper runs it
pub fn helper_program() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("REIMS_WIFI_RADIO") {
        let p = PathBuf::from(p);
        if p.exists() {
            return Ok(p);
        }
        bail!("Wi-Fi: REIMS_WIFI_RADIO names no program: {}", p.display());
    }
    let exe = std::env::current_exe().context("find reims-ctl's own file")?;
    let beside = exe
        .parent()
        .unwrap_or(Path::new("."))
        .join(if cfg!(windows) {
            "reims-wifi-radio.exe"
        } else {
            "reims-wifi-radio"
        });
    if beside.exists() {
        return Ok(beside);
    }
    bail!(
        "Wi-Fi: no reims-wifi-radio beside {exe} and none named by REIMS_WIFI_RADIO: \
         scripts/install-ctl.sh installs it with its CAP_NET_ADMIN and CAP_NET_RAW",
        exe = crate::paths::tilde(&exe)
    )
}

#[cfg(target_os = "linux")]
pub use linux::{start, stop_radio};

#[cfg(not(target_os = "linux"))]
pub use other::stop_radio;

/// The helper's log and pid file, in the VM's directory beside QEMU's.
#[cfg(target_os = "linux")] // the helper's files, which only Linux's helper runs
fn log_file(vm: &Vm) -> PathBuf {
    vm.dir.join("wifi.log")
}

#[cfg(target_os = "linux")] // as above
fn pid_file(vm: &Vm) -> PathBuf {
    vm.dir.join("wifi.pid")
}

/// The pid of the VM's running helper, where one is written and lives - and only if the pid
/// still belongs to a radio helper: a pid file outlives a crashed helper, and pids get
/// recycled; signalling an unrelated process that inherited the number would be worse than
/// useless.
#[cfg(target_os = "linux")] // the running helper is Linux's
fn helper_pid(vm: &Vm) -> Option<i32> {
    let p: i32 = std::fs::read_to_string(pid_file(vm))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    crate::os::alive(p).then_some(p).filter(|p| is_helper(*p))
}

/// Whether the process at `p` is a reims-wifi-radio: its command line names the program,
/// whether it was found beside reims-ctl or by `$REIMS_WIFI_RADIO`.
#[cfg(target_os = "linux")] // of the Linux helper's process
#[cfg(target_os = "linux")] // of the Linux helper's process
fn is_helper(p: i32) -> bool {
    let Ok(cmdline) = std::fs::read_to_string(format!("/proc/{p}/cmdline")) else {
        return false;
    };
    let args: Vec<&str> = cmdline.split('\0').filter(|a| !a.is_empty()).collect();
    match args.first() {
        Some(prog) => {
            prog.ends_with("reims-wifi-radio")
                || helper_program()
                    .map(|want| Path::new(prog) == want)
                    .unwrap_or(false)
        }
        None => false,
    }
}

/// Whether reims-ctl runs in a distrobox or toolbox container rather than on the host.
#[cfg(target_os = "linux")] // asked only by the Linux helper's start
#[cfg(target_os = "linux")] // asked only by the Linux helper's start
fn in_container() -> bool {
    std::env::var_os("CONTAINER_ID").is_some()
        || Path::new("/run/.containerenv").exists()
        || Path::new("/run/.toolboxenv").exists()
}

/// What a start and a stop of the helper do, the one place both their messages name the files.
#[cfg(target_os = "linux")]
mod linux {
    use super::*;

    /// Sends `sig` to the helper's process.
    fn signal(pid: i32, sig: i32) {
        // SAFETY: kill only sends a signal; the pid's life is the caller's to check.
        unsafe { libc::kill(pid, sig) };
    }

    /// Runs the helper for `vm`, unless one already runs, and waits for its readiness -
    /// the binding of its socket, which the helper does once the radio is up - before
    /// returning. A helper that dies at once (no capabilities, the card held by
    /// NetworkManager, no such interface) ends the start with its log; one that never
    /// binds within the wait is ended here, so a failed start leaves nothing running.
    pub fn start(vm: &Vm, w: &HostWifi, progress: &mut dyn FnMut(&str)) -> Result<()> {
        // A helper still running from a QEMU that died is in its grace period, which may end
        // before this start's QEMU dials it: a fresh one, not a borrowed remainder.
        if helper_pid(vm).is_some() {
            stop_radio(vm, progress);
        }
        // In a distrobox or toolbox the helper's file capabilities belong to the container's
        // user namespace, which owns none of the host's network devices: nl80211 refuses it.
        if in_container() {
            bail!(
                "Wi-Fi: reims-ctl runs in a container here, where the helper's capabilities do \
                 not reach the host's {}: start the VM from a terminal on the host",
                w.iface
            );
        }
        let program = helper_program()?;
        let socket = socket_path(vm.name());
        // The socket's directory is the user's alone: one another user made first could hold
        // a socket of theirs in the helper's place (paths::short_runtime_dir is under /tmp).
        crate::os::private_dir(
            socket
                .parent()
                .context("the Wi-Fi socket path has no directory")?,
        )?;
        // A leftover socket of a crashed run must not read as this start's readiness.
        let before = std::fs::metadata(&socket).ok().map(|m| m.ino());
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_file(vm))
            .with_context(|| format!("open {}", log_file(vm).display()))?;
        let mut cmd = std::process::Command::new(&program);
        cmd.arg("--vm")
            .arg(vm.name())
            // The host's interface whose radio this shares: checked for a
            // NetworkManager connection, read for the RX echo filter, then left be.
            .arg("--host-iface")
            .arg(&w.iface)
            .arg("--socket")
            .arg(&socket)
            // Relay only, no hostapd: the BSS the guest joins is the QEMU device's own,
            // and the host AP exists only to teach the firmware to ACK (the STA-ADD
            // experiment); its host is a plain Atomic one, where hostapd is not even
            // installed. Revisit when that experiment runs.
            .arg("--no-ap");
        let helper = crate::os::spawn_detached(cmd, log)
            .with_context(|| format!("run {}", program.display()))?;
        let Some(pid) = helper.pid() else {
            bail!("Wi-Fi: the helper did not tell reims-ctl its pid");
        };
        std::fs::write(pid_file(vm), format!("{pid}\n"))
            .with_context(|| format!("write {}", pid_file(vm).display()))?;
        // The failures that matter show in the first moments: no capabilities, no such
        // interface, the card's name in use. Watch for the socket the helper promises
        // once its radio is up - a fresh inode, not a crashed run's leftover.
        for _ in 0..150 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if helper.ended() {
                let _ = std::fs::remove_file(pid_file(vm));
                bail!(
                    "Wi-Fi: the helper ended at once:\n{}",
                    crate::runtime::tail(&log_file(vm), 15)
                );
            }
            let bound = match (before, std::fs::metadata(&socket).ok().map(|m| m.ino())) {
                (_, None) => false,
                (Some(old), Some(now)) => now != old,
                (None, Some(_)) => true,
            };
            if bound {
                progress(&format!(
                    "Wi-Fi: the guest shares the host's {} radio through a monitor vif of its own (helper pid {pid})",
                    w.iface
                ));
                return Ok(());
            }
        }
        // Alive but never ready: end it here, so a failed start leaves nothing running.
        signal(pid, libc::SIGTERM);
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if !crate::os::alive(pid) {
                break;
            }
        }
        if crate::os::alive(pid) {
            signal(pid, libc::SIGKILL);
        }
        std::fs::remove_file(pid_file(vm)).ok();
        bail!(
            "Wi-Fi: the helper never became ready:\n{}",
            crate::runtime::tail(&log_file(vm), 15)
        );
    }

    /// Ends the VM's helper, where one runs: SIGTERM, which the helper takes as a call to
    /// release the card, then SIGKILL a few seconds on. A stop without a helper is normal: a
    /// VM that was never given Wi-Fi, or a helper that ended with the card.
    pub fn stop_radio(vm: &Vm, progress: &mut dyn FnMut(&str)) {
        let Some(p) = helper_pid(vm) else {
            std::fs::remove_file(pid_file(vm)).ok();
            return;
        };
        signal(p, libc::SIGTERM);
        for _ in 0..40 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if !crate::os::alive(p) {
                break;
            }
        }
        if crate::os::alive(p) {
            signal(p, libc::SIGKILL);
            progress("Wi-Fi: the helper took SIGKILL to release the card");
        }
        std::fs::remove_file(pid_file(vm)).ok();
    }
}

/// A host that runs no helper: `--wifi` settings can only come from a Linux host, and nothing
/// is to stop when nothing was started.
#[cfg(not(target_os = "linux"))]
mod other {
    use super::*;

    pub fn stop_radio(_vm: &Vm, _progress: &mut dyn FnMut(&str)) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_choice() {
        let w = parse("host").unwrap().unwrap();
        assert_eq!(w.iface, "wlo1");
        let w = parse("host:enp3s0").unwrap().unwrap();
        assert_eq!(w.iface, "enp3s0");
        assert_eq!(parse("off").unwrap(), None);
        assert!(parse("wlo1").is_err());
        assert!(parse("host:").is_err());
        assert!(parse("host:WLO 1").is_err());
    }

    #[test]
    fn names_the_socket_for_the_vm() {
        let p = socket_path("tahoe");
        assert!(p.to_string_lossy().ends_with("wifi-tahoe.sock"), "{p:?}");
        assert!(p.to_string_lossy().len() <= 108);
    }

    /// The device rides bus pcie.0 alone in its slot, with the socket's path quoted for a
    /// QEMU option.
    #[test]
    fn adds_the_card_with_its_socket() {
        let a = device_arg("tahoe");
        assert!(
            a.starts_with("reims-wlan-pci,id=wlan,bus=pcie.0,addr=0x1c,netdev=wifi0,radio="),
            "{a}"
        );
        assert!(
            a.ends_with(&socket_path("tahoe").to_string_lossy().replace(',', ",,")),
            "{a}"
        );
    }

    /// The BSS's netdev keeps clear of net0's slirp network, and rides the host's bridge when
    /// the settings say so.
    #[test]
    fn the_bss_has_its_own_network() {
        assert_eq!(
            netdev(None).unwrap(),
            "user,id=wifi0,ipv6=off,net=192.168.108.0/24"
        );
        assert_eq!(
            bridge_netdev("br0", "/usr/libexec/qemu-bridge-helper"),
            "bridge,id=wifi0,br=br0,helper=/usr/libexec/qemu-bridge-helper"
        );
    }

    /// A VM's settings keep the radio as a `[wifi]` table, and leave it out without one.
    #[test]
    fn the_settings_keep_the_radio() {
        let mut c = crate::vm::tests::x86_64_config();
        assert!(!toml::to_string(&c).unwrap().contains("wifi"));
        c.wifi = Some(HostWifi {
            iface: "wlo1".into(),
            bridge: None,
        });
        let s = toml::to_string(&c).unwrap();
        assert!(s.contains("[wifi]\niface = \"wlo1\"\n"), "{s}");
        let back: crate::vm::VmConfig = toml::from_str(&s).unwrap();
        assert_eq!(back.wifi.unwrap().iface, "wlo1");
        c.wifi.as_mut().unwrap().bridge = Some("br0".into());
        let s = toml::to_string(&c).unwrap();
        assert!(s.contains("bridge = \"br0\""), "{s}");
        let back: crate::vm::VmConfig = toml::from_str(&s).unwrap();
        assert_eq!(back.wifi.unwrap().bridge.as_deref(), Some("br0"));
    }
}
