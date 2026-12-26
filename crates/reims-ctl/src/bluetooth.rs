//! A host Bluetooth controller given to a VM, `set --bluetooth host[:hciN]`: QEMU's
//! `usb-bt-hci` (vendor/qemu's `hw/usb/dev-bt-hci.c`), a USB Bluetooth dongle in the guest whose
//! HCI traffic goes to the host's USB Bluetooth adapter. QEMU takes the adapter's interfaces
//! from the host's driver (btusb) through its usbfs file, `/dev/bus/usb/BBB/DDD`, which needs no
//! privilege beyond opening that file, as USB passthrough does (`reims-ctl usb`); btusb has set
//! the adapter up, firmware and all, and leaves it so. The guest's USB requests never reach the
//! hardware, and while the VM runs the host's Bluetooth stack (BlueZ) has no controller; QEMU
//! gives the adapter back to btusb when the device goes or QEMU exits.
//!
//! A start opens the file and hands it to QEMU with QMP's `getfd`, then adds the device with
//! `device_add`, as soon as QMP answers: before the guest's firmware has run, so the guest finds
//! the controller at its boot. QEMU gives the adapter back to btusb when the device goes or QEMU
//! exits cleanly; a QEMU that was killed could not, which leaves the adapter with no driver and
//! no `hciN`: `give_back_orphans`, which a start, a status and a doctor call, gives every such
//! adapter back, and `unbound_adapters_in` is how it finds them.

#[cfg(target_os = "linux")] // only the Linux paths bail and build QMP arguments
use anyhow::bail;
use anyhow::{Context, Result};
#[cfg(target_os = "linux")] // the QMP arguments of the device Linux starts
use serde_json::json;
use std::path::{Path, PathBuf};

/// Why a VM cannot be given a host Bluetooth controller.
pub const ONLY: &str = "a host Bluetooth controller is for x86-64 VMs on Linux hosts";

/// The QEMU id of the device, and the name its adapter's file has in QMP's `getfd`.
#[cfg(target_os = "linux")] // the device Linux starts
pub const QEMU_ID: &str = "bt0";
#[cfg(target_os = "linux")] // the device Linux starts
const FD_NAME: &str = "bt0-usb";

/// `--bluetooth`'s value: `host` (hci0), `host:hciN` or `host:N`, for the controller; `off`
/// for none.
pub fn parse(s: &str) -> Result<Option<u16>> {
    let bad = || format!("--bluetooth takes host, host:hciN or off, not {s:?}");
    match s {
        "off" | "none" => Ok(None),
        "host" => Ok(Some(0)),
        _ => {
            let n = s.strip_prefix("host:").with_context(bad)?;
            let n = n.strip_prefix("hci").unwrap_or(n);
            n.parse::<u16>().map(Some).ok().with_context(bad)
        }
    }
}

/// How a VM's info names its controller.
pub fn describe(hci: u16) -> String {
    format!("the host's hci{hci}, while the VM runs")
}

/// The USB device of the controller `hciN` under the sysfs `sys`, where it is one: its sysfs
/// device is a USB interface, whose parent is the device.
pub fn usb_dir_in(sys: &Path, hci: u16) -> Option<PathBuf> {
    let dev = std::fs::canonicalize(sys.join(format!("class/bluetooth/hci{hci}/device"))).ok()?;
    let usb = dev.parent()?;
    usb.join("busnum").exists().then(|| usb.to_path_buf())
}

/// The usbfs file of the USB device at the sysfs `dir`.
#[cfg(target_os = "linux")] // the Linux sysfs scan
pub fn usb_file_in(dir: &Path) -> Option<PathBuf> {
    let num = |f: &str| -> Option<u32> {
        std::fs::read_to_string(dir.join(f))
            .ok()?
            .trim()
            .parse()
            .ok()
    };
    Some(PathBuf::from(format!(
        "/dev/bus/usb/{:03}/{:03}",
        num("busnum")?,
        num("devnum")?
    )))
}

/// The USB Bluetooth adapters under the sysfs `sys` whose HCI interface (class e0, 01, 01) no
/// driver has: one a killed QEMU took and could not give back, as one a QEMU runs has the
/// usbfs driver.
#[cfg(target_os = "linux")] // the Linux sysfs scan, and the tests that fake it
pub fn unbound_adapters_in(sys: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(sys.join("bus/usb/devices")) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some((_, iface)) = name.split_once(':') else {
            continue;
        };
        let attr = |f: &str| std::fs::read_to_string(e.path().join(f)).unwrap_or_default();
        if iface.ends_with(".0")
            && attr("bInterfaceClass").trim() == "e0"
            && attr("bInterfaceSubClass").trim() == "01"
            && attr("bInterfaceProtocol").trim() == "01"
            && std::fs::symlink_metadata(e.path().join("driver")).is_err()
            && let Some(dev) = std::fs::canonicalize(e.path())
                .ok()
                .and_then(|p| Some(p.parent()?.to_path_buf()))
        {
            found.push(dev);
        }
    }
    found.sort();
    found
}

/// The host controller `hciN`'s USB vendor and product IDs, where it is a USB device.
pub fn usb_ids(hci: u16) -> Option<(u16, u16)> {
    let usb = usb_dir_in(Path::new("/sys"), hci)?;
    let id = |f: &str| {
        let s = std::fs::read_to_string(usb.join(f)).ok()?;
        u16::from_str_radix(s.trim(), 16).ok()
    };
    Some((id("idVendor")?, id("idProduct")?))
}

/// Refuses a VM that is given its host controller's own USB device too (`reims-ctl usb`): the
/// passthrough would take the controller from the host's driver, under the channel.
#[cfg(target_os = "linux")] // asked only by the Linux start
pub fn refuse_passthrough(c: &crate::vm::VmConfig, hci: u16) -> Result<()> {
    let Some((v, p)) = usb_ids(hci) else {
        return Ok(());
    };
    for u in &c.usb {
        if u.ids().ok() == Some((v, p)) {
            bail!(
                "{}: hci{hci} is the USB device {v:04x}:{p:04x}, which the VM is given too: \
                 take it back (reims-ctl usb {} --remove {v:04x}:{p:04x}) or set --bluetooth off",
                c.name,
                c.name
            );
        }
    }
    Ok(())
}

/// The USB devices a start of the VM `c` puts on its controllers: the host's it is given, its
/// webcam where it asks for one, and the Bluetooth device, after them, where it has one. A
/// webcam asked for and not found is counted still: it leaves the Bluetooth device a port
/// further along, never one it shares.
pub fn usb_devices(c: &crate::vm::VmConfig) -> usize {
    c.usb.len() + usize::from(!c.webcam.is_off()) + usize::from(c.bluetooth.is_some())
}

/// The vendor ID of the MediaTek combo cards this works with: macOS drives their Bluetooth with
/// MediaTek's own driver, so with any other adapter's kexts the guest shows a dead adapter.
pub const MEDIATEK_VENDOR: u16 = 0x0e8d;

/// What `set --bluetooth` and a start say where `hciN` is not a MediaTek's, where its IDs are
/// known; None where it is one, or the host says nothing.
pub fn mediatek_warning(hci: u16) -> Option<String> {
    let (v, p) = usb_ids(hci)?;
    (v != MEDIATEK_VENDOR).then(|| {
        format!(
            "hci{hci} is {v:04x}:{p:04x}: the guest's Bluetooth kexts are MediaTek's, so Bluetooth will not work in it"
        )
    })
}

/// The vendor and product of the USB device at the sysfs `dir`.
fn ids_in(dir: &Path) -> Option<(u16, u16)> {
    let id =
        |f: &str| u16::from_str_radix(std::fs::read_to_string(dir.join(f)).ok()?.trim(), 16).ok();
    Some((id("idVendor")?, id("idProduct")?))
}

/// The stable identity of the controller `hciN` under the sysfs `sys`: what its USB device is,
/// and the port it sits on.
pub fn usb_path_in(sys: &Path, hci: u16) -> Option<crate::vm::UsbPath> {
    let dir = usb_dir_in(sys, hci)?;
    let (vendor, product) = ids_in(&dir)?;
    Some(crate::vm::UsbPath {
        vendor,
        product,
        port: dir.file_name()?.to_string_lossy().into_owned(),
    })
}

/// [`usb_path_in`] on the host's sysfs.
pub fn usb_path(hci: u16) -> Option<crate::vm::UsbPath> {
    usb_path_in(Path::new("/sys"), hci)
}

/// The index of the controller whose HCI interface sits on the USB device `dev`.
#[cfg(target_os = "linux")] // the Linux sysfs scan
fn hci_of_in(sys: &Path, dev: &Path) -> Option<u16> {
    let want = std::fs::canonicalize(dev).ok()?;
    hci_numbers_in(sys).into_iter().find(|n| {
        std::fs::canonicalize(sys.join(format!("class/bluetooth/hci{n}/device")))
            .ok()
            .is_some_and(|d| d.parent() == Some(want.as_path()))
    })
}

/// Every `N` with a class/bluetooth/hciN under the sysfs `sys`.
#[cfg(target_os = "linux")] // the Linux sysfs scan
fn hci_numbers_in(sys: &Path) -> Vec<u16> {
    let Ok(entries) = std::fs::read_dir(sys.join("class/bluetooth")) else {
        return Vec::new();
    };
    let mut v: Vec<u16> = entries
        .flatten()
        .filter_map(|e| {
            e.file_name()
                .to_string_lossy()
                .strip_prefix("hci")
                .and_then(|n| n.parse().ok())
        })
        .collect();
    v.sort();
    v
}

/// The controller of the stable identity `want` under the sysfs `sys`: the one on that port
/// wearing those IDs, or, where the controller was moved, any one wearing them. None where the
/// device is not there at all, which is how a start tells a moved index from a missing adapter.
#[cfg(target_os = "linux")] // the Linux sysfs scan
pub fn hci_at_in(sys: &Path, want: &crate::vm::UsbPath) -> Option<u16> {
    let dev = sys.join("bus/usb/devices").join(&want.port);
    if ids_in(&dev) == Some((want.vendor, want.product))
        && let Some(h) = hci_of_in(sys, &dev)
    {
        return Some(h);
    }
    hci_numbers_in(sys).into_iter().find(|n| {
        usb_dir_in(sys, *n).is_some_and(|d| ids_in(&d) == Some((want.vendor, want.product)))
    })
}

/// [`hci_at_in`] on the host's sysfs.
#[cfg(target_os = "linux")] // asked only by usb_path, which is Linux-only
pub fn hci_at(want: &crate::vm::UsbPath) -> Option<u16> {
    hci_at_in(Path::new("/sys"), want)
}

/// The controller a start opens: what the saved identity points at now, since Linux numbers
/// `hciN` in probe order and a controller a killed QEMU let go of comes back as the next
/// number, not its old one; the saved index where there is no identity or it finds nothing.
#[cfg(target_os = "linux")] // the Linux adapter file
pub fn open_hci(b: &crate::vm::HostBluetooth) -> u16 {
    b.usb.as_ref().and_then(hci_at).unwrap_or(b.hci)
}

/// The unbound HCI drivers under the sysfs `sys` no running QEMU holds ([`held_adapters`]),
/// which is what to give back: a running QEMU's adapter is unbound in just the same way, and
/// reconnecting it under QEMU's feet is not a give-back. What the tests see; [`give_back`] acts
/// on it.
#[cfg(target_os = "linux")] // the Linux unbind, and the tests that fake it
pub fn to_give_back_in(sys: &Path, held: &[PathBuf]) -> Vec<PathBuf> {
    unbound_adapters_in(sys)
        .into_iter()
        .filter(|d| !held.contains(d))
        .collect()
}

/// The sysfs directories of the USB devices the running VMs hold as their adapters, from the
/// registry: their saved port path, the index as it still resolves where an older setting has
/// none, each as [`adapter_dir_in`] resolves it, so they compare with what
/// `unbound_adapters_in` finds. None where the registry or a VM in it cannot be read: what
/// such a VM holds is unknown, and an adapter it may be running on is not to be given back.
pub fn held_adapters() -> Option<Vec<PathBuf>> {
    let sys = Path::new("/sys");
    let mut held = Vec::new();
    let reg = crate::vm::Registry::load().ok()?;
    for e in &reg.vms {
        let vm = crate::vm::Vm::load(&e.dir).ok()?;
        let Some(b) = &vm.config.bluetooth else {
            continue;
        };
        if !crate::runtime::running(&vm) {
            continue;
        }
        held.extend(adapter_dir_in(sys, b));
    }
    Some(held)
}

/// Reconnects every host USB Bluetooth adapter whose driver the kernel left unbound and no
/// running VM holds: what a `kill -9`ed QEMU and a suspend whose resume never came leave an
/// adapter that answers nothing until something puts it back. A start, a status and a doctor
/// call it; [`give_back`] does it, and the host takes seconds to bring a controller back.
pub fn give_back_orphans() -> usize {
    held_adapters().map_or(0, |held| give_back(Path::new("/sys"), &held))
}

/// The adapter of the VM's setting `b`, as sysfs knows it now: its saved port, the index as it
/// still resolves where the setting is an older one. None where the device is gone. The path is
/// the device's own, under the `/sys/bus/usb/devices` link, as `unbound_adapters_in` gives
/// it: the two are compared.
pub fn adapter_dir_in(sys: &Path, b: &crate::vm::HostBluetooth) -> Option<PathBuf> {
    b.usb
        .as_ref()
        .and_then(|u| std::fs::canonicalize(sys.join("bus/usb/devices").join(&u.port)).ok())
        .or_else(|| usb_dir_in(sys, b.hci))
}

/// Reconnects the VM's own adapter, where it has no driver: what this VM's QEMU leaves, however
/// it ended — an adapter with no driver is one the host cannot see and the next start cannot
/// open. Whether it is an orphan needs no running-VM check: this VM's stop just ended its hold,
/// and two VMs on one adapter is a setting error the next [`give_back_orphans`] sorts out.
#[cfg(target_os = "linux")] // the Linux unbind at a stop
pub fn give_back_vm(b: &crate::vm::HostBluetooth) -> usize {
    let sys = Path::new("/sys");
    adapter_dir_in(sys, b)
        .filter(|d| unbound_adapters_in(sys).contains(d))
        .map(|d| give_back_exact(std::slice::from_ref(&d)))
        .unwrap_or(0)
}

#[cfg(target_os = "linux")]
pub use linux::{give_back, give_back_exact};

#[cfg(not(target_os = "linux"))]
pub fn give_back(_sys: &Path, _held: &[PathBuf]) -> usize {
    0
}

/// The bus the Bluetooth device goes on at a start: the one after the host's USB devices'
/// ([`crate::usb::start_buses`]).
#[cfg(target_os = "linux")] // the device Linux starts, and the tests that check its args
pub fn bus(c: &crate::vm::VmConfig) -> Option<String> {
    c.bluetooth.as_ref()?;
    crate::usb::start_buses(c.profile, usb_devices(c)).pop()
}

/// The QMP `device_add` arguments of the device on `bus`, on the adapter's file `getfd` named.
#[cfg(target_os = "linux")] // the device Linux starts, and the tests that check its args
pub fn device_add(bus: &str) -> serde_json::Value {
    json!({ "driver": "usb-bt-hci", "id": QEMU_ID, "bus": bus, "usbfs": FD_NAME })
}

/// Gives the running QEMU on `q` the adapter's file `fd` and adds the device on `bus`.
#[cfg(target_os = "linux")] // the device Linux starts
pub fn attach(q: &mut crate::qmp::Qmp, fd: std::os::fd::BorrowedFd, bus: &str) -> Result<()> {
    q.execute_with_fd("getfd", Some(json!({ "fdname": FD_NAME })), fd)?;
    q.execute("device_add", Some(device_add(bus)))?;
    Ok(())
}

#[cfg(target_os = "linux")]
pub use linux::adapter;

#[cfg(target_os = "linux")]
mod linux {
    use anyhow::{Context, Result, bail};
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    // Linux's <linux/usbdevice_fs.h>, which libc does not have.
    #[repr(C)]
    struct UsbdevfsIoctl {
        ifno: libc::c_int,
        ioctl_code: libc::c_int,
        data: *mut libc::c_void,
    }
    /// `_IOWR('U', 18, struct usbdevfs_ioctl)`
    const USBDEVFS_IOCTL: libc::c_ulong = (3 << 30)
        | ((std::mem::size_of::<UsbdevfsIoctl>() as libc::c_ulong) << 16)
        | (0x55 << 8)
        | 18;
    /// `_IO('U', 23)`
    const USBDEVFS_CONNECT: libc::c_int = (0x55 << 8) | 23;

    fn open(file: &Path) -> std::io::Result<OwnedFd> {
        Ok(std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(file)?
            .into())
    }

    /// Has the host's driver take the USB device `file`'s interface 0 again.
    fn reconnect(file: &Path) -> std::io::Result<()> {
        let fd = open(file)?;
        let mut io = UsbdevfsIoctl {
            ifno: 0,
            ioctl_code: USBDEVFS_CONNECT,
            data: std::ptr::null_mut(),
        };
        // SAFETY: USBDEVFS_IOCTL on a usbfs file, with a usbdevfs_ioctl that lives through it.
        if unsafe { libc::ioctl(fd.as_raw_fd(), USBDEVFS_IOCTL as _, &mut io) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// The USB adapter of `hciN`, opened for QEMU. Where there is no `hciN`, the adapters a
    /// killed QEMU left with no driver go back to btusb first, which brings their controllers
    /// back, in a few seconds at most.
    pub fn adapter(hci: u16) -> Result<OwnedFd> {
        let sys = Path::new("/sys");
        let named = || sys.join(format!("class/bluetooth/hci{hci}")).exists();
        let mut dir = super::usb_dir_in(sys, hci);
        if dir.is_none() && !named() {
            let given_back = super::held_adapters()
                .map(|held| super::to_give_back_in(sys, &held))
                .unwrap_or_default()
                .iter()
                .filter_map(|d| super::usb_file_in(d))
                .filter(|f| reconnect(f).is_ok())
                .count();
            for _ in 0..if given_back > 0 { 50 } else { 0 } {
                std::thread::sleep(Duration::from_millis(100));
                dir = super::usb_dir_in(sys, hci);
                if dir.is_some() {
                    break;
                }
            }
        }
        let Some(dir) = dir else {
            if named() {
                bail!("Bluetooth: hci{hci} is not a USB adapter, which is all a VM can be given");
            }
            bail!(
                "Bluetooth: the host has no controller hci{hci} (in use by another VM, or none; \
                 bluetoothctl list shows the host's)"
            );
        };
        let file = super::usb_file_in(&dir)
            .with_context(|| format!("read hci{hci}'s USB device in {}", dir.display()))?;
        open(&file).map_err(|e| {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                anyhow::anyhow!(
                    "Bluetooth: you may not open hci{hci}'s USB device {} ({e}): \
                     scripts/install-ctl.sh's udev rule lets you, as for USB passthrough \
                     (reims-ctl usb --help)",
                    file.display()
                )
            } else {
                anyhow::Error::new(e)
                    .context(format!("open hci{hci}'s USB device {}", file.display()))
            }
        })
    }

    /// Puts exactly the adapters in `dirs` back under btusb, and returns how many came back.
    pub fn give_back_exact(dirs: &[PathBuf]) -> usize {
        dirs.iter()
            .filter_map(|d| super::usb_file_in(d))
            .filter(|f| reconnect(f).is_ok())
            .count()
    }

    /// Puts the adapters [`super::to_give_back_in`] picks back under btusb, and returns how
    /// many came back; each takes the host seconds to show up again as an `hciN`.
    pub fn give_back(sys: &Path, held: &[PathBuf]) -> usize {
        give_back_exact(&super::to_give_back_in(sys, held))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_choice() {
        assert_eq!(parse("host").unwrap(), Some(0));
        assert_eq!(parse("host:hci1").unwrap(), Some(1));
        assert_eq!(parse("host:2").unwrap(), Some(2));
        assert_eq!(parse("off").unwrap(), None);
        assert!(parse("hci0").is_err());
        assert!(parse("host:hcix").is_err());
    }

    /// A stand-in for /sys as Linux lays it out: the device at `pci.0/usb1/1-1` is the real
    /// directory, and what `devices/` lists — `1-1` and its HCI interface `1-1:1.0` — are links
    /// into it, so canonicalizing an interface finds the device under it. The interface wears
    /// nothing when `usb_bound` is false, which is how a killed QEMU leaves an adapter.
    #[cfg(target_os = "linux")] // Linux's sysfs layout, made with symlinks
    fn fake_sys(usb_bound: bool) -> PathBuf {
        static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!(
            "reims-ctl-btsys-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let real = root.join("bus/usb/devices/pci.0/usb1/1-1");
        let iface = real.join("1-1:1.0");
        std::fs::create_dir_all(&iface).unwrap();
        std::fs::write(real.join("idVendor"), "0e8d\n").unwrap();
        std::fs::write(real.join("idProduct"), "06fd\n").unwrap();
        std::fs::write(real.join("busnum"), "1\n").unwrap();
        std::fs::write(real.join("devnum"), "3\n").unwrap();
        for (f, v) in [
            ("bInterfaceClass", "e0"),
            ("bInterfaceSubClass", "01"),
            ("bInterfaceProtocol", "01"),
        ] {
            std::fs::write(iface.join(f), v).unwrap();
        }
        if usb_bound {
            std::fs::create_dir_all(root.join("bus/usb/devices/driver/btintel")).unwrap();
            std::os::unix::fs::symlink("../../../../driver/btintel", iface.join("driver")).unwrap();
        }
        let shown = root.join("bus/usb/devices");
        std::fs::create_dir_all(&shown).unwrap();
        std::os::unix::fs::symlink("pci.0/usb1/1-1", shown.join("1-1")).unwrap();
        std::os::unix::fs::symlink("pci.0/usb1/1-1/1-1:1.0", shown.join("1-1:1.0")).unwrap();
        let hci = root.join("class/bluetooth/hci0");
        std::fs::create_dir_all(&hci).unwrap();
        std::os::unix::fs::symlink("../../../bus/usb/devices/1-1:1.0", hci.join("device")).unwrap();
        root
    }

    #[cfg(target_os = "linux")] // its /sys stand-in is Linux's layout
    #[test]
    fn finds_the_unbound_adapter_and_leaves_a_running_vm_s_alone() {
        let free = fake_sys(false);
        let found = unbound_adapters_in(&free);
        // What it finds is the device under the link, where its ids and usbfs file are.
        assert_eq!(found, vec![free.join("bus/usb/devices/pci.0/usb1/1-1")]);
        // The held adapter is one a running VM's QEMU has; nothing gives it back.
        assert!(to_give_back_in(&free, &found).is_empty());
        // Another adapter, unbound: given back.
        assert_eq!(
            to_give_back_in(&free, &[PathBuf::from("/sys/bus/usb/devices/2-1")]),
            found
        );
        // Bound is not unbound.
        assert!(unbound_adapters_in(&fake_sys(true)).is_empty());
    }

    #[cfg(target_os = "linux")] // its fake_sys tree is Linux's layout
    #[test]
    fn a_saved_port_names_the_same_directory_the_unbound_scan_finds() {
        // The saved port is a name under the /sys/bus/usb/devices link; the scan gives the
        // device under it. A held adapter must compare equal, or a running VM's adapter
        // reads as an orphan and its own stop never gives it back.
        let sys = fake_sys(false);
        let b = crate::vm::HostBluetooth {
            hci: 7,
            usb: Some(crate::vm::UsbPath {
                vendor: 0x0e8d,
                product: 0x06fd,
                port: "1-1".into(),
            }),
        };
        let held = adapter_dir_in(&sys, &b).unwrap();
        assert_eq!(vec![held.clone()], unbound_adapters_in(&sys));
        assert!(to_give_back_in(&sys, &[held]).is_empty());
        // An index-only setting resolves to the same directory.
        let by_index = crate::vm::HostBluetooth { hci: 0, usb: None };
        assert_eq!(adapter_dir_in(&sys, &by_index), adapter_dir_in(&sys, &b));
    }

    #[cfg(target_os = "linux")] // its fake_sys tree is Linux's layout
    #[test]
    fn names_the_adapter_by_what_it_is_not_by_which_number_it_wore() {
        let sys = fake_sys(false);
        let want = crate::vm::UsbPath {
            vendor: 0x0e8d,
            product: 0x06fd,
            port: "1-1".into(),
        };
        // The identity points at it.
        assert_eq!(hci_at_in(&sys, &want), Some(0));
        assert_eq!(usb_path_in(&sys, 0).unwrap(), want);
        // A wrong id on the port is no adapter; and a moved port still finds it by its ids.
        let other = crate::vm::UsbPath {
            vendor: 0x0a12,
            product: 0x06fd,
            ..want.clone()
        };
        assert_eq!(hci_at_in(&sys, &other), None);
        let moved = crate::vm::UsbPath {
            port: "9-9".into(),
            ..want.clone()
        };
        assert_eq!(hci_at_in(&sys, &moved), Some(0));
    }

    #[cfg(target_os = "linux")] // device_add is the QMP arguments Linux starts with
    #[test]
    fn adds_the_device_on_the_file_getfd_named() {
        assert_eq!(
            device_add("xhci.0"),
            json!({ "driver": "usb-bt-hci", "id": "bt0", "bus": "xhci.0", "usbfs": "bt0-usb" })
        );
    }

    /// The device takes a port after the host's USB devices: on the first controller while it
    /// has room, else on the next, which the start then has.
    #[cfg(target_os = "linux")] // bus is the bus Linux starts the device on
    #[test]
    fn goes_on_a_port_after_the_hosts_usb_devices() {
        let mut c = crate::vm::tests::x86_64_config();
        assert_eq!(bus(&c), None);
        c.bluetooth = Some(crate::vm::HostBluetooth { hci: 0, usb: None });
        assert_eq!(bus(&c).as_deref(), Some("xhci.0"));
        assert_eq!(usb_devices(&c), 1);
        c.usb = (0..4)
            .map(|i| crate::vm::UsbDevice {
                id: format!("1234:000{i}"),
                port: None,
                name: String::new(),
                serial: None,
            })
            .collect();
        assert_eq!(usb_devices(&c), 5);
        assert_eq!(bus(&c).as_deref(), Some("xhci1.0"));
        assert_eq!(crate::usb::controllers(c.profile, usb_devices(&c)), 2);
    }

    /// A VM's settings keep the choice as a `[bluetooth]` table, and leave it out without one.
    #[test]
    fn the_settings_keep_the_controller() {
        let mut c = crate::vm::tests::x86_64_config();
        assert!(!toml::to_string(&c).unwrap().contains("bluetooth"));
        c.bluetooth = Some(crate::vm::HostBluetooth { hci: 1, usb: None });
        let s = toml::to_string(&c).unwrap();
        assert!(s.contains("[bluetooth]\nhci = 1\n"), "{s}");
        let back: crate::vm::VmConfig = toml::from_str(&s).unwrap();
        assert_eq!(
            back.bluetooth,
            Some(crate::vm::HostBluetooth { hci: 1, usb: None })
        );
    }

    /// A sysfs tree under `root` with the USB adapter 1-9 (bus 1, device 5), its HCI interface
    /// 1-9:1.0 bound to btusb where `bound`, and hci0 on it.
    #[cfg(target_os = "linux")] // Linux's sysfs layout, made with symlinks
    fn sysfs(root: &Path, bound: bool) {
        use std::os::unix::fs::symlink;
        let dev = root.join("devices/usb1/1-9");
        let iface = dev.join("1-9:1.0");
        std::fs::create_dir_all(&iface).unwrap();
        for (f, v) in [
            ("busnum", "1"),
            ("devnum", "5"),
            ("idVendor", "0e8d"),
            ("idProduct", "0608"),
        ] {
            std::fs::write(dev.join(f), format!("{v}\n")).unwrap();
        }
        for (f, v) in [
            ("bInterfaceClass", "e0"),
            ("bInterfaceSubClass", "01"),
            ("bInterfaceProtocol", "01"),
        ] {
            std::fs::write(iface.join(f), format!("{v}\n")).unwrap();
        }
        std::fs::create_dir_all(root.join("bus/usb/devices")).unwrap();
        symlink(&dev, root.join("bus/usb/devices/1-9")).unwrap();
        symlink(&iface, root.join("bus/usb/devices/1-9:1.0")).unwrap();
        if bound {
            std::fs::create_dir_all(root.join("drivers/btusb")).unwrap();
            symlink(root.join("drivers/btusb"), iface.join("driver")).unwrap();
            std::fs::create_dir_all(root.join("class/bluetooth/hci0")).unwrap();
            symlink(&iface, root.join("class/bluetooth/hci0/device")).unwrap();
        }
    }

    #[cfg(target_os = "linux")] // its tests fake Linux's sysfs
    fn sysfs_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("reims-ctl-bt-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    /// hciN leads to its USB device and that device's usbfs file.
    #[cfg(target_os = "linux")] // usb_file_in and unbound_adapters_in are the Linux sysfs scan
    #[test]
    fn finds_the_adapters_usbfs_file() {
        let root = sysfs_root("bound");
        sysfs(&root, true);
        let dir = usb_dir_in(&root, 0).unwrap();
        assert!(dir.ends_with("devices/usb1/1-9"), "{}", dir.display());
        assert_eq!(
            usb_file_in(&dir).unwrap(),
            PathBuf::from("/dev/bus/usb/001/005")
        );
        assert_eq!(usb_dir_in(&root, 1), None);
        assert!(unbound_adapters_in(&root).is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// An adapter whose HCI interface has no driver, as a killed QEMU leaves it, is found to be
    /// given back.
    #[cfg(target_os = "linux")] // unbound_adapters_in is the Linux sysfs scan
    #[test]
    fn finds_an_adapter_left_with_no_driver() {
        let root = sysfs_root("unbound");
        sysfs(&root, false);
        assert_eq!(usb_dir_in(&root, 0), None);
        let found = unbound_adapters_in(&root);
        assert_eq!(found.len(), 1);
        assert!(
            found[0].ends_with("devices/usb1/1-9"),
            "{}",
            found[0].display()
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A file passed beside QMP's command comes out on the other end as a copy of it.
    #[cfg(unix)]
    #[test]
    fn passes_a_file_beside_bytes() {
        use std::io::{Read, Seek, Write};
        use std::os::fd::AsFd;
        let (a, b) = crate::os::UnixStream::pair().unwrap();
        let mut f = tempfile_in_target();
        f.write_all(b"hello").unwrap();
        crate::os::send_with_fd(&a, b"{\"x\":1}\n", f.as_fd()).unwrap();
        let mut buf = [0u8; 64];
        let (n, fd) = crate::os::recv_with_fd(&b, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"{\"x\":1}\n");
        let mut copy = std::fs::File::from(fd.unwrap());
        copy.rewind().unwrap();
        let mut s = String::new();
        copy.read_to_string(&mut s).unwrap();
        assert_eq!(s, "hello");
    }

    #[cfg(unix)]
    fn tempfile_in_target() -> std::fs::File {
        let p = std::env::temp_dir().join(format!("reims-ctl-bt-{}", std::process::id()));
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&p)
            .unwrap();
        std::fs::remove_file(&p).unwrap();
        f
    }
}
