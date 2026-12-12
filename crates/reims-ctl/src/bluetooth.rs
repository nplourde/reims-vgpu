//! A host Bluetooth controller given to a VM, `set --bluetooth host[:hciN]`: QEMU's
//! `usb-bt-hci` (vendor/qemu's `hw/usb/dev-bt-hci.c`), a USB Bluetooth dongle in the guest whose
//! HCI traffic goes to the host's controller over Linux's HCI user channel (HCI_CHANNEL_USER).
//! The host's driver keeps the hardware, firmware and all: the guest's USB requests never
//! reach it, and while the VM runs the host's Bluetooth stack (BlueZ) has no controller; it gets
//! the controller back when QEMU closes the channel, at the VM's stop.
//!
//! The kernel gives the user channel only to a process with CAP_NET_ADMIN in the initial user
//! namespace, which reims-ctl and its QEMU seldom are: never in a rootless container (distrobox,
//! toolbox). A start opens it itself where it can, and else asks the broker
//! ([`BROKER_SCRIPT`]), a small root process on the host that opens the channel for the user it
//! serves and passes it over a Unix socket in the user's runtime directory ([`broker_socket`]).
//! The start then hands the channel to QEMU with QMP's `getfd` and adds the device with
//! `device_add`, as soon as QMP answers: before the guest's firmware has run, so the guest finds
//! the controller at its boot.

use anyhow::{Context, Result, bail};
use serde_json::json;
use std::path::PathBuf;

/// Why a VM cannot be given a host Bluetooth controller.
pub const ONLY: &str = "a host Bluetooth controller is for x86-64 VMs on Linux hosts";

/// The QEMU id of the device, and the name its channel has in QMP's `getfd`.
pub const QEMU_ID: &str = "bt0";
const FD_NAME: &str = "bt0-hci";

/// The broker: a Python 3 script, run as root on the host, `reims-ctl bluetooth-broker | sudo
/// python3 -`.
pub const BROKER_SCRIPT: &str = include_str!("bluetooth-broker.py");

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

/// The host's command that starts the broker: through the distrobox `container` (its
/// `CONTAINER_ID`) where reims-ctl runs in one, since the host may not run reims-ctl itself.
pub fn broker_command(container: Option<&str>) -> String {
    match container {
        Some(c) if !c.is_empty() => {
            format!("distrobox enter {c} -- reims-ctl bluetooth-broker | sudo python3 -")
        }
        _ => "reims-ctl bluetooth-broker | sudo python3 -".into(),
    }
}

/// The host's systemd service of the broker serving `uid`, which scripts/install-ctl.sh
/// installs: an instance of `reims-ctl-bluetooth@.service`.
pub fn service(uid: u32) -> String {
    format!("reims-ctl-bluetooth@{uid}.service")
}

/// The socket the broker serving `uid` listens on.
pub fn broker_socket(uid: u32) -> PathBuf {
    PathBuf::from(format!("/run/user/{uid}/reims-ctl-bluetooth.sock"))
}

/// The host controller `hciN`'s USB vendor and product IDs, where it is a USB device: from its
/// sysfs device, the USB interface, whose parent is the device.
pub fn usb_ids(hci: u16) -> Option<(u16, u16)> {
    let dev = std::fs::canonicalize(format!("/sys/class/bluetooth/hci{hci}/device")).ok()?;
    let usb = dev.parent()?;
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

/// The QMP `device_add` arguments of the device on `bus`, on the channel `getfd` named.
pub fn device_add(bus: &str) -> serde_json::Value {
    json!({ "driver": "usb-bt-hci", "id": QEMU_ID, "bus": bus, "fd": FD_NAME })
}

/// Gives the running QEMU on `q` the channel `fd` and adds the device on `bus`.
#[cfg(unix)]
pub fn attach(q: &mut crate::qmp::Qmp, fd: std::os::fd::BorrowedFd, bus: &str) -> Result<()> {
    q.execute_with_fd("getfd", Some(json!({ "fdname": FD_NAME })), fd)?;
    q.execute("device_add", Some(device_add(bus)))?;
    Ok(())
}

#[cfg(target_os = "linux")]
pub use linux::channel;

#[cfg(target_os = "linux")]
mod linux {
    use anyhow::{Context, Result, bail};
    use std::io::{self, Read, Write};
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::time::Duration;

    // Linux's <net/bluetooth/hci_sock.h>, which libc does not have.
    const BTPROTO_HCI: libc::c_int = 1;
    const HCI_CHANNEL_USER: u16 = 1;
    /// `_IOW('H', 202, int)`
    const HCIDEVDOWN: libc::c_ulong = 0x4004_48ca;

    #[repr(C)]
    struct SockaddrHci {
        family: libc::sa_family_t,
        dev: u16,
        channel: u16,
    }

    /// The user channel of `hciN`, opened by this process: it needs CAP_NET_ADMIN in the
    /// initial user namespace. A controller up in the host's stack is taken down first, as the
    /// channel binds only to one that is down; the stack can bring it up in between, so a bind
    /// tries a few times.
    pub fn open(hci: u16) -> io::Result<OwnedFd> {
        // SAFETY: socket(2) with constant arguments.
        let raw = unsafe {
            libc::socket(
                libc::AF_BLUETOOTH,
                libc::SOCK_RAW | libc::SOCK_CLOEXEC,
                BTPROTO_HCI,
            )
        };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: raw is a socket this function opened and owns.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let addr = SockaddrHci {
            family: libc::AF_BLUETOOTH as libc::sa_family_t,
            dev: hci,
            channel: HCI_CHANNEL_USER,
        };
        let mut err = io::Error::from_raw_os_error(libc::EBUSY);
        for _ in 0..20 {
            // SAFETY: addr is a sockaddr_hci of its size.
            let r = unsafe {
                libc::bind(
                    raw,
                    (&addr as *const SockaddrHci).cast(),
                    std::mem::size_of::<SockaddrHci>() as libc::socklen_t,
                )
            };
            if r == 0 {
                return Ok(fd);
            }
            err = io::Error::last_os_error();
            if !matches!(err.raw_os_error(), Some(libc::EBUSY | libc::EALREADY)) {
                break;
            }
            // SAFETY: an ioctl on the socket with an int argument.
            unsafe { libc::ioctl(raw, HCIDEVDOWN as _, libc::c_int::from(hci)) };
            std::thread::sleep(Duration::from_millis(100));
        }
        Err(err)
    }

    /// The user channel of `hciN` for a start: opened here where this process may, else from
    /// the broker on [`super::broker_socket`].
    pub fn channel(hci: u16) -> Result<OwnedFd> {
        match open(hci) {
            Ok(fd) => return Ok(fd),
            Err(e) if e.raw_os_error() == Some(libc::EPERM) => {}
            Err(e) if e.raw_os_error() == Some(libc::ENODEV) => {
                bail!("the host has no Bluetooth controller hci{hci}")
            }
            Err(e) => return Err(e).with_context(|| format!("take hci{hci}'s user channel")),
        }
        // SAFETY: getuid cannot fail.
        let uid = unsafe { libc::getuid() };
        let sock = super::broker_socket(uid);
        let s = crate::os::UnixStream::connect(&sock).map_err(|e| {
            anyhow::anyhow!(
                "Bluetooth: reims-ctl may not take hci{hci} itself, and no broker answers on {} \
                 ({e}). scripts/install-ctl.sh installs the broker as the host's service \
                 {}; on the host, sudo systemctl enable --now {} starts it, or run it in a \
                 terminal on the host, outside any container:\n  {}\nOr set --bluetooth off",
                sock.display(),
                super::service(uid),
                super::service(uid),
                super::broker_command(std::env::var("CONTAINER_ID").ok().as_deref())
            )
        })?;
        s.set_read_timeout(Some(Duration::from_secs(15)))?;
        (&s).write_all(format!("hci {hci}\n").as_bytes())?;
        let mut buf = [0u8; 512];
        let (n, fd) = crate::os::recv_with_fd(&s, &mut buf)
            .with_context(|| format!("read the broker on {}", sock.display()))?;
        let mut reply = String::from_utf8_lossy(&buf[..n]).into_owned();
        if !reply.ends_with('\n') {
            let mut more = String::new();
            let _ = (&s).read_to_string(&mut more);
            reply.push_str(&more);
        }
        match (reply.trim_end().strip_prefix("ok"), fd) {
            (Some(_), Some(fd)) => Ok(fd),
            _ => bail!(
                "Bluetooth: the broker did not give hci{hci}'s channel: {}",
                reply.trim_end().trim_start_matches("error ")
            ),
        }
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
    fn adds_the_device_on_the_channel_getfd_named() {
        assert_eq!(
            device_add("xhci.0"),
            json!({ "driver": "usb-bt-hci", "id": "bt0", "bus": "xhci.0", "fd": "bt0-hci" })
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

    #[test]
    fn names_the_brokers_command_through_the_container() {
        assert_eq!(
            broker_command(None),
            "reims-ctl bluetooth-broker | sudo python3 -"
        );
        assert_eq!(
            broker_command(Some("fedora")),
            "distrobox enter fedora -- reims-ctl bluetooth-broker | sudo python3 -"
        );
    }

    #[test]
    fn the_broker_is_on_the_users_runtime_directory() {
        assert_eq!(
            broker_socket(1000),
            PathBuf::from("/run/user/1000/reims-ctl-bluetooth.sock")
        );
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
