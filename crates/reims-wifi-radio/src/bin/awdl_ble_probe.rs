// Test/probe tooling for the AWDL Bluetooth-leak question. Not built by
// default: scripts/internal/build-awdl-ble-probe.sh builds this from
// source on demand, so its presence never affects a normal build.
//
// A macOS AWDL station advertises its AWDL capability, and the AWDL MAC
// address, over Bluetooth LE. These are Apple vendor-specific
// advertisements: the 16-bit Apple company ID 0x004C in a Manufacturer
// Specific Data structure, with the function code that carries an AWDL
// service hash, an 8-byte random seed and the AWDL MAC (Apple's own
// Continuity numbering). This program answers one measured question:
// does a given Linux Bluetooth adapter's LE transmit path put those
// frames on the air? It writes a vendor-specific advertisement and
// nothing else - never an AWDL frame, never an infrastructure
// association - so it holds nothing the Mac sniffer holds.
//
// Usage: awdl-ble-probe <subcommand> [args]
//
//   radio                          print adapters and whether each is
//                                  available (its rfkill block state)
//   start <mac>[,<mac>...] [--adapter N] [--handle N] [--seed HEX16]
//                                  [--duration SEC] [--no-mac-flag]
//                                  begin advertising: the vendor
//                                  manufacturer data (function 0x12,
//                                  seed, the AWDL MAC) and, unless
//                                  --no-mac-flag, a 16-bit service UUID
//                                  structure carrying MAC flag bytes.
//                                  Default duration 120 s; at its end
//                                  the instance is removed again.
//   stop [--adapter N] [--handle N] cancel that advertising instance
//   status [--adapter N]           probe the adapter: its address and
//                                  HCI version, the LE buffer size, and
//                                  whether it creates a periodic set at
//                                  all
//
// --adapter N names the hci device (default hci0); --handle N picks
// the advertising handle (default 1; a handle the host stack's own
// advertising holds answers Command Disallowed, so pass a higher
// one). The MAC is written
// in natural order (its first byte first), as the guest writes the
// awdl0 address into its advertisement; no host stack here gives a
// second sample to settle the byte order, so a capture that pairs with
// a macOS one decides whether it matches. The default seed is random
// per run; pass --seed to replay one.
//
// The controller holds LE advertising: an instance lives in the
// adapter until it is removed, so start, stop and status can be
// separate runs. The adapter must be up (the host stack powers it on;
// `bluetoothctl power on` otherwise): the probe never resets, blocks
// or powers an adapter itself. A run prints what it sends on stdout,
// with the time since its own start, for pairing with the sniffer's
// timestamps. Errors exit non-zero with a message on stderr; an
// adapter blocked by rfkill is refused, naming the switch to clear
// rather than advertising nothing.

use std::env;
use std::ffi::c_void;
use std::fmt::Write as _;
use std::fs;
use std::io::Read as _;
use std::mem::size_of;
use std::os::fd::RawFd;
use std::process::exit;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Apple's Bluetooth company ID.
const APPLE_COMPANY_ID: u16 = 0x004C;
/// The vendor function code an AWDL station's advertisement carries.
const AWDL_FUNCTION: u8 = 0x12;
/// The 16-bit service UUID an AWDL station's advertisement carries.
const AWDL_SERVICE_UUID: u16 = 0xFEAC;

// The kernel's `struct sockaddr_hci`: an address family, the adapter
// number and the socket channel. A raw-channel bind names one adapter
// by number; the adapter's own address is not part of the bind, and
// the name reads it from sysfs instead.
#[repr(C)]
struct SockaddrHci {
    hci_family: u16,
    hci_dev: u16,
    hci_channel: u16,
}

const AF_BLUETOOTH: i32 = 31;
const BTPROTO_HCI: i32 = 1;
const SOCK_RAW: i32 = 3;
/// The raw HCI channel: the one a socket sends HCI commands on, the
/// kernel passing them to the controller as BlueZ's own stack does.
/// The control channel (3) speaks the mgmt protocol, never raw
/// commands, and belongs to the host stack alone.
const HCI_CHANNEL_RAW: u16 = 0;

const SOL_HCI: i32 = 0;
const HCI_FILTER: i32 = 2;
/// The kernel's `struct hci_ufilter`: the packet types and events to
/// deliver, and a single-opcode filter this probe leaves at zero. A
/// fresh raw socket's filter is empty, so it receives nothing until
/// this is set.
#[repr(C)]
struct HciFilter {
    type_mask: u32,
    event_mask: [u32; 2],
    opcode: u16,
}

const HCI_OGF_INFO_PARAM: u16 = 0x04 << 10;
const HCI_OP_READ_LOCAL_VERSION: u16 = HCI_OGF_INFO_PARAM | 0x0001;
const HCI_OGF_LE: u16 = 0x08 << 10;
// The periodic-advertising commands, the kernel's own codes and
// shapes: set parameters creates the periodic set, set data carries
// the advertisement, set enable starts and stops the train, and
// remove advertising set ends the set.
const HCI_OP_LE_SET_PER_ADV_PARAMS: u16 = HCI_OGF_LE | 0x003E;
const HCI_OP_LE_SET_PER_ADV_DATA: u16 = HCI_OGF_LE | 0x003F;
const HCI_OP_LE_SET_PER_ADV_ENABLE: u16 = HCI_OGF_LE | 0x0040;
const HCI_OP_LE_REMOVE_ADV_SET: u16 = HCI_OGF_LE | 0x003C;
const HCI_OP_LE_READ_BUFFER_SIZE_V2: u16 = HCI_OGF_LE | 0x0060;

/// Prints to stderr and exits non-zero.
macro_rules! fail {
    ($($a:tt)*) => {{
        eprintln!($($a)*);
        exit(1);
    }};
}

// The socket calls, from libc with the kernel's own prototypes where
// libc has them, and by FFI where it types them only for BSD.
unsafe extern "C" {
    fn socket(domain: i32, ty: i32, protocol: i32) -> i32;
    fn sendto(
        sockfd: i32,
        buf: *const u8,
        len: usize,
        flags: i32,
        dest_addr: *const c_void,
        addrlen: u32,
    ) -> isize;
    fn close(sockfd: i32) -> i32;
}

fn dump_hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 3);
    for x in b {
        let _ = write!(s, "{x:02x} ");
    }
    s.trim_end().to_string()
}

/// Blocks up to `dur` for fd to be readable; true when it is.
fn wait_readable(fd: RawFd, dur: Duration) -> bool {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one descriptor, one pollfd alive for the call.
    let rc = unsafe { libc::poll(&mut pfd, 1, dur.as_millis().min(i32::MAX as u128) as i32) };
    rc > 0 && (pfd.revents & libc::POLLIN) != 0
}

/// A raw HCI socket bound to one adapter's raw channel, with its event
/// filter open. The adapter's address is what sysfs names for it.
struct HciCtl {
    fd: RawFd,
    addr: [u8; 6],
    start: Instant,
}

impl HciCtl {
    fn open(dev_id: u16) -> std::io::Result<Self> {
        // SAFETY: a socket call of constants fixed by the kernel UAPI.
        let fd = unsafe { socket(AF_BLUETOOTH, SOCK_RAW, BTPROTO_HCI) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let addr = SockaddrHci {
            hci_family: AF_BLUETOOTH as u16,
            hci_dev: dev_id,
            hci_channel: HCI_CHANNEL_RAW,
        };
        // The raw channel binds to its adapter by number. Binding
        // never powers the adapter on: a powered-off one answers the
        // first command's send with ENETDOWN, which command() names.
        let rc = unsafe {
            libc::bind(
                fd,
                &addr as *const SockaddrHci as *const libc::sockaddr,
                size_of::<SockaddrHci>() as u32,
            )
        };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            // SAFETY: fd is ours and unused after.
            unsafe { close(fd) };
            return Err(err);
        }
        // A fresh raw socket receives nothing: its filter starts
        // empty. Take every packet type and every event; waiting on
        // the answer's own opcode is the command walk's own work.
        let filter = HciFilter {
            type_mask: 0xffff_ffff,
            event_mask: [0xffff_ffff, 0xffff_ffff],
            opcode: 0,
        };
        // SAFETY: fd is ours; filter is readable for its size.
        let rc = unsafe {
            libc::setsockopt(
                fd,
                SOL_HCI,
                HCI_FILTER,
                &filter as *const HciFilter as *const c_void,
                size_of::<HciFilter>() as u32,
            )
        };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            // SAFETY: fd is ours and unused after.
            unsafe { close(fd) };
            return Err(err);
        }
        // sysfs names the adapter's own address in natural order.
        let mut addr_bytes = [0u8; 6];
        match fs::read_to_string(format!("/sys/class/bluetooth/hci{dev_id}/address")) {
            Ok(s) => {
                let parts: Vec<&str> = s.trim().split(':').collect();
                if parts.len() == 6 {
                    for (i, p) in parts.iter().enumerate() {
                        if let Ok(o) = u8::from_str_radix(p, 16) {
                            addr_bytes[i] = o;
                        }
                    }
                }
            }
            Err(_) => println!("note: hci{dev_id} address is not readable from sysfs"),
        }
        Ok(Self {
            fd,
            addr: addr_bytes,
            start: Instant::now(),
        })
    }

    fn stamp(&self) -> String {
        format!("{:9.1}ms", self.start.elapsed().as_secs_f64() * 1e3)
    }

    fn send(&self, opcode: u16, data: &[u8]) -> std::io::Result<()> {
        // A raw-channel send is one HCI command packet: the command
        // packet type, the opcode little-endian, the parameter length
        // and the parameters.
        let mut msg = Vec::with_capacity(4 + data.len());
        msg.push(0x01);
        msg.extend_from_slice(&opcode.to_le_bytes());
        msg.push(data.len() as u8);
        msg.extend_from_slice(data);
        // SAFETY: fd is ours and bound to the adapter's raw channel,
        // whose send takes no destination and no flags; msg lives for
        // the call.
        let n = unsafe { sendto(self.fd, msg.as_ptr(), msg.len(), 0, std::ptr::null(), 0) };
        if n < 0 {
            return Err(std::io::Error::last_os_error());
        }
        if (n as usize) != msg.len() {
            return Err(std::io::Error::other(format!(
                "short send: {n} of {} bytes for opcode {opcode:#06x}",
                msg.len()
            )));
        }
        println!("t={} SEND {opcode:#06x} {}", self.stamp(), dump_hex(&msg));
        Ok(())
    }

    /// One received event: its code and its body without the packet
    /// type, the code and the length byte. The raw channel delivers
    /// each event as one packet: 0x04, the code, the length, the body.
    fn recv(&self) -> std::io::Result<(u8, Vec<u8>)> {
        let mut buf = vec![0u8; 1024];
        // SAFETY: fd is ours; buf is writable for its length; no
        // source address is wanted, and NULL is what the kernel takes
        // for that.
        let n = unsafe {
            libc::recvfrom(
                self.fd,
                buf.as_mut_ptr() as *mut c_void,
                buf.len(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if n < 0 {
            return Err(std::io::Error::last_os_error());
        }
        if (n as usize) < 3 {
            return Err(std::io::Error::other(format!(
                "short HCI packet: {n} bytes"
            )));
        }
        if buf[0] != 0x04 {
            return Err(std::io::Error::other(format!(
                "HCI packet type {:#04x}, not an event",
                buf[0]
            )));
        }
        Ok((buf[1], buf[3..n as usize].to_vec()))
    }

    /// Sends a command and waits for its answer - the command
    /// complete or the command status, whichever the command answers
    /// with - returning that answer's status and return parameters.
    /// None means no answer within 2 s: a firmware that drops these
    /// opcodes rather than rejecting them, one of the two outcomes
    /// the probe looks for.
    fn command(&self, opcode: u16, data: &[u8]) -> std::io::Result<Option<(u8, Vec<u8>)>> {
        if let Err(e) = self.send(opcode, data) {
            if e.raw_os_error() == Some(libc::ENETDOWN) {
                return Err(std::io::Error::other(format!(
                    "{e}: the adapter is powered off or down; bring it up \
                     (`bluetoothctl power on`) - a blocked adapter was refused above"
                )));
            }
            return Err(e);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                println!(
                    "t={} no command complete or status for {opcode:#06x} in 2 s",
                    self.stamp()
                );
                return Ok(None);
            }
            if !wait_readable(self.fd, left) {
                continue;
            }
            let (event, body) = self.recv()?;
            // Command complete (0x0e) and command status (0x0f) both
            // open with the command credits, the status, and the
            // answered opcode little-endian; only the complete
            // carries return parameters.
            if (event != 0x0e && event != 0x0f) || body.len() < 4 {
                println!("t={} EVENT {event:#04x} {}", self.stamp(), dump_hex(&body));
                continue;
            }
            let answered = u16::from_le_bytes([body[2], body[3]]);
            if answered != opcode {
                println!(
                    "t={} EVENT {event:#04x} for {answered:#06x} {}",
                    self.stamp(),
                    dump_hex(&body)
                );
                continue;
            }
            let status = body[1];
            println!(
                "t={} {} status={status:#04x} {}",
                self.stamp(),
                if event == 0x0e { "COMPLETE" } else { "STATUS" },
                dump_hex(&body[4..])
            );
            return Ok(Some((status, body[4..].to_vec())));
        }
    }

    /// Removes one advertising set by its handle, the way every
    /// extended and periodic set is ended. The controller answers an
    /// unknown handle with an error status and changes nothing.
    fn remove_set(&self, handle: u16) -> std::io::Result<Option<u8>> {
        Ok(self
            .command(HCI_OP_LE_REMOVE_ADV_SET, &[handle as u8])?
            .map(|(status, _)| status))
    }
}

fn parse_mac(s: &str) -> [u8; 6] {
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() != 6 {
        fail!("bad MAC {s:?}: want six hex octets");
    }
    let mut out = [0u8; 6];
    for (i, p) in parts.iter().enumerate() {
        out[i] = u8::from_str_radix(p, 16).unwrap_or_else(|_| fail!("bad MAC octet {p:?}"));
    }
    out
}

/// The rfkill block state of this host's Bluetooth and wlan switches,
/// read the way the radio helper reads them.
struct Rfkill {
    bt_blocked: Vec<u32>,
    wlan_blocked: Vec<u32>,
}

fn read_rfkill() -> Rfkill {
    let mut bt_blocked = Vec::new();
    let mut wlan_blocked = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/class/rfkill") else {
        return Rfkill {
            bt_blocked,
            wlan_blocked,
        };
    };
    let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let read = |name: &str| -> Option<String> {
            fs::read_to_string(path.join(name))
                .ok()
                .map(|s| s.trim().to_string())
        };
        let (Some(kind), Some(soft), Some(hard), Some(index)) =
            (read("type"), read("soft"), read("hard"), read("index"))
        else {
            continue;
        };
        let Ok(index) = index.parse::<u32>() else {
            continue;
        };
        if soft != "1" && hard != "1" {
            continue;
        }
        match kind.as_str() {
            "wlan" => wlan_blocked.push(index),
            "bluetooth" => bt_blocked.push(index),
            _ => {}
        }
    }
    Rfkill {
        bt_blocked,
        wlan_blocked,
    }
}

/// This host's Bluetooth adapters as (hci number, blocked). The kernel
/// keeps rfkillN beside hciN on the kernels these hosts run; the probe
/// refuses a blocked adapter and names its switch.
fn adapters() -> Vec<(u16, bool)> {
    let rfkill = read_rfkill();
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/class/bluetooth") else {
        return out;
    };
    let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(dev) = name.strip_prefix("hci") else {
            continue;
        };
        let Ok(dev) = dev.parse::<u16>() else {
            continue;
        };
        out.push((dev, rfkill.bt_blocked.contains(&u32::from(dev))));
    }
    out
}

/// The advertising data: the AWDL UUID structure, then one Apple
/// manufacturer structure per interface - company ID little-endian,
/// function 0x12, the 8-byte seed, the AWDL MAC in natural order. Each
/// structure is length-prefixed, as the controller copies it verbatim.
fn build_advertisement(macs: &[[u8; 6]], seed: [u8; 8], with_mac_flag: bool) -> Vec<u8> {
    let mut ad = Vec::new();
    if with_mac_flag {
        // Complete list of 16-bit service UUIDs (0x07): the AWDL UUID
        // and the three MAC flag pairs a station carries with it.
        ad.extend_from_slice(&[
            0x09,
            0x07,
            (AWDL_SERVICE_UUID & 0xff) as u8,
            (AWDL_SERVICE_UUID >> 8) as u8,
            0x00,
            0x80,
            0x00,
            0x80,
            0x00,
            0x80,
        ]);
    }
    for mac in macs {
        // Length 0x12: the AD type, the company ID, the function code,
        // the seed and the MAC - 18 octets after the length byte.
        let mut m = vec![
            0x12,
            0xff,
            (APPLE_COMPANY_ID & 0xff) as u8,
            (APPLE_COMPANY_ID >> 8) as u8,
            AWDL_FUNCTION,
        ];
        m.extend_from_slice(&seed);
        m.extend_from_slice(mac);
        ad.extend_from_slice(&m);
    }
    ad
}

fn usage() -> ! {
    eprintln!(
        "usage: awdl-ble-probe radio\n\
         \x20      awdl-ble-probe start <mac>[,<mac>...] [--adapter N] [--handle N]\n\
         \x20                     [--seed HEX16] [--duration SEC] [--no-mac-flag]\n\
         \x20      awdl-ble-probe stop [--adapter N] [--handle N]\n\
         \x20      awdl-ble-probe status [--adapter N]"
    );
    exit(2);
}

struct Args {
    adapter: u16,
    handle: u16,
    duration: f64,
    seed: [u8; 8],
    with_mac_flag: bool,
}

fn parse_args(args: &[String]) -> Args {
    let mut a = Args {
        adapter: 0,
        handle: 1,
        duration: 120.0,
        seed: rand_seed(),
        with_mac_flag: true,
    };
    let mut i = 0;
    while i < args.len() {
        let val = |what: &str, i: &mut usize| -> String {
            *i += 1;
            args.get(*i).cloned().unwrap_or_else(|| {
                eprintln!("{what} wants a value");
                usage()
            })
        };
        match args[i].as_str() {
            "--adapter" => {
                let s = val("--adapter", &mut i);
                a.adapter = s.parse().unwrap_or_else(|_| {
                    eprintln!("--adapter wants an hci number");
                    usage()
                });
            }
            "--handle" => {
                let s = val("--handle", &mut i);
                let t = s.strip_prefix("0x").unwrap_or(&s);
                a.handle = u16::from_str_radix(t, 16)
                    .or_else(|_| s.parse())
                    .unwrap_or_else(|_| {
                        eprintln!("--handle wants a handle, decimal or 0x, 0..=0xEF");
                        usage()
                    });
            }
            "--duration" => {
                let s = val("--duration", &mut i);
                a.duration = s.parse().unwrap_or_else(|_| {
                    eprintln!("--duration wants seconds");
                    usage()
                });
            }
            "--seed" => {
                let s = val("--seed", &mut i);
                let t = s.strip_prefix("0x").unwrap_or(&s);
                if t.len() != 16 {
                    fail!("--seed wants 8 bytes as 16 hex digits");
                }
                for j in 0..8 {
                    a.seed[j] = u8::from_str_radix(&t[j * 2..j * 2 + 2], 16)
                        .unwrap_or_else(|_| fail!("bad seed hex {s:?}"));
                }
            }
            "--no-mac-flag" => a.with_mac_flag = false,
            other => {
                eprintln!("unknown flag {other:?}");
                usage();
            }
        }
        i += 1;
    }
    if a.handle > 0xEF {
        fail!(
            "handle {} is above the 0xEF the kernel range for users stops at",
            a.handle
        );
    }
    a
}

fn rand_seed() -> [u8; 8] {
    let mut out = [0u8; 8];
    if let Ok(mut f) = fs::File::open("/dev/urandom")
        && f.read_exact(&mut out).is_ok()
    {
        return out;
    }
    // xorshift off the clock if /dev/urandom is unreachable.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut x = (nanos ^ 0x9e37_79b9_7f4a_7c15) | 1;
    for o in out.iter_mut() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *o = (x & 0xff) as u8;
    }
    out
}

/// The refusal shared by every command that could not reach the
/// adapter: its own errno and what to check for it.
fn open_failed(dev: u16, err: &std::io::Error) -> ! {
    match err.raw_os_error() {
        // The raw channel's bind refuses an adapter another process
        // holds exclusively on the user channel.
        Some(libc::EBUSY) => fail!(
            "hci{dev} raw channel: {err} - another process holds the adapter on the \
             HCI user channel (a firmware or experimental tool does that); stop it first",
        ),
        Some(libc::ENODEV) => fail!(
            "hci{dev} raw channel: {err} - no such adapter; `awdl-ble-probe radio` \
             lists this host's",
        ),
        Some(libc::EACCES) | Some(libc::EPERM) => {
            fail!(
                "hci{dev} raw channel: {err} - raw HCI sockets need CAP_NET_RAW; run it with sudo",
            )
        }
        _ => fail!("hci{dev} raw channel: {err}"),
    }
}

fn open_or_fail(adapter: u16) -> HciCtl {
    match HciCtl::open(adapter) {
        Ok(c) => c,
        Err(e) => open_failed(adapter, &e),
    }
}

fn cmd_radio() {
    let ad = adapters();
    if ad.is_empty() {
        println!("no Bluetooth adapters under /sys/class/bluetooth");
        return;
    }
    for (dev, blocked) in ad {
        println!(
            "hci{dev}: {}",
            if blocked {
                "BLOCKED - clear its rfkill switch"
            } else {
                "available"
            }
        );
    }
}

fn cmd_stop(a: Args) {
    let ctl = open_or_fail(a.adapter);
    // Stop the train before removing the set: some controllers refuse
    // to remove a running one. A failed disable is no reason to skip
    // the remove, which says the last word.
    match ctl.command(HCI_OP_LE_SET_PER_ADV_ENABLE, &[0, a.handle as u8]) {
        Ok(Some((0, _))) => {}
        Ok(Some((s, _))) => println!("disable: status {s:#04x} (trying the remove anyway)"),
        Ok(None) => println!("disable: the controller never answered (trying the remove anyway)"),
        Err(e) => println!("disable failed: {e} (trying the remove anyway)"),
    }
    match ctl.remove_set(a.handle) {
        Ok(Some(0)) => println!("handle {} removed", a.handle),
        Ok(Some(s)) => fail!(
            "handle {} not removed: status {s:#04x} (0x12 is \"invalid HCI handle\") - \
             no set with that handle is live on this adapter",
            a.handle
        ),
        Ok(None) => fail!("the controller never answered the remove command"),
        Err(e) => fail!("remove handle {}: {e}", a.handle),
    }
}

/// Whether this controller can hold a periodic advertising set at all:
/// the parameters command creates one, and remove takes it away
/// again. The refusal, or the silence, is the answer the probe wants,
/// and both name it.
fn probe_periodic_support(ctl: &HciCtl, handle: u16) -> Result<(), String> {
    // The kernel's parameters shape, the command that also creates
    // the set: the handle, the interval 100 ms in 1.25 ms units as
    // min and max, and no periodic advertising properties.
    let mut p = vec![handle as u8];
    p.extend_from_slice(&80u16.to_le_bytes());
    p.extend_from_slice(&80u16.to_le_bytes());
    p.extend_from_slice(&0u16.to_le_bytes());
    match ctl.command(HCI_OP_LE_SET_PER_ADV_PARAMS, &p) {
        Ok(Some((0, _))) => {
            let _ = ctl.remove_set(handle);
            Ok(())
        }
        Ok(Some((s, _))) => Err(format!(
            "set params answered status {s:#04x} (0x01 unknown command, 0x0c command \
             disallowed - the handle is held by the host stack, so pass a higher \
             --handle, 0x11 command not supported, 0x12 invalid parameters): this \
             controller holds no periodic advertising set at this handle, so the \
             probe cannot advertise there - the M7's firmware answers 0x11 this way"
        )),
        Ok(None) => Err(
            "the controller never answered set params: its firmware drops these \
             opcodes rather than rejecting them, so nothing could be advertised - \
             the other M7-style outcome"
                .to_string(),
        ),
        Err(e) => Err(format!("set params: {e}")),
    }
}

fn cmd_status(a: Args) {
    let ctl = open_or_fail(a.adapter);
    println!("hci{} adapter address {}", a.adapter, dump_hex(&ctl.addr));
    // HCI Version 0x09 is Bluetooth 5.0, where extended and periodic
    // advertising live: the version answers even when the advertising
    // commands do not, so this names the floor before the probe below
    // can fail silently.
    match ctl.command(HCI_OP_READ_LOCAL_VERSION, &[]) {
        Ok(Some((0, rp))) if rp.len() >= 8 => println!(
            "hci version {:#04x}, revision {:#06x}; lmp version {:#04x}, manufacturer \
             {:#06x}, lmp subversion {:#06x}",
            rp[0],
            u16::from_le_bytes([rp[1], rp[2]]),
            rp[3],
            u16::from_le_bytes([rp[4], rp[5]]),
            u16::from_le_bytes([rp[6], rp[7]]),
        ),
        Ok(Some((0, _))) => println!("read local version answered too few parameters"),
        Ok(Some((s, _))) => println!("read local version status {s:#04x}"),
        Ok(None) => println!("the controller never answered read local version"),
        Err(e) => println!("read local version failed: {e}"),
    }
    // The LE buffer size v2 is the smallest command that tells whether
    // this controller speaks the extended family at all: an old or
    // partial firmware never answers it. Its answer names the data
    // lengths the adapter carries.
    match ctl.command(HCI_OP_LE_READ_BUFFER_SIZE_V2, &[]) {
        Ok(Some((0, rp))) if rp.len() >= 6 => println!(
            "le buffer size v2: acl {} octets x {}, iso {} octets x {}",
            u16::from_le_bytes([rp[0], rp[1]]),
            rp[2],
            u16::from_le_bytes([rp[3], rp[4]]),
            rp[5],
        ),
        Ok(Some((0, _))) => println!("read buffer size v2 answered too few parameters"),
        Ok(Some((s, _))) => println!("read buffer size v2 status {s:#04x}"),
        Ok(None) => println!(
            "the controller never answered read buffer size v2: it does not \
             implement the extended-advertising commands"
        ),
        Err(e) => println!("read buffer size v2 failed: {e}"),
    }
    match probe_periodic_support(&ctl, a.handle) {
        Ok(()) => println!(
            "handle {} creates and removes: periodic advertising works",
            a.handle
        ),
        Err(why) => fail!("{why}"),
    }
}

fn cmd_start(macs: Vec<[u8; 6]>, a: Args) {
    // Refuse a blocked adapter before anything else, and name the
    // switch; a blocked wlan switch is the guest's card and no business
    // of this probe.
    let rfkill = read_rfkill();
    if rfkill.bt_blocked.contains(&u32::from(a.adapter)) {
        fail!(
            "the Bluetooth adapter of hci{} is soft- or hard-blocked; clear it \
             (`rfkill unblock bluetooth`, and the hard switch if it is set) before \
             advertising",
            a.adapter
        );
    }
    if !rfkill.wlan_blocked.is_empty() {
        let blocked = rfkill
            .wlan_blocked
            .iter()
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        println!(
            "note: wlan rfkill switch {blocked} is blocked; this probe never touches it, \
             and a blocked Wi-Fi card is the guest's, not the probe's to clear"
        );
    }
    let ctl = open_or_fail(a.adapter);
    println!("hci{} adapter address {}", a.adapter, dump_hex(&ctl.addr));
    // The controller must be able to hold a periodic set before the
    // probe claims it is advertising: a silent firmware would accept
    // nothing and answer nothing, and the probe would print a success
    // line beside an empty channel.
    if let Err(why) = probe_periodic_support(&ctl, a.handle) {
        fail!("{why}");
    }

    let ad = build_advertisement(&macs, a.seed, a.with_mac_flag);
    // The set's data buffer bounds the advertisement. The kernel's
    // default set data length is 31 octets unless the adapter says
    // more; keep the floor and say so rather than overflow the set.
    if ad.len() > 31 {
        fail!(
            "the advertisement is {} octets and the periodic set data is 31: pass one \
             interface, or --no-mac-flag to drop the service-UUID structure",
            ad.len()
        );
    }

    // Parameters: the kernel's own seven - the handle, the interval
    // 100 ms in 1.25 ms units (80) as min and max, and no periodic
    // advertising properties. This is also the command that creates
    // the set, right after the support probe removed its own.
    let mut p = vec![a.handle as u8];
    p.extend_from_slice(&80u16.to_le_bytes());
    p.extend_from_slice(&80u16.to_le_bytes());
    p.extend_from_slice(&0u16.to_le_bytes());
    match ctl.command(HCI_OP_LE_SET_PER_ADV_PARAMS, &p) {
        Ok(Some((0, _))) => {}
        Ok(Some((s, _))) => {
            let _ = ctl.remove_set(a.handle);
            fail!("set params: status {s:#04x} (the set is removed again)")
        }
        Ok(None) => fail!("the controller never answered set params"),
        Err(e) => fail!("set params: {e}"),
    }
    // Data: the complete-data operation, the length, then the
    // advertising information, as the kernel's own command carries
    // them.
    let mut p = vec![a.handle as u8, 0x03, ad.len() as u8];
    p.extend_from_slice(&ad);
    match ctl.command(HCI_OP_LE_SET_PER_ADV_DATA, &p) {
        Ok(Some((0, _))) => {}
        Ok(Some((s, _))) => {
            let _ = ctl.remove_set(a.handle);
            fail!("set data: status {s:#04x} (the set is removed again)")
        }
        Ok(None) => fail!("the controller never answered set data"),
        Err(e) => fail!("set data: {e}"),
    }
    // Enable then handle: the train runs until a `stop` or this
    // run's end.
    let p = [1u8, a.handle as u8];
    match ctl.command(HCI_OP_LE_SET_PER_ADV_ENABLE, &p) {
        Ok(Some((0, _))) => {}
        Ok(Some((s, _))) => {
            let _ = ctl.remove_set(a.handle);
            fail!(
                "enable: status {s:#04x} - the set exists and carries the \
                 advertisement; this is where a firmware that refuses the class \
                 answers (the set is removed again)",
            )
        }
        Ok(None) => fail!("the controller never answered enable"),
        Err(e) => fail!("enable: {e}"),
    }
    println!(
        "advertising handle {}: seed {} mac {} ({} octets): {}",
        a.handle,
        dump_hex(&a.seed),
        macs.iter()
            .map(|m| dump_hex(m))
            .collect::<Vec<_>>()
            .join(", "),
        ad.len(),
        dump_hex(&ad)
    );

    // Advertise for the duration, draining events so the queue stays
    // empty; then remove the set and report what is left live.
    let started = Instant::now();
    println!("advertising for {:.0} s", a.duration);
    while started.elapsed().as_secs_f64() < a.duration {
        if wait_readable(ctl.fd, Duration::from_millis(200))
            && let Ok((event, body)) = ctl.recv()
        {
            println!("t={} EVENT {event:#04x} {}", ctl.stamp(), dump_hex(&body));
        }
    }
    println!("duration over: removing handle {}", a.handle);
    match ctl.remove_set(a.handle) {
        Ok(Some(0)) => println!("handle {} removed", a.handle),
        Ok(Some(s)) => println!("handle {} remove status {s:#04x}", a.handle),
        Ok(None) => println!("handle {} remove: no answer", a.handle),
        Err(e) => println!("handle {} remove failed: {e}", a.handle),
    }
    // A census of every handle would re-set the parameters of sets
    // this run does not own, so the run only says what it did: a
    // second run's create on the same handle answers already-exists
    // if anything was left advertising.
    println!(
        "run done: the set was made and removed by this process; `awdl-ble-probe \
         status --handle {}` says whether anything is still held",
        a.handle
    );
}

fn main() {
    let raw: Vec<String> = env::args().skip(1).collect();
    let Some((sub, rest)) = raw.split_first().map(|(a, b)| (a.as_str(), b.to_vec())) else {
        usage();
    };
    match sub {
        "radio" => cmd_radio(),
        "start" => {
            let mut rest = rest;
            let macs = match rest.first() {
                Some(s) if !s.starts_with("--") => {
                    let s = rest.remove(0);
                    s.split(',')
                        .map(|m| parse_mac(m.trim()))
                        .collect::<Vec<_>>()
                }
                _ => {
                    eprintln!("start wants the AWDL MAC address (comma-separate two)");
                    usage();
                }
            };
            cmd_start(macs, parse_args(&rest));
        }
        "stop" => cmd_stop(parse_args(&rest)),
        "status" => cmd_status(parse_args(&rest)),
        other => {
            eprintln!("unknown subcommand {other:?}");
            usage();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mac(s: &str) -> [u8; 6] {
        parse_mac(s)
    }

    #[test]
    fn advertisement_layout() {
        // One interface, flags on: the UUID structure (10 octets:
        // length 0x09, type 0x07, 0xFEAC little-endian, three flag
        // pairs) then one manufacturer structure (length 0x12, type
        // 0xff, 0x004C little-endian, function 0x12, the seed, the MAC
        // in natural order).
        let seed = [0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08];
        let ad = build_advertisement(&[mac("aa:3f:75:94:19:5a")], seed, true);
        assert_eq!(ad.len(), 10 + 19);
        assert_eq!(
            &ad[0..10],
            &[0x09, 0x07, 0xac, 0xfe, 0x00, 0x80, 0x00, 0x80, 0x00, 0x80]
        );
        assert_eq!(ad[10], 0x12, "the length covers its 18 octets");
        assert_eq!(ad[11], 0xff, "manufacturer data AD type");
        assert_eq!(
            &ad[12..14],
            &[0x4c, 0x00],
            "Apple company ID, little-endian"
        );
        assert_eq!(ad[14], AWDL_FUNCTION);
        assert_eq!(&ad[15..23], &seed, "the 8-byte seed follows the function");
        assert_eq!(
            &ad[23..29],
            &[0xaa, 0x3f, 0x75, 0x94, 0x19, 0x5a],
            "the AWDL MAC follows the seed in natural order"
        );
    }

    #[test]
    fn two_interfaces_stack_manufacturers() {
        let ad = build_advertisement(
            &[mac("aa:3f:75:94:19:5a"), mac("ba:10:00:00:00:01")],
            [0u8; 8],
            true,
        );
        assert_eq!(ad.len(), 10 + 19 + 19);
        assert_eq!(&ad[29..31], &[0x12, 0xff], "second manufacturer structure");
        assert_eq!(&ad[42..48], &[0xba, 0x10, 0, 0, 0, 1]);
    }

    #[test]
    fn no_mac_flag_drops_the_uuid_structure() {
        let ad = build_advertisement(&[mac("aa:3f:75:94:19:5a")], [0u8; 8], false);
        assert_eq!(ad.len(), 19);
        assert_eq!(ad[0], 0x12);
        assert_eq!(ad[1], 0xff);
    }

    #[test]
    fn every_structure_is_length_prefixed() {
        // Each AD structure's length byte covers the rest of itself,
        // so a sniffer's TLV walk lands on the next structure's length
        // byte and ends exactly at the end.
        let ad = build_advertisement(
            &[mac("aa:3f:75:94:19:5a"), mac("ba:10:00:00:00:01")],
            [0u8; 8],
            true,
        );
        let mut at = 0;
        let mut kinds = Vec::new();
        while at < ad.len() {
            let len = ad[at] as usize;
            assert!(len >= 1 && at + 1 + len <= ad.len(), "TLV walk at {at}");
            kinds.push(ad[at + 1]);
            at += 1 + len;
        }
        assert_eq!(at, ad.len(), "the walk lands exactly at the end");
        assert_eq!(kinds, vec![0x07, 0xff, 0xff]);
    }

    #[test]
    fn one_interface_fits_the_set_data_floor() {
        // The probe refuses more than 31 octets; one interface fits
        // with and without the UUID structure.
        let ad = build_advertisement(&[mac("aa:3f:75:94:19:5a")], [0u8; 8], false);
        assert!(ad.len() <= 31);
        let ad = build_advertisement(&[mac("aa:3f:75:94:19:5a")], [0u8; 8], true);
        assert!(ad.len() <= 31);
    }

    #[test]
    fn parse_mac_order() {
        assert_eq!(
            mac("aa:3f:75:94:19:5a"),
            [0xaa, 0x3f, 0x75, 0x94, 0x19, 0x5a]
        );
    }
}
