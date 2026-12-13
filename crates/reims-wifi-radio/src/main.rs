//! reims-wifi-radio: the host-side paravirtual Wi-Fi radio (plan
//! make-a-plan-for-polymorphic-puppy). One instance per running VM. Owns a monitor vif
//! on the host wlan, relays 802.11 frames to QEMU's reims-wlan-pci over a SEQPACKET
//! socket, and keeps the guest's MACs registered in the firmware so unicast to the
//! guest is hardware-ACKed - the property the Phase 0 spikes proved only an
//! associated/STA-ADDed MAC has.
//!
//! Privileges: CAP_NET_ADMIN (nl80211, interface state) and CAP_NET_RAW (AF_PACKET);
//! see README.md for the file-capability install, no setuid, no systemd.

mod hostapd;
mod ipc;
mod nl80211;
mod radio;
mod wire;

use anyhow::{Context, Result, bail};
use clap::Parser;
use hostapd::Method;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use wire::{FrameWriter, MsgType, Stats};

/// One host radio paravirtualized to one macOS guest.
#[derive(Parser, Debug)]
#[command(name = "reims-wifi-radio", version, about)]
struct Args {
    /// VM name this instance serves; names the socket, like `reims-ctl`'s VMs.
    #[arg(long)]
    vm: String,

    /// Host wlan phy to own.
    #[arg(long, default_value = "phy0")]
    phy: String,

    /// Monitor interface the helper creates and reads; the physical device's own name,
    /// which the spikes proved can be taken over as a monitor vif.
    #[arg(long, default_value = "wlo1")]
    monitor_ifname: String,

    /// AP interface carrying the "reims" SSID; a `wlo*` name so NetworkManager's
    /// unmanaged-devices pattern keeps its hands off it too.
    #[arg(long, default_value = "wlo1ap")]
    ap_ifname: String,

    /// Channel to pin the radio to; the CA allow-list is enforced, 149 is the plan's
    /// default because AWDL wants the 5 GHz high band.
    #[arg(long, default_value_t = 149)]
    channel: u16,

    /// MAC-registration method; `join` is the spike-proven fallback (see hostapd.rs).
    #[arg(long, value_enum, default_value_t = Method::Hostapd)]
    registration: Method,

    /// hostapd binary; absent on Atomic hosts by default, install it or use
    /// `--registration join`.
    #[arg(long, default_value = "/usr/sbin/hostapd")]
    hostapd: PathBuf,

    /// Run without the AP: frame relay only, no ACK registration. For bring-up and
    /// monitor-only experiments; a guest on it will associate to nothing.
    #[arg(long)]
    no_ap: bool,

    /// Socket path; defaults to $XDG_RUNTIME_DIR/reims-wifi-<vm>.sock.
    #[arg(long)]
    socket: Option<PathBuf>,
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_sig: i32) {
    STOP.store(true, Ordering::Relaxed);
}

fn main() -> Result<()> {
    let args = Args::parse();
    // fn item -> fn pointer first: casting the item straight to an integer is what the
    // `function_item_casts` lint warns about.
    let h: extern "C" fn(i32) = on_signal;
    unsafe {
        libc::signal(libc::SIGINT, h as libc::sighandler_t);
        libc::signal(libc::SIGTERM, h as libc::sighandler_t);
    }
    if !radio::tx_allowed(args.channel) {
        bail!(
            "channel {} is not on the transmit allow-list ({})",
            args.channel,
            "6, 44, 149"
        );
    }
    radio::check_not_in_use(&args.monitor_ifname)
        .context("refusing to take over an interface NetworkManager is using")?;

    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    let socket = args
        .socket
        .clone()
        .unwrap_or_else(|| PathBuf::from(format!("{runtime}/reims-wifi-{}.sock", args.vm)));
    let runtime_dir = PathBuf::from(format!("{runtime}/reims-wifi-{}", args.vm));
    std::fs::create_dir_all(&runtime_dir)?;
    // hostapd's runtime files: owner-only, the control socket must not be reachable
    // by other users.
    std::fs::set_permissions(&runtime_dir, std::fs::Permissions::from_mode(0o700)).ok();

    let listener = ipc::Listener::bind(&socket)
        .with_context(|| format!("listen on {}", socket.display()))?;
    let mut monitor = radio::Monitor::take_over(&args.phy, &args.monitor_ifname, args.channel)
        .context("take over the monitor interface")?;
    println!(
        "reims-wifi-radio: vm {} on {} (monitor {} ch {}), socket {}",
        args.vm, args.phy, args.monitor_ifname, monitor.channel(), socket.display()
    );

    let mut ap = if args.no_ap || args.registration != Method::Hostapd {
        None
    } else {
        // The AP vif, then hostapd on it; the guest's wpa_supplicant joins "reims".
        ensure_ap_vif(&args)?;
        Some(
            hostapd::Ap::start(&args.hostapd, &args.ap_ifname, args.channel, &runtime_dir)
                .context("start the \"reims\" AP")?,
        )
    };

    let mut stats = Stats {
        channel: args.channel,
        ..Default::default()
    };
    let mut client: Option<ipc::Conn> = None;
    let mut frame_buf = vec![0u8; 65536];
    let mut msg_buf = vec![0u8; 65536 + 64];

    while !STOP.load(Ordering::Relaxed) {
        let mut fds = vec![
            poll_fd(listener.fd(), libc::POLLIN),
            poll_fd(monitor.fd(), libc::POLLIN),
        ];
        // Snapshot, not a live check: an accept below sets `client` within this very
        // iteration, and reading the live Option afterwards would index a `fds` that
        // was built without the client slot.
        let have_client = client.is_some();
        if let Some(c) = &client {
            fds.push(poll_fd(c.fd(), libc::POLLIN));
        }
        let rc = unsafe { libc::poll(fds.as_mut_ptr().cast(), fds.len() as _, 500) };
        if rc < 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(e).context("poll");
        }
        let ready = |i: usize| fds[i].revents & (libc::POLLIN | libc::POLLHUP) != 0;

        if rc > 0 && ready(0) && !have_client {
            match listener.accept() {
                Ok(conn) => {
                    println!("qemu connected");
                    let hello = [MsgType::Hello.byte(), wire::PROTOCOL_VERSION];
                    let _ = conn.send(&hello);
                    client = Some(conn);
                }
                Err(e) => eprintln!("accept: {e:#}"),
            }
        }

        // Radio -> guest. One frame per message for now; batching is a size-tunable
        // optimization once the guest kext's rings are sized. The frame socket is
        // nonblocking; we drain until it runs dry so a burst does not wait on poll.
        if rc > 0 && ready(1) {
            loop {
                let Some(body) = monitor.recv(&mut frame_buf)? else {
                    break;
                };
                let body = body.to_vec();
                stats.rx_frames += 1;
                stats.rx_bytes += body.len() as u64;
                let sent = client
                    .as_ref()
                    .map(|c| {
                        let mut w = FrameWriter::new(MsgType::RxFrames.byte());
                        w.frame(&body);
                        c.send(&w.finish())
                    });
                match sent {
                    None | Some(Ok(())) => {}
                    Some(Err(e)) => {
                        if e.raw_os_error() == Some(libc::EAGAIN) {
                            break; // guest ring full: drop, never stall the radio
                        }
                        eprintln!("guest socket: {e}");
                        client = None;
                        break;
                    }
                }
            }
        }

        // Guest -> radio, and control.
        if rc > 0 && have_client && ready(2) {
            let c = client.as_ref().unwrap();
            match c.recv(&mut msg_buf)? {
                None => {
                    println!("qemu disconnected");
                    client = None;
                }
                Some(0) => {}
                Some(n) => {
                    let Some(tag) = MsgType::from_byte(msg_buf[0]) else {
                        eprintln!("unknown message type {:#04x}", msg_buf[0]);
                        continue;
                    };
                    match tag {
                        MsgType::TxFrames => {
                            let Some(frames) = wire::Frames::parse(&msg_buf[1..n]) else {
                                continue;
                            };
                            for frame in frames.iter() {
                                stats.tx_frames += 1;
                                if let Err(e) = monitor.send(frame) {
                                    stats.tx_dropped += 1;
                                    eprintln!("tx: {e:#}");
                                }
                            }
                        }
                        MsgType::SetMac => {
                            if n < 7 {
                                continue;
                            }
                            let mac = hostapd::parse_mac(&msg_buf[1..n]).unwrap();
                            println!("guest MAC {}: firmware registration", hostapd::fmt_mac(&mac));
                            if let Some(a) = ap.as_mut()
                                && let Err(e) = a.register_mac(mac)
                            {
                                eprintln!("register: {e:#}");
                            }
                            stats.mac_registered = 1;
                        }
                        MsgType::SetChannel => {
                            if n < 3 {
                                continue;
                            }
                            let ch = u16::from_le_bytes([msg_buf[1], msg_buf[2]]);
                            if !radio::tx_allowed(ch) {
                                eprintln!("ignoring channel {ch}: outside the allow-list");
                                continue;
                            }
                            monitor.set_channel(ch).context("set channel")?;
                            stats.channel = ch;
                            // The AP rides the same radio; restart it on the new channel.
                            if let Some(old) = ap.take() {
                                old.shutdown();
                                if !args.no_ap {
                                    ap = hostapd::Ap::start(
                                        &args.hostapd,
                                        &args.ap_ifname,
                                        ch,
                                        &runtime_dir,
                                    )
                                    .ok();
                                }
                            }
                        }
                        MsgType::GetStats => {
                            stats.channel = monitor.channel();
                            let mut m = vec![MsgType::Stats.byte()];
                            m.extend_from_slice(&stats.to_bytes());
                            let _ = c.send(&m);
                        }
                        _ => eprintln!("unexpected message {tag:?} from guest"),
                    }
                }
            }
        }
    }

    println!("releasing the radio");
    if let Some(a) = ap {
        a.shutdown();
    }
    monitor.release();
    Ok(())
}

fn poll_fd(fd: i32, events: i16) -> libc::pollfd {
    libc::pollfd {
        fd,
        events,
        revents: 0,
    }
}

/// Creates the AP-type vif hostapd will use, if it does not exist yet. hostapd wants
/// the netdev to exist; the type has to be ours, so the helper makes it through the
/// same nl80211 handle path the monitor uses.
fn ensure_ap_vif(args: &Args) -> Result<()> {
    use nl80211::{IFTYPE_AP, Nl80211, if_index_opt, wiphy_index};
    if if_index_opt(&args.ap_ifname).is_some() {
        return Ok(());
    }
    let mut nl = Nl80211::open()?;
    let widx = wiphy_index(&args.phy)?;
    nl.new_interface(widx, &args.ap_ifname, IFTYPE_AP)
        .context("create the AP vif")?;
    Ok(())
}
