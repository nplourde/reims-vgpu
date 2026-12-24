//! reims-wifi-radio: the host-side paravirtual Wi-Fi radio (plan
//! make-a-plan-for-polymorphic-puppy). One instance per running VM. Owns a monitor
//! vif of its own on the host wlan's phy - named for the VM, `reims<vm>mon`, created
//! here and deleted on exit, never the host's interface itself - relays 802.11 frames
//! to QEMU's reims-wlan-pci over a SEQPACKET socket, and keeps the guest's MACs
//! registered in the firmware so unicast to the guest is hardware-ACKed: the property
//! the Phase 0 spikes proved only an associated/STA-ADDed MAC has.
//!
//! The helper binds its socket last, once the radio is up: the socket's existence is
//! its promise of readiness, which is what reims-ctl waits for before starting QEMU.
//! Its life is the VM's: a SIGTERM releases the vif (reims-ctl's stop), and so does
//! thirty seconds with QEMU gone - the device reconnects within two seconds of any
//! real return, so a link that stays down means the VM ended and the card should go
//! back to the host rather than wait for a stop that may never come.
//!
//! Privileges: CAP_NET_ADMIN (nl80211, interface state) and CAP_NET_RAW (AF_PACKET);
//! see README.md for the file-capability install, no setuid, no systemd.

mod amsdu;
mod filter;
mod hostapd;
mod identity;
mod ipc;
mod nl80211;
mod radio;
mod wire;

use anyhow::{Context, Result, bail};
use clap::Parser;
use hostapd::Method;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use wire::{FrameWriter, MsgType, Stats};

/// The most time between two vif cycles: the cycle itself takes ~0.2 s and a scanning
/// guest can ask for channels faster than that; the latest request wins and the rest
/// coalesce into it.
const CHANNEL_MIN_INTERVAL: Duration = Duration::from_millis(500);
/// How long a channel request must stand unchallenged before the vif cycles.
/// A synced AWDL guest hops every TBTT (~51 ms) following its master; chasing
/// that with 0.2 s recreates lands the radio on whichever hop was queued last
/// and deaf everywhere else. Announce-level contact lives on the channel the
/// guest's AWDL state machine dwells on, so the helper follows only settled
/// requests: a TBTT-rate oscillation never reaches the radio.
const CHANNEL_SETTLE: Duration = Duration::from_millis(900);
/// A same-channel request only re-creates the vif to heal a radio gone deaf for a
/// reason nobody has seen yet; not on every ask.
const SAME_CHANNEL_HEAL: Duration = Duration::from_secs(30);

/// Every accepted request supersedes the old one. Staying on the current
/// channel cancels a pending hop even when no same-channel heal is due.
fn replace_channel_request(
    pending: &mut Option<u16>,
    requested: u16,
    current: u16,
    since_retune: Duration,
) {
    *pending = if requested == current && since_retune < SAME_CHANNEL_HEAL {
        None
    } else {
        Some(requested)
    };
}

/// How long the helper waits for QEMU to come back once its link is down before
/// releasing the card: the device retries every two seconds, so anything longer means
/// the VM is gone and the stop that would free the radio may never come.
const CLIENT_GRACE: Duration = Duration::from_secs(30);
/// How long the helper waits for a first guest to call before giving the radio back:
/// QEMU dials within seconds of starting, so a start that produced no call at all -
/// one that failed before QEMU ran, or a QEMU that is not this fork's - is not going
/// to produce one, and its vif would otherwise outlive every promise the helper makes.
const NO_CLIENT_GIVEUP: Duration = Duration::from_secs(300);

/// One host radio paravirtualized to one macOS guest.
#[derive(Parser, Debug)]
#[command(name = "reims-wifi-radio", version, about)]
struct Args {
    /// VM name this instance serves; names the socket and the monitor vif, like
    /// `reims-ctl`'s VMs.
    #[arg(long)]
    vm: String,

    /// Host wlan phy to share the radio of. The host's own interface on it is left
    /// alone: never taken over, never re-typed, never deleted - only taken
    /// administratively down for the run and back as found (`--host-iface`). Empty
    /// (the default) resolves it from the host interface's sysfs, and falls back to
    /// phy0; an explicit one is taken as the user's word.
    #[arg(long, default_value = "")]
    phy: String,

    /// The host's wireless interface whose radio this shares; checked for a
    /// NetworkManager connection and read for the RX echo filter, taken
    /// administratively down for the run and back as found, then left be.
    #[arg(long, default_value = "wlo1")]
    host_iface: String,

    /// The helper's own monitor vif; default `reims<vm>mon`, derived from the VM name.
    #[arg(long)]
    vif: Option<String>,

    /// AP interface carrying the "reims" SSID; default `reimsap<hash>`, derived from
    /// the VM name like the monitor vif.
    #[arg(long)]
    ap_ifname: Option<String>,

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

    /// Withhold real access points' discovery frames (beacons, probe responses) from the
    /// guest, leaving AWDL peer-to-peer alone: for a guest meant to run standalone AWDL
    /// (AirDrop) rather than keep joining a neighbour's network it hears.
    #[arg(long)]
    hide_infra: bool,

    /// Socket path; defaults to $XDG_RUNTIME_DIR/reims-wifi-<vm>.sock. There is no
    /// /tmp fallback: a predictable socket in a world-writable directory is not a
    /// radio the helper will own.
    #[arg(long)]
    socket: Option<PathBuf>,
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_sig: i32) {
    STOP.store(true, Ordering::Relaxed);
}

/// A short, stable hash of the VM's whole name: two VMs whose names share a prefix
/// (`Sequoia1`, `Sequoia2`) must not derive one vif name and reclaim each other's radio.
/// 32-bit FNV-1a, its low 24 bits as six hex digits.
fn name_hash(vm: &str) -> String {
    let mut h: u32 = 0x811c_9dc5;
    for b in vm.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("{:06x}", h & 0x00ff_ffff)
}

/// The helper's own monitor vif name: `reims`, up to four characters of the VM's name
/// scrubbed to the interface alphabet, then [`name_hash`] of the whole name - at most
/// fifteen characters, the kernel's limit. Readable enough to tell whose it is, unique
/// enough that a leftover one is this VM's to reclaim ([`radio::Monitor::own`]).
fn derive_vif_name(vm: &str) -> String {
    let slug: String = vm
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .take(4)
        .collect();
    format!("reims{slug}{}", name_hash(vm))
}

/// The AP interface's default name, per VM like the monitor's: `reimsap` and the hash.
fn derive_ap_name(vm: &str) -> String {
    format!("reimsap{}", name_hash(vm))
}

/// A VM name as reims-ctl allows one (vm.rs `check_name`): it is joined into runtime
/// paths, so nothing that could climb out of them.
fn check_vm(vm: &str) -> Result<()> {
    let ok = !vm.is_empty()
        && vm.len() <= 64
        && !vm.starts_with(['-', '.'])
        && vm
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !ok {
        bail!("--vm {vm:?} is not a VM name (1 to 64 letters, digits, '-', '_' or '.')");
    }
    Ok(())
}

/// The interfaces this helper creates and deletes are its own, `reims`-named: a helper
/// that holds CAP_NET_ADMIN must not be pointed at someone else's monitor vif.
fn check_owned_name(what: &str, s: &str) -> Result<()> {
    check_name(what, s)?;
    if !s.starts_with("reims") {
        bail!("{what} {s:?} must start with \"reims\": the helper only owns interfaces of its own");
    }
    Ok(())
}

/// Phy and interface names reach netlink attributes and sysfs paths; check them here,
/// before anything on the radio does, so a malformed argument fails as one.
fn check_name(what: &str, s: &str) -> Result<()> {
    if s.is_empty()
        || s.len() > 15
        || !s
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        bail!("{what} {s:?} is not a safe interface or phy name");
    }
    Ok(())
}

/// The host interface's MAC, for the RX echo filter. None if it cannot be read, and
/// then nothing is filtered.
fn host_mac(iface: &str) -> Option<[u8; 6]> {
    let s = std::fs::read_to_string(format!("/sys/class/net/{iface}/address")).ok()?;
    let parts: Vec<&str> = s.trim().split(':').collect();
    if parts.len() != 6 {
        return None;
    }
    let mut mac = [0u8; 6];
    for (i, p) in parts.iter().enumerate() {
        mac[i] = u8::from_str_radix(p, 16).ok()?;
    }
    Some(mac)
}

/// The phy behind a host interface: `/sys/class/net/<iface>/device/ieee80211/` holds
/// exactly one entry, the phy's name - the kernel's wireless sysfs layout, PCI and USB
/// alike. None where it cannot be read or holds anything else, and then `--phy`'s word,
/// or phy0, stands.
fn phy_of_iface(iface: &str) -> Option<String> {
    phy_of_iface_in(Path::new("/sys/class/net"), iface)
}

fn phy_of_iface_in(net_dir: &Path, iface: &str) -> Option<String> {
    let dir = std::fs::read_dir(net_dir.join(iface).join("device").join("ieee80211")).ok()?;
    let mut names = dir
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned());
    let first = names.next()?;
    // One phy per wireless device, by the kernel's own layout; anything else is not a
    // wireless interface's ieee80211 directory and gets no word.
    (names.next().is_none() && first.starts_with("phy")).then_some(first)
}

/// What of one received MPDU goes to the guest, as `(frames, refusal, split)`:
/// the frames to send, why the MPDU was an aggregate refused whole (if it
/// was), and how many of the frames came from splitting an aggregate. A
/// plain frame passes the identity filter as it always did; an A-MSDU is
/// split first, and each subframe passes the filter on its own
/// destination, so a subframe never bypasses the guest-identity check.
/// `stats.rx_frames` counts the frames this returns (delivered MSDUs,
/// after splitting).
fn rx_deliverable(
    air: &mut filter::Filter,
    body: &[u8],
) -> (Vec<Vec<u8>>, Option<amsdu::RejectReason>, usize) {
    match amsdu::deaggregate(body) {
        amsdu::Aggregate::Plain => (
            if air.rx(body) {
                vec![body.to_vec()]
            } else {
                Vec::new()
            },
            None,
            0,
        ),
        amsdu::Aggregate::Split(frames) => {
            let kept: Vec<Vec<u8>> = frames.into_iter().filter(|f| air.rx(f)).collect();
            let split = kept.len();
            (kept, None, split)
        }
        amsdu::Aggregate::Reject(reason) => (Vec::new(), Some(reason), 0),
    }
}

/// Only hostapd needs a working directory. Relay-only runs (reims-ctl's --no-ap)
/// must neither create it nor change a leftover directory another run may use.
fn prepare_hostapd_runtime_dir(path: &Path, registration: Method, no_ap: bool) -> Result<()> {
    if no_ap || registration != Method::Hostapd {
        return Ok(());
    }
    std::fs::create_dir_all(path)?;
    // hostapd's control socket must not be reachable by other users.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).ok();
    Ok(())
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

    // Names before anything touches the radio. The phy: --phy's word where given, else
    // the host interface's own - a host with two radios should not be pinned to the
    // wrong one by a default.
    let phy = if args.phy.is_empty() {
        phy_of_iface(&args.host_iface).unwrap_or_else(|| "phy0".into())
    } else {
        args.phy.clone()
    };
    check_vm(&args.vm)?;
    check_name("phy", &phy)?;
    check_name("host interface", &args.host_iface)?;
    let vif = args
        .vif
        .clone()
        .unwrap_or_else(|| derive_vif_name(&args.vm));
    check_owned_name("monitor vif", &vif)?;
    let ap_ifname = args
        .ap_ifname
        .clone()
        .unwrap_or_else(|| derive_ap_name(&args.vm));
    check_owned_name("AP interface", &ap_ifname)?;
    if !radio::tx_allowed(args.channel) {
        let allowed = radio::TX_CHANNELS
            .iter()
            .map(|c| c.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        bail!(
            "channel {} is not on the transmit allow-list ({})",
            args.channel,
            allowed
        );
    }

    // Standalone diagnostic only: exits before serving any VM.
    if std::env::var_os("REIMS_WIFI_STA_TEST").is_some() {
        return radio::pin_matrix_probe(&phy, &args.host_iface);
    }
    let socket = match (&args.socket, std::env::var_os("XDG_RUNTIME_DIR")) {
        (Some(p), _) => p.clone(),
        (None, Some(dir)) => PathBuf::from(dir).join(format!("reims-wifi-{}.sock", args.vm)),
        (None, None) => {
            bail!(
                "no socket path: pass --socket or set XDG_RUNTIME_DIR; the helper does not fall back to /tmp"
            )
        }
    };

    // A live helper for this VM already? Say so before touching any vif, so a second
    // start cannot reclaim the first one's radio out from under it.
    if ipc::Listener::probe(&socket) {
        bail!("another radio helper is listening on {}", socket.display());
    }

    // The host's interface keeps its name, type and association. NM-connected means the
    // radio is doing real work for the host, and the channel pin below would pull it
    // out from under that; refuse rather than break it. An interface up but idle is
    // not doing real work: Monitor::own takes it administratively down for the run -
    // the pin's gate refuses the monitor a running interface beside it - and release
    // brings it back as found.
    radio::check_not_in_use(&args.host_iface)
        .context("refusing to share a radio NetworkManager has connected")?;

    let runtime_dir = socket
        .parent()
        .unwrap_or(Path::new("."))
        .join(format!("reims-wifi-{}", args.vm));
    prepare_hostapd_runtime_dir(&runtime_dir, args.registration, args.no_ap)?;

    let mut monitor = radio::Monitor::own(&phy, &vif, args.channel, &args.host_iface)
        .with_context(|| format!("own the monitor vif {vif}"))?;
    let mut air = filter::Filter::new(host_mac(&args.host_iface), args.hide_infra);

    let mut ap = if args.no_ap || args.registration != Method::Hostapd {
        None
    } else {
        // The AP vif, then hostapd on it; the guest's wpa_supplicant joins "reims".
        // A failure here ends the start with the vif released, not left for the next
        // one to find: a failed start leaves the radio as it found it.
        match ensure_ap_vif(&phy, &ap_ifname).and_then(|()| {
            hostapd::Ap::start(&args.hostapd, &ap_ifname, monitor.channel(), &runtime_dir)
                .context("start the \"reims\" AP")
        }) {
            Ok(a) => Some(a),
            Err(e) => {
                // A failure here ends the start with the vif released, not left for
                // the next one to find: "released" means the AP vif too, which an
                // interface left UP holds its channel context against the next pin.
                if let (Some(idx), Ok(mut nl)) =
                    (nl80211::if_index_opt(&ap_ifname), nl80211::Nl80211::open())
                {
                    let _ = nl.del_interface(idx);
                }
                monitor.release();
                return Err(e);
            }
        }
    };

    // Bind last: the socket's existence is the helper's promise that the radio is up,
    // which is what reims-ctl waits for before it starts QEMU. A failure here releases
    // the vif rather than leaving it for the next start to find.
    let listener = match ipc::Listener::bind(&socket) {
        Ok(l) => l,
        Err(e) => {
            if let Some(a) = ap {
                a.shutdown();
            }
            monitor.release();
            return Err(e).with_context(|| format!("listen on {}", socket.display()));
        }
    };
    println!(
        "reims-wifi-radio: vm {} on {} (vif {} ch {}), socket {}",
        args.vm,
        phy,
        vif,
        monitor.channel(),
        socket.display()
    );

    let mut stats = Stats {
        channel: monitor.channel(),
        ..Default::default()
    };
    // Receive-path aggregate accounting, for the stats line: subframes
    // delivered from A-MSDUs, aggregates refused whole by reason, and
    // frames the wire batching refused for size. The wire Stats struct
    // is unchanged.
    let mut rx_amsdu_split: u64 = 0;
    let mut rx_amsdu_reject_unsupported: u64 = 0;
    let mut rx_amsdu_reject_not_awdl: u64 = 0;
    let mut rx_amsdu_reject_malformed: u64 = 0;
    let mut rx_amsdu_malformed_dumped: u64 = 0;
    let mut rx_dropped: u64 = 0;
    let mut identities = identity::Identities::default();
    let mut client: Option<ipc::Conn> = None;
    // When the last QEMU went away, if it did: the grace above starts here. A guest
    // that never called at all is measured from `started` instead.
    let mut client_gone: Option<Instant> = None;
    let started = Instant::now();
    // The latest channel request not yet applied, and when the vif last cycled.
    let mut pending_channel: Option<u16> = None;
    let mut pending_since = Instant::now();
    let mut last_channel_set = Instant::now();
    // A once-a-second say-so for transmit failures: a full radio queue during a burst
    // is counted in `tx_dropped`, not worth a line per frame in wifi.log.
    let mut last_tx_err = Instant::now() - Duration::from_secs(60);
    let mut said_filter = false;
    // A once-a-short-while accounting line: what the air gave, what the guest asked
    // to send, what the radio refused. Bring-up watches this rather than counting
    // error lines by hand.
    let mut last_report = Instant::now();
    // No injection stall watchdog. The only runtime signal for "the frame
    // reached the air" is the phy's tx_packets counter, and it is blind to
    // monitor injection here: measured 2026-12-18, an ESP32-C6 air tap heard
    // injected probe requests on the channel while the monitor vif's
    // tx_packets held at 0 across 60 of them. A watchdog waiting on that
    // counter reads "frozen" for healthy injection and recycles the whole vif
    // pair each fire - ~0.7 s of radio silence plus a reset of the guest's
    // identity vifs - so it fires over and over and only silences the guest.
    // No sound counter exists to wait on; a real transmit wedge is a driver
    // fault no in-process heal fixes (recreating the vifs was measured not to
    // bring it back), and the deaf-radio cases a heal does fix are covered by
    // heal_anchor on this tick and by the retune path.
    let mut frame_buf = vec![0u8; 65536];
    let mut msg_buf = vec![0u8; 65536 + 64];
    // A failure inside the loop ends the helper, but through one exit that releases
    // the radio: the vif must not outlive a crashed run's promise to delete it.
    let mut failed: Option<anyhow::Error> = None;

    while !STOP.load(Ordering::Relaxed) && failed.is_none() {
        if last_report.elapsed() >= Duration::from_secs(5) {
            last_report = Instant::now();
            println!(
                "stats: rx {} tx {} dropped {} hidden {} ch {} amsdu-split {} amsdu-reject unsupported={} not-awdl={} malformed={} rx-dropped {}",
                stats.rx_frames,
                stats.tx_frames,
                stats.tx_dropped,
                air.hidden_infra(),
                stats.channel,
                rx_amsdu_split,
                rx_amsdu_reject_unsupported,
                rx_amsdu_reject_not_awdl,
                rx_amsdu_reject_malformed,
                rx_dropped,
            );
            let diagnoses = air.diagnoses();
            if !diagnoses.is_empty() {
                println!("air: {diagnoses}");
            }
            // The anchor's AP is what the firmware transmits under, and a host
            // wifi daemon re-types it to station seconds after every creation
            // (radio.rs `heal_anchor`). The creation-time heal covers the
            // adoption; this covers a re-type at any later point of the run.
            // A failure is a line in the log: the next tick tries again.
            match monitor.heal_anchor() {
                Ok(true) => println!(
                    "anchor was re-typed to station; restored its AP and beacon on channel {}",
                    monitor.channel()
                ),
                Ok(false) => {}
                Err(e) => eprintln!("anchor heal: {e:#}"),
            }
            // NM's runtime exclusion does not survive an NM restart, and a
            // re-adopted vif races the next retune's registration (measured
            // 2026-12-20: an NM SIGSEGV re-adopted the identity vifs, and the
            // retune that followed met EBUSY and ended the run). Re-assert it
            // every tick for every vif that exists; a refusal is a line in
            // the log, the next tick tries again.
            monitor.reassert_nm_exclusion();
        }
        // A pending channel request, rate-limited and settled: the cycle takes ~0.2 s,
        // the latest request wins once nothing newer follows it for CHANNEL_SETTLE.
        // What a failure does next follows the outcome (radio::Retune): a verified
        // rollback keeps the normal retry - a line in the log, not the helper's life -
        // and an unverified radio is recovered once here, with a failed recovery
        // ending the run.
        if let Some(ch) = pending_channel
            && pending_since.elapsed() >= CHANNEL_SETTLE
            && last_channel_set.elapsed() >= CHANNEL_MIN_INTERVAL
        {
            pending_channel = None;
            // The retune's intent is the last confirmed identities, never the
            // monitor's live list: a failed move tears the live list down
            // partway, and a retry that took it as intent would return success
            // with a slot the guest still holds registered missing (radio.rs
            // module doc). One immutable snapshot for the move, the return and
            // the recovery alike; a disabled slot stays disabled, a superseded
            // identity stays superseded.
            let confirmed = identities.macs;
            // Whether the radio verifiably holds `ch` once the move settles:
            // a Moved retune by construction, a recovered one through
            // Monitor::verify. A RolledBack leaves it on the channel it held,
            // and the request stays pending for the next tick.
            let verified = match monitor.set_channel(ch, confirmed) {
                radio::Retune::Moved => true,
                radio::Retune::RolledBack(e) => {
                    // The comment above this block says it: a retune failure that
                    // left the radio verified is a line in the log, not the
                    // helper's life (measured 2026-12-20: an EBUSY retune ended
                    // the run and took the guest's radio down with it). The
                    // request stays pending so the next tick retries it; until
                    // then the radio keeps the channel it holds and traffic
                    // continues on it.
                    eprintln!("retune to channel {ch} failed: {e:#}");
                    pending_channel = Some(ch);
                    false
                }
                radio::Retune::Unverified(e) => {
                    // Both the move and the return failed: nothing about the
                    // radio is verified. Traffic stays suspended - no frame
                    // forwarding, no identity success replies - while one
                    // bounded recovery attempt runs on the requested channel.
                    // This arm never returns to the poll loop with the radio
                    // unverified: a verified recovery publishes like a move,
                    // and a failed one ends the run.
                    match monitor.recover(ch, confirmed) {
                        Ok(()) => {
                            println!(
                                "retune recovered: the radio is verified on channel {ch} after a failed move and a failed return"
                            );
                            true
                        }
                        Err(re) => {
                            // Persistent failure: end the run through normal
                            // cleanup - the client socket closes with the
                            // process, which is how QEMU sees the radio lost
                            // rather than a silent identity loss. Every error
                            // stays in the chain: the move's, the return's,
                            // the recovery's.
                            failed = Some(e.context(format!(
                                "the recovery on channel {ch} also failed: {re:#}"
                            )));
                            break;
                        }
                    }
                }
            };
            // Rate-limit the next request like a success, moved or recovered;
            // publish the channel only where the radio verifiably holds it.
            last_channel_set = Instant::now();
            if verified {
                stats.channel = ch;
                println!("radio on channel {ch}");
                // The AP rides the same radio; restart it on the channel
                // actually set, so its beacons tell the truth.
                if let Some(old) = ap.take() {
                    old.shutdown();
                    if !args.no_ap {
                        ap = hostapd::Ap::start(&args.hostapd, &ap_ifname, ch, &runtime_dir).ok();
                    }
                }
            }
        }

        // The VM's QEMU gone and not coming back within the grace: release and end,
        // rather than hold the card for a stop that may never come. A guest that never
        // called gets the same treatment from a wider window: nothing is coming.
        if client.is_none() && client_gone.is_none() {
            if started.elapsed() >= NO_CLIENT_GIVEUP {
                println!(
                    "no guest called within {} s; giving the radio back",
                    NO_CLIENT_GIVEUP.as_secs()
                );
                break;
            }
        } else if let Some(t) = client_gone
            && t.elapsed() >= CLIENT_GRACE
        {
            println!(
                "the VM has been gone for {} s; releasing the radio",
                CLIENT_GRACE.as_secs()
            );
            break;
        }

        let mut fds = vec![
            poll_fd(listener.fd(), libc::POLLIN),
            poll_fd(monitor.fd(), libc::POLLIN),
        ];
        // Snapshot, not a live check: an accept below sets `client` within this very
        // iteration, and reading the live Option afterwards would index a `fds` that
        // was built without the client slot.
        let mut have_client = client.is_some();
        if let Some(c) = &client {
            fds.push(poll_fd(
                c.fd(),
                libc::POLLIN | libc::POLLHUP | libc::POLLERR,
            ));
        }
        let rc = unsafe { libc::poll(fds.as_mut_ptr().cast(), fds.len() as _, 500) };
        if rc < 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            failed = Some(anyhow::anyhow!("poll: {e}"));
            break;
        }
        let ready = |i: usize| fds[i].revents & (libc::POLLIN | libc::POLLHUP) != 0;

        // One VM per helper: a new connection replaces the old fd outright, whether
        // the old one hung up or merely forgot to.
        if rc > 0 && ready(0) {
            match listener.accept() {
                Ok(conn) => {
                    if let Err(e) = identities.clear(&mut monitor) {
                        failed = Some(e);
                        break;
                    }
                    air = filter::Filter::new(host_mac(&args.host_iface), args.hide_infra);
                    have_client = false;
                    let mut hello = vec![MsgType::Hello.byte(), wire::PROTOCOL_VERSION];
                    hello.extend_from_slice(&wire::CAP_IDENTITIES.to_le_bytes());
                    if let Err(e) = conn.send(&hello) {
                        eprintln!("hello: {e:#}");
                    }
                    let replacing = client.replace(conn).is_some();
                    println!(
                        "{}",
                        if replacing {
                            "qemu reconnected"
                        } else {
                            "qemu connected"
                        }
                    );
                    client_gone = None;
                }
                Err(e) => eprintln!("accept: {e:#}"),
            }
        }

        // Radio -> guest. One frame per message for now; batching is a size-tunable
        // optimization once the guest kext's rings are sized. The frame socket is
        // nonblocking; we drain until it runs dry so a burst does not wait on poll.
        if rc > 0 && ready(1) {
            'drain: loop {
                let body = match monitor.recv(&mut frame_buf) {
                    Ok(Some(body)) => body,
                    Ok(None) => break,
                    Err(e) => {
                        failed = Some(e);
                        break;
                    }
                };
                // Count what this model has no answer for before deciding on
                // it: a real iPhone's transfer traffic is what the next line
                // is for, dropped or not (filter.rs `observe`).
                if let Some(line) = air.observe(body) {
                    println!("air: {line}");
                }
                // The host's own traffic, or other people's: not the guest's.
                // An A-MSDU is split first, and each subframe passes the
                // identity filter on its own destination.
                let (frames, refusal, split) = rx_deliverable(&mut air, body);
                match refusal {
                    Some(amsdu::RejectReason::Unsupported) => {
                        rx_amsdu_reject_unsupported += 1;
                    }
                    Some(amsdu::RejectReason::NotAwdl) => rx_amsdu_reject_not_awdl += 1,
                    Some(amsdu::RejectReason::Malformed) => {
                        rx_amsdu_reject_malformed += 1;
                        // The first few malformed aggregates, hex, so a
                        // real sender's shape can be read from the log.
                        if rx_amsdu_malformed_dumped < 3 {
                            rx_amsdu_malformed_dumped += 1;
                            let hex: String = body.iter().map(|b| format!("{b:02x}")).collect();
                            println!("amsdu-reject dump len {}: {hex}", body.len());
                        }
                    }
                    None => {}
                }
                rx_amsdu_split += split as u64;
                for body in frames {
                    // A frame the wire batching refuses (over MAX_FRAME) is
                    // counted and dropped, never sent as an empty batch.
                    let mut w = FrameWriter::new(MsgType::RxFrames.byte());
                    if !w.frame(&body) {
                        rx_dropped += 1;
                        continue;
                    }
                    stats.rx_frames += 1;
                    stats.rx_bytes += body.len() as u64;
                    let sent = client.as_ref().map(|c| c.send(&w.finish()));
                    match sent {
                        None | Some(Ok(())) => {}
                        Some(Err(e)) => {
                            if e.raw_os_error() == Some(libc::EAGAIN) {
                                break 'drain; // guest ring full: drop, never stall the radio
                            }
                            eprintln!("guest socket: {e}");
                            if let Err(e) = identities.clear(&mut monitor) {
                                failed = Some(e);
                            }
                            air = filter::Filter::new(host_mac(&args.host_iface), args.hide_infra);
                            client = None;
                            client_gone.get_or_insert_with(Instant::now);
                            break 'drain;
                        }
                    }
                }
            }
        }

        // Guest -> radio, and control.
        if failed.is_none()
            && rc > 0
            && have_client
            && client.is_some()
            && (fds[2].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0
        {
            let c = client.as_ref().unwrap();
            match c.recv(&mut msg_buf) {
                Err(e) => failed = Some(anyhow::anyhow!("guest socket: {e}")),
                Ok(None) => {
                    println!("qemu disconnected");
                    if let Err(e) = identities.clear(&mut monitor) {
                        failed = Some(e);
                    }
                    air = filter::Filter::new(host_mac(&args.host_iface), args.hide_infra);
                    client = None;
                    client_gone.get_or_insert_with(Instant::now);
                }
                Ok(Some(0)) => {}
                Ok(Some(n)) => {
                    let Some(tag) = MsgType::from_byte(msg_buf[0]) else {
                        eprintln!("unknown message type {:#04x}", msg_buf[0]);
                        continue;
                    };
                    match tag {
                        MsgType::Identity => {
                            let sequence = msg_buf
                                .get(1..5)
                                .map(|s| u32::from_le_bytes(s.try_into().unwrap()));
                            let Some(sequence) = sequence else {
                                continue;
                            };
                            let mut status = 1;
                            if let Some(request) = wire::IdentityRequest::parse(&msg_buf[1..n]) {
                                match identities.replace(
                                    &mut monitor,
                                    request.kind,
                                    request.mac,
                                    host_mac(&args.host_iface),
                                ) {
                                    Ok(true) => {
                                        air.identities(identities.macs);
                                        stats.mac_registered =
                                            u8::from(identities.macs[0].is_some());
                                        status = 0;
                                    }
                                    Ok(false) => status = 3,
                                    Err(e) => {
                                        // Invalid requests are rejected before the backend is
                                        // touched below; any error here may be failed rollback.
                                        if request.mac.is_some_and(|m| {
                                            Some(m) == host_mac(&args.host_iface)
                                                || Some(m) == identities.macs[1 - request.kind]
                                        }) {
                                            status = 1;
                                        } else {
                                            failed = Some(e);
                                            status = 3;
                                        }
                                    }
                                }
                            }
                            if let Err(e) = c.send(&wire::identity_result(sequence, status)) {
                                failed = Some(e.into());
                            }
                            println!(
                                "identity request {sequence}: status {status}, active {:02x?}",
                                identities.macs
                            );
                        }
                        MsgType::TxFrames => {
                            let Some(frames) = wire::Frames::parse(&msg_buf[1..n]) else {
                                continue;
                            };
                            for frame in frames.iter() {
                                stats.tx_frames += 1;
                                if let Err(why) = air.tx(frame) {
                                    // The BSS's own frames are the QEMU device's; what is
                                    // refused here would act on other people's networks
                                    // or wear someone else's address (filter.rs).
                                    if !said_filter {
                                        said_filter = true;
                                        eprintln!(
                                            "filtering guest frames the air is not the guest's for (first: {why:?}); not sent"
                                        );
                                        eprintln!(
                                            "rejected TX header {:02x?}; registered identities {:02x?}",
                                            &frame[..frame.len().min(24)],
                                            identities.macs
                                        );
                                    }
                                    stats.tx_dropped += 1;
                                    continue;
                                }
                                if let Err(e) = monitor.send(frame) {
                                    stats.tx_dropped += 1;
                                    if last_tx_err.elapsed() >= Duration::from_secs(1) {
                                        last_tx_err = Instant::now();
                                        // The frame's class decides what cfg80211 will
                                        // let an unassociated wdev carry: its first two
                                        // bytes are the frame control (type and subtype),
                                        // and byte 24 is the Action category when the
                                        // frame is one.
                                        let fc = if frame.len() >= 2 {
                                            format!("{:02x}{:02x}", frame[0], frame[1])
                                        } else {
                                            String::from("--")
                                        };
                                        let cat = frame
                                            .get(24)
                                            .map_or(String::from("--"), |c| format!("{c:02x}"));
                                        let hex: String = frame
                                            .iter()
                                            .take(160)
                                            .map(|b| format!("{b:02x}"))
                                            .collect::<Vec<_>>()
                                            .join(" ");
                                        eprintln!(
                                            "tx: {e:#} (fc={fc} category={cat} len={})",
                                            frame.len()
                                        );
                                        eprintln!("tx frame: {hex}");
                                    }
                                }
                            }
                        }
                        MsgType::SetMac => {
                            if n < 7 {
                                continue;
                            }
                            let mac = hostapd::parse_mac(&msg_buf[1..n]).unwrap();
                            air.set_station(mac);
                            println!(
                                "guest MAC {}: firmware registration",
                                hostapd::fmt_mac(&mac)
                            );
                            // The card's monitor filter passes unicast only to the vif's
                            // own address (measured 2026-12-18, radio::Monitor::rekey):
                            // until the vif carries the guest's MAC, every unicast the AP
                            // answers the guest with - the auth and assoc replies, the
                            // join's whole answer - is dropped below the helper, and the
                            // guest waits for an answer that reached it.
                            match monitor.rekey(&mac) {
                                Ok(()) => println!(
                                    "re-keyed the monitor vif to {}",
                                    hostapd::fmt_mac(&mac)
                                ),
                                Err(e) => eprintln!(
                                    "re-key the monitor vif to {}: {e:#}",
                                    hostapd::fmt_mac(&mac)
                                ),
                            }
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
                            replace_channel_request(
                                &mut pending_channel,
                                ch,
                                monitor.channel(),
                                last_channel_set.elapsed(),
                            );
                            pending_since = Instant::now();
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
    match failed {
        Some(e) => Err(e),
        None => Ok(()),
    }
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
fn ensure_ap_vif(phy: &str, ap_ifname: &str) -> Result<()> {
    use nl80211::{IFTYPE_AP, Nl80211, if_index_opt, wiphy_index};
    if if_index_opt(ap_ifname).is_some() {
        return Ok(());
    }
    let mut nl = Nl80211::open()?;
    let widx = wiphy_index(phy)?;
    nl.new_interface(widx, ap_ifname, IFTYPE_AP)
        .context("create the AP vif")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runtime_test_path(kind: &str) -> PathBuf {
        let scratch = Path::new("/tmp/opencode");
        let root = if scratch.is_dir() {
            scratch.to_path_buf()
        } else {
            std::env::temp_dir()
        };
        root.join(format!("reims-wifi-{kind}-{}", std::process::id()))
    }

    #[test]
    fn relay_only_never_creates_a_hostapd_runtime_dir() {
        // Even a nonexistent parent remains absent, on either relay-only path.
        let parent = runtime_test_path("unused-runtime");
        assert!(!parent.exists());
        for (method, no_ap) in [
            (Method::Hostapd, true),
            (Method::Join, false),
            (Method::Join, true),
        ] {
            prepare_hostapd_runtime_dir(&parent.join("runtime"), method, no_ap).unwrap();
            assert!(!parent.exists());
        }
    }

    #[test]
    fn relay_only_preserves_an_existing_runtime_dir_and_its_contents() {
        let path = runtime_test_path("preserved-runtime");
        std::fs::create_dir(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o750)).unwrap();
        let marker = path.join("another-runs-file");
        std::fs::write(&marker, b"keep").unwrap();
        for (method, no_ap) in [(Method::Hostapd, true), (Method::Join, false)] {
            prepare_hostapd_runtime_dir(&path, method, no_ap).unwrap();
            assert_eq!(std::fs::read(&marker).unwrap(), b"keep");
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o750
            );
        }
        std::fs::remove_file(marker).unwrap();
        std::fs::remove_dir(path).unwrap();
    }

    #[test]
    fn hostapd_still_gets_a_private_runtime_dir_and_reports_creation_failure() {
        let root = runtime_test_path("hostapd-runtime");
        std::fs::create_dir(&root).unwrap();
        let path = root.join("runtime");
        prepare_hostapd_runtime_dir(&path, Method::Hostapd, false).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let blocker = root.join("file");
        std::fs::write(&blocker, b"not a directory").unwrap();
        // Relay-only startup does not need the directory, even if creating it
        // would fail. Hostapd retains its existing startup error in that case.
        prepare_hostapd_runtime_dir(&blocker.join("runtime"), Method::Hostapd, true).unwrap();
        assert!(
            prepare_hostapd_runtime_dir(&blocker.join("runtime"), Method::Hostapd, false).is_err()
        );
        assert_eq!(std::fs::read(&blocker).unwrap(), b"not a directory");
        std::fs::remove_file(blocker).unwrap();
        std::fs::remove_dir(path).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn a_request_to_stay_cancels_an_older_pending_hop() {
        let mut pending = None;
        replace_channel_request(&mut pending, 44, 149, Duration::ZERO);
        assert_eq!(pending, Some(44));
        replace_channel_request(&mut pending, 149, 149, Duration::ZERO);
        assert_eq!(pending, None);
    }

    #[test]
    fn newer_hops_and_due_same_channel_heals_replace_the_pending_request() {
        let mut pending = Some(44);
        replace_channel_request(&mut pending, 6, 149, Duration::ZERO);
        assert_eq!(pending, Some(6));
        replace_channel_request(&mut pending, 149, 149, SAME_CHANNEL_HEAL);
        assert_eq!(pending, Some(149));
        replace_channel_request(
            &mut pending,
            149,
            149,
            SAME_CHANNEL_HEAL - Duration::from_nanos(1),
        );
        assert_eq!(pending, None);
    }

    #[test]
    fn the_vif_is_named_for_the_vm_and_fits() {
        let t = derive_vif_name("Tahoe");
        assert!(t.starts_with("reimstaho") && t.len() == 15, "{t}");
        // Stable across runs: a leftover is found by name at the next start.
        assert_eq!(t, derive_vif_name("Tahoe"));
        // Any input stays within the kernel's interface-name limit and is one the helper
        // will own.
        for vm in ["", "!!!", "verylongvmname", "Tahoe-2", "x"] {
            let v = derive_vif_name(vm);
            assert!(v.len() <= 15 && !v.is_empty(), "{vm} -> {v}");
            check_owned_name("monitor vif", &v).unwrap();
            check_owned_name("AP interface", &derive_ap_name(vm)).unwrap();
        }
        // Names that share their first characters still get vifs of their own.
        assert_ne!(derive_vif_name("Sequoia1"), derive_vif_name("Sequoia2"));
        assert_ne!(derive_vif_name("one"), derive_vif_name("two"));
        assert_ne!(derive_ap_name("Sequoia1"), derive_ap_name("Sequoia2"));
    }

    #[test]
    fn the_helper_owns_only_reims_interfaces_and_takes_only_vm_names() {
        assert!(check_owned_name("monitor vif", "mon0").is_err());
        assert!(check_owned_name("monitor vif", "wlo1").is_err());
        check_owned_name("monitor vif", "reimsx").unwrap();
        check_vm("Tahoe").unwrap();
        check_vm("macOS-26.7_b").unwrap();
        for bad in ["", "../x", "a/b", ".hidden", "-x", "with space"] {
            assert!(check_vm(bad).is_err(), "{bad:?} passed");
        }
    }

    #[test]
    fn unsafe_names_fail_before_the_radio_sees_them() {
        check_name("phy", "phy0").unwrap();
        check_name("iface", "wlo1").unwrap();
        for bad in [
            "",
            "a/b",
            "a..b",
            "with space",
            "aaaaaaaaaaaaaaaa",
            "ünïcode",
        ] {
            assert!(check_name("x", bad).is_err(), "{bad:?} passed");
        }
    }

    #[test]
    fn an_awdl_aggregate_delivers_both_subframes_through_the_receive_path() {
        // The measured phone shape, constructed from scratch: one
        // 2,641-byte A-MSDU, two 1,293-byte subframes, both to the
        // guest's AWDL address. The production receive boundary
        // (deaggregate, then the identity filter per subframe) must
        // deliver both, each within the wire and kext limits.
        let guest = [0x6a, 0x01, 0x02, 0x03, 0x04, 0x05];
        let peer = [0x7e, 0xaa, 0xbb, 0xcc, 0xdd, 0xee];
        let mut air = filter::Filter::new(None, false);
        air.identities([None, Some(guest)]);
        // An AWDL data payload: LLC, then an IPv6 packet whose length
        // field agrees with its size.
        let make_payload = |seed: u8| -> Vec<u8> {
            let mut ip = vec![seed; 1277];
            ip[0] = 0x60;
            ip[4..6].copy_from_slice(&1237u16.to_be_bytes());
            ip[6] = 59;
            ip[7] = 64;
            let mut p = Vec::with_capacity(16 + 1277);
            p.extend_from_slice(&[0xaa, 0xaa, 0x03, 0x00, 0x17, 0xf2, 0x08, 0x00]);
            p.extend_from_slice(&0x0403u16.to_le_bytes());
            p.extend_from_slice(&[0x00, 0x00, 0x00, 0x00, 0x86, 0xdd]);
            p.extend_from_slice(&ip);
            p
        };
        let make_sub = |seed: u8| -> Vec<u8> {
            let payload = make_payload(seed);
            let mut f = Vec::with_capacity(14 + payload.len());
            f.extend_from_slice(&guest);
            f.extend_from_slice(&peer);
            f.extend_from_slice(&(payload.len() as u16).to_be_bytes());
            f.extend_from_slice(&payload);
            f
        };
        let mut frame = vec![0u8; 26];
        frame[0] = 0x88; // QoS Data
        frame[4..10].copy_from_slice(&guest);
        frame[10..16].copy_from_slice(&peer);
        frame[16..22].copy_from_slice(&filter::AWDL_BSSID);
        frame[24] = 0x80; // A-MSDU-present
        frame.extend_from_slice(&make_sub(0x11));
        frame.push(0); // padding to the 4-octet boundary from the subframe
        frame.extend_from_slice(&make_sub(0x22));
        assert_eq!(frame.len(), 2641);
        let (kept, refusal, split) = rx_deliverable(&mut air, &frame);
        assert!(refusal.is_none());
        assert_eq!(split, 2);
        assert_eq!(kept.len(), 2);
        assert!(
            kept.iter()
                .all(|f| f.len() <= wire::MAX_FRAME && f.len() <= 2048)
        );
        assert_eq!(&kept[0][26..], &make_sub(0x11)[14..]);
        assert_eq!(&kept[1][26..], &make_sub(0x22)[14..]);
    }

    #[test]
    fn the_phis_own_phy_is_read_not_assumed() {
        let root = std::env::temp_dir().join(format!("reims-wifi-phy-{}", std::process::id()));
        let iface = root.join("wlo1/device/ieee80211/phy7");
        std::fs::create_dir_all(&iface).unwrap();
        assert_eq!(phy_of_iface_in(&root, "wlo1").as_deref(), Some("phy7"));
        // An interface with no device directory, or a directory holding more than one
        // phy, gets no word: the caller's fallback stands.
        assert_eq!(phy_of_iface_in(&root, "lo"), None);
        std::fs::create_dir_all(root.join("eth0/device/ieee80211/phy1")).unwrap();
        std::fs::create_dir_all(root.join("eth0/device/ieee80211/phy2")).unwrap();
        assert_eq!(phy_of_iface_in(&root, "eth0"), None);
        std::fs::remove_dir_all(&root).ok();
    }
}
