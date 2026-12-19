//! A hand-rolled generic-netlink client for the three nl80211 operations the helper
//! must own: resolve the nl80211 family, create a virtual interface, delete one.
//!
//! Everything else the helper does is plain sockets: the frame path is AF_PACKET on the
//! monitor interface (which is what tcpdump and the spikes read).
//!
//! No privileged step may shell out: the helper is meant to run with *file*
//! capabilities, which the kernel does not carry across a fork+exec into `ip`(8) or
//! `iw`, so link state and channel live here as netlink too. Every command number and
//! attribute in this file was read off the running kernel's own uapi header with the C
//! compiler (build container, kernel 7.3.6, 2026-12-14); the numbers differ from what
//! any given memory of an older kernel says, and a wrong one is an EINVAL with no name.

use anyhow::{Context, Result, bail};
use std::os::unix::io::RawFd;

// Netlink / generic netlink constants (linux/netlink.h).
// libc carries both: AF_NETLINK is 16, and NETLINK_GENERIC is 16 too, a coincidence that
// hand-written copies of them get wrong.
const AF_NETLINK: i32 = libc::AF_NETLINK;
const NETLINK_GENERIC: i32 = 16; // linux/netlink.h, where libc has no name for it
const NLM_F_REQUEST: u16 = 0x01;
const NLM_F_ACK: u16 = 0x04;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const GENL_ID_CTRL: u16 = 0x10;
const CTRL_CMD_GETFAMILY: u8 = 3;
// linux/genetlink.h's enum ctrl_attr, counted from UNSPEC: ID is 1, NAME 2.
const CTRL_ATTR_FAMILY_ID: u16 = 1;
const CTRL_ATTR_FAMILY_NAME: u16 = 2;

// nl80211 constants (linux/nl80211.h), only those this file sends; values from the
// running kernel's header, per the module doc - not from memory.
const NL80211_CMD_GET_INTERFACE: u8 = 5;
const NL80211_CMD_SET_INTERFACE: u8 = 6;
const NL80211_CMD_NEW_INTERFACE: u8 = 7;
const NL80211_CMD_DEL_INTERFACE: u8 = 8;
const NL80211_CMD_SET_CHANNEL: u8 = 65;
// The AP anchor: START_AP (15) and STOP_AP (16) start and stop beaconing on an
// AP vif. The anchor exists to give the phy a channel context, which is what
// the MT7921's injection path needs before it puts any frame on the air
// (measured: 14k monitor-injected frames without one, tx_packets stayed 0);
// its beacon carries our own SSID and asks nothing of anyone. iw refuses to
// create AP vifs without hostapd, but that is iw's own refusal: the kernel
// and this firmware take the vif (Supported interface modes lists AP, and the
// phy's combinations allow `#{AP} <= 1`).
const NL80211_CMD_START_AP: u8 = 15;
const NL80211_CMD_STOP_AP: u8 = 16;
const NL80211_ATTR_WIPHY: u16 = 1;
const NL80211_ATTR_IFINDEX: u16 = 3;
const NL80211_ATTR_IFNAME: u16 = 4;
const NL80211_ATTR_IFTYPE: u16 = 5;
const NL80211_ATTR_WIPHY_FREQ: u16 = 38;
// START_AP's beacon parameters, per nl80211_start_ap: interval, DTIM period,
// the beacon head and an auth type (0, WLAN_AUTH_OPEN) are what an in-kernel-
// SME driver needs; no tail, so mac80211 builds the TIM itself.
const NL80211_ATTR_BEACON_INTERVAL: u16 = 12;
const NL80211_ATTR_DTIM_PERIOD: u16 = 13;
const NL80211_ATTR_BEACON_HEAD: u16 = 14;
const NL80211_ATTR_AUTH_TYPE: u16 = 53;
/// `nl80211_iftype`: 3 is AP, 6 is monitor.
pub const IFTYPE_AP: u32 = 3;
pub const IFTYPE_MONITOR: u32 = 6;

/// An open generic-netlink socket with the nl80211 family resolved.
pub struct Nl80211 {
    fd: RawFd,
    seq: u32,
    family: u16,
}

impl Nl80211 {
    /// Opens the socket and resolves `nl80211`'s family id (a GETFAMILY round trip).
    pub fn open() -> Result<Self> {
        let fd = unsafe {
            libc::socket(
                AF_NETLINK,
                libc::SOCK_RAW | libc::SOCK_CLOEXEC,
                NETLINK_GENERIC,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error()).context("socket(NETLINK_GENERIC)");
        }
        // Connect so we can use send/recv; netlink answers at portid 0. Built by
        // zeroing then writing fields: libc's `nl_pad` is a private padding type, so a
        // struct literal will not compile.
        let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        addr.nl_family = AF_NETLINK as u16;
        addr.nl_pid = 0; // the kernel assigns our portid
        addr.nl_groups = 0;
        let rc = unsafe {
            libc::connect(
                fd,
                std::ptr::addr_of!(addr).cast::<libc::sockaddr>(),
                std::mem::size_of::<libc::sockaddr_nl>() as u32,
            )
        };
        if rc < 0 {
            let e = std::io::Error::last_os_error();
            unsafe { libc::close(fd) };
            return Err(e).context("connect(netlink)");
        }
        let mut me = Self {
            fd,
            seq: 1,
            family: 0,
        };
        // The family id we need to look up is the nl80211 family itself, addressed
        // through the controller family GENL_ID_CTRL.
        let mut attrs = Vec::new();
        attr_str(&mut attrs, CTRL_ATTR_FAMILY_NAME, "nl80211");
        let body = me
            .xmit(GENL_ID_CTRL, CTRL_CMD_GETFAMILY, &attrs)
            .context("nl80211: resolve the family id")?;
        let mut r = body.get(4..).unwrap_or(&[]); // past the genlmsghdr
        me.family = 0;
        while let Some((ty, payload)) = next_attr(&mut r) {
            if ty == CTRL_ATTR_FAMILY_ID && payload.len() >= 2 {
                me.family = u16::from_le_bytes([payload[0], payload[1]]);
            }
        }
        if me.family == 0 {
            bail!("nl80211 family id missing from the GETFAMILY reply");
        }
        Ok(me)
    }

    /// Creates `<name>` of `iftype` on phy `wiphy`, returning its ifindex. The caller
    /// owns the spike-proven recipe around it: delete the old vif first, bring this one
    /// up, and set its channel while up (see `radio.rs`).
    pub fn new_interface(&mut self, wiphy: u32, name: &str, iftype: u32) -> Result<u32> {
        let mut attrs = Vec::new();
        attr_u32(&mut attrs, NL80211_ATTR_WIPHY, wiphy);
        attr_str(&mut attrs, NL80211_ATTR_IFNAME, name);
        attr_u32(&mut attrs, NL80211_ATTR_IFTYPE, iftype);
        self.xmit(self.family, NL80211_CMD_NEW_INTERFACE, &attrs)
            .map(|_| ())
            .with_context(|| format!("nl80211 NEW_INTERFACE {name}"))?;
        // Read the index back from sysfs rather than parsing the reply, which carries a
        // whole interface record for no benefit.
        if_index(name).with_context(|| format!("after NEW_INTERFACE {name}"))
    }

    /// The 802.11 interface type of the vif at `ifindex`: GET_INTERFACE, whose reply is
    /// a NEW_INTERFACE record like the one at creation; `NL80211_ATTR_IFTYPE` out of it.
    /// The type is not in sysfs (every wifi netdev reads ARPHRD_ETHER whatever its 802.11
    /// mode), so this is the only way to see one re-typed behind the helper's back.
    pub fn iftype(&mut self, ifindex: u32) -> Result<u32> {
        let mut attrs = Vec::new();
        attr_u32(&mut attrs, NL80211_ATTR_IFINDEX, ifindex);
        let body = self
            .xmit(self.family, NL80211_CMD_GET_INTERFACE, &attrs)
            .with_context(|| format!("nl80211 GET_INTERFACE ifindex {ifindex}"))?;
        let mut r = body.get(4..).unwrap_or(&[]); // past the genlmsghdr
        while let Some((ty, payload)) = next_attr(&mut r) {
            if ty == NL80211_ATTR_IFTYPE && payload.len() >= 4 {
                return Ok(u32::from_le_bytes([
                    payload[0], payload[1], payload[2], payload[3],
                ]));
            }
        }
        bail!("nl80211 GET_INTERFACE ifindex {ifindex}: no IFTYPE in the reply")
    }

    /// Re-types the vif at `ifindex`: NL80211_CMD_SET_INTERFACE, the command a wifi
    /// daemon uses to take an interface over. Asking for the type the vif already has
    /// is a no-op the kernel answers with success - `nl80211_set_interface` reaches
    /// `cfg80211_change_iface` only when the type differs (read from the source,
    /// 2026-12-18). A type change on a *running* vif, though, needs the card's
    /// `change_interface` op, which mt7921 does not carry: mac80211 answers EBUSY
    /// (measured 2026-12-18). Callers that must re-type take the vif admin-down
    /// first - that path needs no driver call (radio.rs `heal_anchor`).
    pub fn set_iftype(&mut self, ifindex: u32, iftype: u32) -> Result<()> {
        let mut attrs = Vec::new();
        attr_u32(&mut attrs, NL80211_ATTR_IFINDEX, ifindex);
        attr_u32(&mut attrs, NL80211_ATTR_IFTYPE, iftype);
        self.xmit(self.family, NL80211_CMD_SET_INTERFACE, &attrs)
            .map(|_| ())
            .with_context(|| format!("nl80211 SET_INTERFACE ifindex {ifindex} to type {iftype}"))
    }

    /// Deletes the interface with this ifindex. ENODEV (already gone) is success, which
    /// is what makes the recreate recipe retryable.
    pub fn del_interface(&mut self, ifindex: u32) -> Result<()> {
        let mut attrs = Vec::new();
        attr_u32(&mut attrs, NL80211_ATTR_IFINDEX, ifindex);
        match self.xmit(self.family, NL80211_CMD_DEL_INTERFACE, &attrs) {
            Ok(_) => Ok(()),
            Err(e) => match e.downcast_ref::<std::io::Error>() {
                Some(e) if e.raw_os_error() == Some(libc::ENODEV) => Ok(()),
                _ => Err(e).with_context(|| format!("nl80211 DEL_INTERFACE {ifindex}")),
            },
        }
    }

    /// Starts AP operation on the vif `ifindex` at `freq_mhz`: `NL80211_CMD_START_AP`
    /// with the beacon head we built, no tail (mac80211 inserts the TIM), auth open,
    /// interval 100 TU and DTIM 1. The vif exists to hold the channel context the
    /// MT7921's transmit paths need; what it beacons is ours, and it answers nothing.
    pub fn start_ap(&mut self, ifindex: u32, freq_mhz: u32, head: &[u8]) -> Result<()> {
        let mut attrs = Vec::new();
        attr_u32(&mut attrs, NL80211_ATTR_IFINDEX, ifindex);
        attr_u32(&mut attrs, NL80211_ATTR_WIPHY_FREQ, freq_mhz);
        attr_u32(&mut attrs, NL80211_ATTR_AUTH_TYPE, 0); // WLAN_AUTH_OPEN
        attr_u32(&mut attrs, NL80211_ATTR_BEACON_INTERVAL, 100);
        attr_u32(&mut attrs, NL80211_ATTR_DTIM_PERIOD, 1);
        attr_bytes(&mut attrs, NL80211_ATTR_BEACON_HEAD, head);
        self.xmit(self.family, NL80211_CMD_START_AP, &attrs)
            .map(|_| ())
            .with_context(|| format!("nl80211 START_AP on ifindex {ifindex} @ {freq_mhz} MHz"))
    }

    /// Stops AP operation on the vif `ifindex`, if it is beaconing at all. An
    /// interface that is gone, or never started, is success: this runs on teardown
    /// paths that must not fail for want of a state they are leaving.
    pub fn stop_ap(&mut self, ifindex: u32) -> Result<()> {
        let mut attrs = Vec::new();
        attr_u32(&mut attrs, NL80211_ATTR_IFINDEX, ifindex);
        match self.xmit(self.family, NL80211_CMD_STOP_AP, &attrs) {
            Ok(_) => Ok(()),
            Err(e) => match e.downcast_ref::<std::io::Error>() {
                Some(e)
                    if e.raw_os_error() == Some(libc::ENODEV)
                        || e.raw_os_error() == Some(libc::EINVAL) =>
                {
                    Ok(())
                }
                _ => Err(e).with_context(|| format!("nl80211 STOP_AP on ifindex {ifindex}")),
            },
        }
    }

    /// Pins an interface to a frequency: `NL80211_CMD_SET_CHANNEL`, the same request
    /// `iw dev <name> set channel <n>` makes — frequency only, no width attribute, so
    /// the kernel picks 20 MHz, as bare `iw` does. The spike recipe around it (only
    /// while up, and recreated rather than retuned, or the MT7921 goes deaf) is in
    /// `radio.rs`.
    pub fn set_channel_freq(&mut self, wiphy: u32, ifindex: u32, freq_mhz: u32) -> Result<()> {
        let mut attrs = Vec::new();
        attr_u32(&mut attrs, NL80211_ATTR_WIPHY, wiphy);
        attr_u32(&mut attrs, NL80211_ATTR_IFINDEX, ifindex);
        attr_u32(&mut attrs, NL80211_ATTR_WIPHY_FREQ, freq_mhz);
        self.xmit(self.family, NL80211_CMD_SET_CHANNEL, &attrs)
            .map(|_| ())
            .with_context(|| format!("nl80211 SET_CHANNEL ifindex {ifindex} @ {freq_mhz} MHz"))
    }

    /// One request with NLM_F_ACK: sends it, waits for the first reply of ours, and
    /// turns a netlink ERROR into an `io::Error`. `body` is the reply past the nlmsghdr;
    /// for an ACK it is empty.
    fn xmit(&mut self, dst: u16, cmd: u8, attrs: &[u8]) -> Result<Vec<u8>> {
        let total = 16 + 4 + attrs.len();
        let seq = self.seq;
        self.seq += 1;
        let mut msg = Vec::with_capacity(total);
        msg.extend_from_slice(&(total as u32).to_le_bytes());
        msg.extend_from_slice(&dst.to_le_bytes());
        msg.extend_from_slice(&(NLM_F_REQUEST | NLM_F_ACK).to_le_bytes());
        msg.extend_from_slice(&seq.to_le_bytes());
        msg.extend_from_slice(&std::process::id().to_le_bytes());
        msg.push(cmd);
        msg.push(0x01); // generic netlink protocol version
        msg.extend_from_slice(&0u16.to_le_bytes()); // reserved
        msg.extend_from_slice(attrs);

        let sent = unsafe { libc::send(self.fd, msg.as_ptr().cast(), msg.len(), 0) };
        if sent < 0 {
            return Err(std::io::Error::last_os_error()).context("send(netlink)");
        }
        read_reply(self.fd, seq)
    }
}

/// Waits for the first netlink message bearing `seq` and turns a netlink ERROR into an
/// `io::Error`. The body of a real reply, past the nlmsghdr, comes back; an ACK and a
/// DONE are the empty body.
fn read_reply(fd: RawFd, seq: u32) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; 65536];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let mut poll = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut poll, 1, remaining.as_millis().min(2000) as i32) };
        if ready == 0 || remaining.is_zero() {
            bail!("netlink reply timed out");
        }
        if ready < 0 {
            return Err(std::io::Error::last_os_error()).context("poll(netlink)");
        }
        let n = unsafe { libc::recv(fd, buf.as_mut_ptr().cast(), buf.len(), 0) };
        if n < 0 {
            return Err(std::io::Error::last_os_error()).context("recv(netlink)");
        }
        let mut r = &buf[..n as usize];
        while let Some((ty, _flags, msg_seq, body)) = next_nlmsg(&mut r) {
            if msg_seq != seq {
                continue; // someone else's, or a stale echo
            }
            return match ty {
                NLMSG_ERROR => {
                    // struct nlmsgerr { __s32 error; struct nlmsghdr msg; }: the
                    // error code sits right past the netlink header.
                    let err = i32::from_le_bytes(
                        body.get(..4)
                            .context("short netlink error")?
                            .try_into()
                            .unwrap(),
                    );
                    if err == 0 {
                        Ok(Vec::new()) // the ACK
                    } else {
                        return Err(anyhow::Error::from(std::io::Error::from_raw_os_error(-err)));
                    }
                }
                NLMSG_DONE => Ok(Vec::new()),
                _ => Ok(body.to_vec()), // the reply, attrs past the header
            };
        }
    }
}

impl Drop for Nl80211 {
    fn drop(&mut self) {
        unsafe { libc::close(self.fd) };
    }
}

/// The wiphy index a phy name refers to: the kernel names them `phy<index>`.
pub fn wiphy_index(phy: &str) -> Result<u32> {
    let idx = phy
        .strip_prefix("phy")
        .with_context(|| format!("bad phy name {phy}"))?;
    idx.parse::<u32>()
        .with_context(|| format!("bad phy name {phy}"))
}

/// Reads the ifindex of `name`; errors if it does not exist.
pub fn if_index(name: &str) -> Result<u32> {
    let s = std::fs::read_to_string(format!("/sys/class/net/{name}/ifindex"))
        .with_context(|| format!("ifindex of {name}"))?;
    Ok(s.trim().parse()?)
}

/// The ifindex of `name` if it exists at all.
pub fn if_index_opt(name: &str) -> Option<u32> {
    if_index(name).ok()
}

/// Brings `name` administratively up: RTM_SETLINK on a route socket, raising just
/// IFF_UP. Not `ip`(8) — file capabilities do not survive exec into a child, and this
/// helper runs with exactly those (module doc).
pub fn link_up(name: &str) -> Result<()> {
    set_link_flags(name, true)
}

/// Takes `name` administratively down: the same RTM_SETLINK clearing just IFF_UP.
/// The pin matrix holds the host interface out of the phy's running interfaces
/// with it while a monitor is pinned (radio.rs); the helper never starts while
/// NetworkManager has this interface connected, so down is a state no one is
/// missing.
pub fn link_down(name: &str) -> Result<()> {
    set_link_flags(name, false)
}

/// RTM_SETLINK raising or clearing just IFF_UP on `name`: struct ifinfomsg's
/// `change` names the bit this request owns and `flags` its wanted value - the
/// kernel applies `flags & change`, leaving the rest of the device's flags alone.
fn set_link_flags(name: &str, up: bool) -> Result<()> {
    let ifindex = if_index(name).context("ifindex before RTM_SETLINK")?;
    let fd = unsafe {
        libc::socket(
            AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_ROUTE,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error()).context("socket(NETLINK_ROUTE)");
    }
    let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    addr.nl_family = AF_NETLINK as u16;
    let rc = unsafe {
        libc::connect(
            fd,
            std::ptr::addr_of!(addr).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_nl>() as u32,
        )
    };
    if rc < 0 {
        let e = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(e).context("connect(route netlink)");
    }
    // struct ifinfomsg is family/pad/type (4 bytes of nothing: AF_UNSPEC), index,
    // flags, change — change is IFF_UP both ways ("the bit this request owns"),
    // flags carries its wanted value.
    let want = if up { libc::IFF_UP as u32 } else { 0 };
    let mut msg = Vec::with_capacity(32);
    msg.extend_from_slice(&32u32.to_le_bytes());
    msg.extend_from_slice(&libc::RTM_SETLINK.to_le_bytes());
    msg.extend_from_slice(&(NLM_F_REQUEST | NLM_F_ACK).to_le_bytes());
    msg.extend_from_slice(&1u32.to_le_bytes()); // one request on a private socket
    msg.extend_from_slice(&0u32.to_le_bytes());
    msg.extend_from_slice(&[0u8; 4]);
    msg.extend_from_slice(&ifindex.to_le_bytes());
    msg.extend_from_slice(&want.to_le_bytes());
    msg.extend_from_slice(&(libc::IFF_UP as u32).to_le_bytes());
    let sent = unsafe { libc::send(fd, msg.as_ptr().cast(), msg.len(), 0) };
    if sent < 0 {
        let e = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(e).context("send(RTM_SETLINK)");
    }
    let ack = read_reply(fd, 1);
    unsafe { libc::close(fd) };
    ack.with_context(|| format!("RTM_SETLINK {} {name}", if up { "up" } else { "down" }))?;
    Ok(())
}

/// Sets `name`'s MTU: RTM_SETLINK with an IFLA_MTU attribute on a route socket,
/// the same channel as `link_up` (module doc) and for the same reason. A monitor
/// interface left at the default 1500 refuses a sendto of an encrypted full-MTU
/// data frame (802.11 header + QoS + CCMP IV + MIC put an Ethernet-MTU frame
/// past 1500), and the guest's padded DHCP DISCOVERs die there: the join
/// completes, no lease ever starts, and airportd leaves after its timeout
/// (measured 2026-12-18: `sendto(monitor): Message too long` at len 1538..1547
/// on every DISCOVER and padded multicast, en1 stuck at 169.254.x).
pub fn link_mtu(name: &str, mtu: u32) -> Result<()> {
    let ifindex = if_index(name).context("ifindex before RTM_SETLINK mtu")?;
    let fd = unsafe {
        libc::socket(
            AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_ROUTE,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error()).context("socket(NETLINK_ROUTE)");
    }
    let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    addr.nl_family = AF_NETLINK as u16;
    let rc = unsafe {
        libc::connect(
            fd,
            std::ptr::addr_of!(addr).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_nl>() as u32,
        )
    };
    if rc < 0 {
        let e = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(e).context("connect(route netlink)");
    }
    // ifinfomsg with no flag change, then IFLA_MTU (linux/if_link.h: 4).
    let mut msg = Vec::with_capacity(40);
    msg.extend_from_slice(&40u32.to_le_bytes());
    msg.extend_from_slice(&libc::RTM_SETLINK.to_le_bytes());
    msg.extend_from_slice(&(NLM_F_REQUEST | NLM_F_ACK).to_le_bytes());
    msg.extend_from_slice(&1u32.to_le_bytes()); // one request on a private socket
    msg.extend_from_slice(&0u32.to_le_bytes());
    msg.extend_from_slice(&[0u8; 4]);
    msg.extend_from_slice(&ifindex.to_le_bytes());
    msg.extend_from_slice(&0u32.to_le_bytes()); // flags
    msg.extend_from_slice(&0u32.to_le_bytes()); // change: touch no flag
    attr_u32(&mut msg, 4, mtu); // IFLA_MTU
    let sent = unsafe { libc::send(fd, msg.as_ptr().cast(), msg.len(), 0) };
    if sent < 0 {
        let e = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(e).context("send(RTM_SETLINK mtu)");
    }
    let ack = read_reply(fd, 1);
    unsafe { libc::close(fd) };
    ack.with_context(|| format!("RTM_SETLINK mtu {name}"))?;
    Ok(())
}

/// Sets `name`'s hardware address: RTM_SETLINK with an IFLA_ADDRESS attribute
/// (linux/if_link.h: 1), the same channel as `link_up` and for the same reason.
/// What it is for, measured on this radio 2026-12-18: the monitor vif delivers
/// unicast only to its own address - five probe requests the board sent unicast
/// to a MAC the software filter knew never reached the vif, while the same
/// board's broadcast probe requests and beacons arrived throughout - so a guest
/// whose MAC the vif does not carry is deaf to every unicast the AP answers it
/// with. `radio::Monitor::rekey` is the caller that re-keys the vif to the
/// guest's registered MAC.
pub fn link_address(name: &str, mac: &[u8; 6]) -> Result<()> {
    let ifindex = if_index(name).context("ifindex before RTM_SETLINK address")?;
    let fd = unsafe {
        libc::socket(
            AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_ROUTE,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error()).context("socket(NETLINK_ROUTE)");
    }
    let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    addr.nl_family = AF_NETLINK as u16;
    let rc = unsafe {
        libc::connect(
            fd,
            std::ptr::addr_of!(addr).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_nl>() as u32,
        )
    };
    if rc < 0 {
        let e = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(e).context("connect(route netlink)");
    }
    // ifinfomsg with no flag change, then IFLA_ADDRESS: the 6-byte MAC.
    let mut msg = Vec::with_capacity(48);
    msg.extend_from_slice(&44u32.to_le_bytes());
    msg.extend_from_slice(&libc::RTM_SETLINK.to_le_bytes());
    msg.extend_from_slice(&(NLM_F_REQUEST | NLM_F_ACK).to_le_bytes());
    msg.extend_from_slice(&1u32.to_le_bytes()); // one request on a private socket
    msg.extend_from_slice(&0u32.to_le_bytes());
    msg.extend_from_slice(&[0u8; 4]);
    msg.extend_from_slice(&ifindex.to_le_bytes());
    msg.extend_from_slice(&0u32.to_le_bytes()); // flags
    msg.extend_from_slice(&0u32.to_le_bytes()); // change: touch no flag
    attr_bytes(&mut msg, 1, mac); // IFLA_ADDRESS
    let sent = unsafe { libc::send(fd, msg.as_ptr().cast(), msg.len(), 0) };
    if sent < 0 {
        let e = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(e).context("send(RTM_SETLINK address)");
    }
    let ack = read_reply(fd, 1);
    unsafe { libc::close(fd) };
    ack.with_context(|| format!("RTM_SETLINK address {name}"))?;
    Ok(())
}

// --- attribute and message codecs ----------------------------------------------------

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

fn attr_u32(v: &mut Vec<u8>, ty: u16, val: u32) {
    v.extend_from_slice(&8u16.to_le_bytes()); // struct rtattr: rta_len first,
    v.extend_from_slice(&ty.to_le_bytes()); // then rta_type, as linux/netlink.h has them
    v.extend_from_slice(&val.to_le_bytes());
}

fn attr_bytes(v: &mut Vec<u8>, ty: u16, b: &[u8]) {
    let len = (4 + b.len()) as u16;
    v.extend_from_slice(&len.to_le_bytes());
    v.extend_from_slice(&ty.to_le_bytes());
    v.extend_from_slice(b);
    let pad = align4(b.len()) - b.len();
    v.resize(v.len() + pad, 0);
}

fn attr_str(v: &mut Vec<u8>, ty: u16, s: &str) {
    let len = (4 + s.len() + 1) as u16;
    v.extend_from_slice(&len.to_le_bytes());
    v.extend_from_slice(&ty.to_le_bytes());
    v.extend_from_slice(s.as_bytes());
    v.push(0);
    let pad = align4(s.len() + 1) - (s.len() + 1);
    v.resize(v.len() + pad, 0);
}

/// Splits one rtattr off the front of `r`, advancing it past the padding. The kernel's
/// own order: `rta_len` at 0, `rta_type` at 2.
fn next_attr<'a>(r: &mut &'a [u8]) -> Option<(u16, &'a [u8])> {
    if r.len() < 4 {
        return None;
    }
    let len = u16::from_le_bytes([r[0], r[1]]) as usize;
    let ty = u16::from_le_bytes([r[2], r[3]]);
    if len < 4 || len > r.len() {
        return None;
    }
    let payload = &r[4..len];
    *r = &r[align4(len)..];
    Some((ty, payload))
}

/// Splits one netlink message off the front of `r`; the body is everything past the
/// 16-byte header, and a generic netlink reply carries its 4-byte genlmsghdr there.
fn next_nlmsg<'a>(r: &mut &'a [u8]) -> Option<(u16, u16, u32, &'a [u8])> {
    if r.len() < 16 {
        return None;
    }
    let len = u32::from_le_bytes(r[0..4].try_into().unwrap()) as usize;
    let ty = u16::from_le_bytes([r[4], r[5]]);
    let flags = u16::from_le_bytes([r[6], r[7]]);
    let seq = u32::from_le_bytes(r[8..12].try_into().unwrap());
    if len < 16 || len > r.len() {
        return None;
    }
    let body = &r[16..len];
    *r = &r[align4(len)..];
    Some((ty, flags, seq, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Netlink's `struct rtattr` is `rta_len` then `rta_type`, not the other way:
    /// the kernel answers an attribute written the other way with EINVAL, and reads
    /// its own replies back the same way.
    #[test]
    fn attrs_carry_len_before_type() {
        let mut v = Vec::new();
        attr_str(&mut v, 1, "nl80211");
        assert_eq!(&v[0..4], &[12, 0, 1, 0]);
        attr_u32(&mut v, 4, 7);
        assert_eq!(&v[12..16], &[8, 0, 4, 0]);
        let mut r: &[u8] = &v;
        let (ty, payload) = next_attr(&mut r).unwrap();
        assert_eq!(ty, 1);
        assert_eq!(&payload[..7], b"nl80211");
        let (ty, payload) = next_attr(&mut r).unwrap();
        assert_eq!(ty, 4);
        assert_eq!(payload, 7u32.to_le_bytes());
        assert!(next_attr(&mut r).is_none());
    }
}
