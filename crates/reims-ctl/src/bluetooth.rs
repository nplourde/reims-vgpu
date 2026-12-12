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
//! the controller at its boot. A QEMU that was killed could not give the adapter back, which
//! then has no driver and no `hciN`: the next start gives it back to btusb first
//! ([`unbound_adapters_in`]).

use anyhow::{Context, Result, bail};
use serde_json::json;
use std::path::{Path, PathBuf};

/// Why a VM cannot be given a host Bluetooth controller.
pub const ONLY: &str = "a host Bluetooth controller is for x86-64 VMs on Linux hosts";

/// The QEMU id of the device, and the name its adapter's file has in QMP's `getfd`.
pub const QEMU_ID: &str = "bt0";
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

/// The USB devices a start of the VM `c` puts on its controllers: the host's it is given, and
/// the Bluetooth device, after them, where it has one.
pub fn usb_devices(c: &crate::vm::VmConfig) -> usize {
    c.usb.len() + usize::from(c.bluetooth.is_some())
}

/// The bus the Bluetooth device goes on at a start: the one after the host's USB devices'
/// ([`crate::usb::start_buses`]).
pub fn bus(c: &crate::vm::VmConfig) -> Option<String> {
    c.bluetooth?;
    crate::usb::start_buses(c.profile, usb_devices(c)).pop()
}

/// The QMP `device_add` arguments of the device on `bus`, on the adapter's file `getfd` named.
pub fn device_add(bus: &str) -> serde_json::Value {
    json!({ "driver": "usb-bt-hci", "id": QEMU_ID, "bus": bus, "usbfs": FD_NAME })
}

/// Gives the running QEMU on `q` the adapter's file `fd` and adds the device on `bus`.
#[cfg(unix)]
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
    use std::path::Path;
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
            let given_back = super::unbound_adapters_in(sys)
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

    #[test]
    fn adds_the_device_on_the_file_getfd_named() {
        assert_eq!(
            device_add("xhci.0"),
            json!({ "driver": "usb-bt-hci", "id": "bt0", "bus": "xhci.0", "usbfs": "bt0-usb" })
        );
    }

    /// The device takes a port after the host's USB devices: on the first controller while it
    /// has room, else on the next, which the start then has.
    #[test]
    fn goes_on_a_port_after_the_hosts_usb_devices() {
        let mut c = crate::vm::tests::x86_64_config();
        assert_eq!(bus(&c), None);
        c.bluetooth = Some(crate::vm::HostBluetooth { hci: 0 });
        assert_eq!(bus(&c).as_deref(), Some("xhci.0"));
        assert_eq!(usb_devices(&c), 1);
        c.usb = (0..4)
            .map(|i| crate::vm::UsbDevice {
                id: format!("1234:000{i}"),
                port: None,
                name: String::new(),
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
        c.bluetooth = Some(crate::vm::HostBluetooth { hci: 1 });
        let s = toml::to_string(&c).unwrap();
        assert!(s.contains("[bluetooth]\nhci = 1\n"), "{s}");
        let back: crate::vm::VmConfig = toml::from_str(&s).unwrap();
        assert_eq!(back.bluetooth, Some(crate::vm::HostBluetooth { hci: 1 }));
    }

    /// A sysfs tree under `root` with the USB adapter 1-9 (bus 1, device 5), its HCI interface
    /// 1-9:1.0 bound to btusb where `bound`, and hci0 on it.
    #[cfg(unix)]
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

    #[cfg(unix)]
    fn sysfs_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("reims-ctl-bt-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    /// hciN leads to its USB device and that device's usbfs file.
    #[cfg(unix)]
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
    #[cfg(unix)]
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
