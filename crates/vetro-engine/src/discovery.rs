//! LAN discovery of the engine: which addresses to give out, and the mDNS advertisement
//! (ARCHITECTURE section 5.5, "Discovery").
//!
//! The listening socket is IPv4-only (section 8, "Listening address"), so only A records are
//! published: an AAAA record would point the client at an address nothing listens on.

use mdns_sd::{IfKind, ServiceDaemon, ServiceInfo};
use netdev::ipnet::Ipv4Net;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;
use vetro_protocol::discovery::{HostAdvert, SERVICE_TYPE};
use vetro_protocol::version::PROTOCOL_VERSION;
use vetro_transport::Fingerprint;

/// One IPv4 address of one network interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Nic {
    /// What Windows shows as the connection name ("Wi-Fi", "Ethernet 3"); the OS name elsewhere.
    pub name: String,
    /// The driver's adapter description on Windows ("Remote NDIS based Internet Sharing
    /// Device"); empty elsewhere.
    pub description: String,
    /// The interface index (`-InterfaceIndex` of the PowerShell network cmdlets).
    pub index: u32,
    pub ip: Ipv4Addr,
    /// Length of the subnet prefix of `ip`.
    pub prefix: u8,
    pub up: bool,
}

/// Driver names of a USB tethering adapter (Android RNDIS, Windows 11's UsbNcm), matched
/// case-insensitively in the description: the rule of `tools/hil/run-hil.ps1`
/// (`$TetherDriver`), so the engine and the HIL harness agree on what is "the cable".
/// shortcut: a tablet whose tethering driver is named otherwise counts as an ordinary network
/// (works, not preferred); add its name here when seen.
const TETHER_DRIVERS: &[&str] = &["remote ndis", "rndis", "usbncm"];

/// Whether `n` is a USB tethering adapter (ARCHITECTURE section 9).
pub fn is_tether(n: &Nic) -> bool {
    let d = n.description.to_ascii_lowercase();
    TETHER_DRIVERS.iter().any(|s| d.contains(s))
}

/// Name fragments of adapters a tablet cannot be on: hypervisor and container switches, VPN and
/// tunnel pseudo-interfaces. Matched case-insensitively. USB tethering (an RNDIS/NCM
/// "Ethernet N" adapter) must never match.
/// shortcut: name heuristics only; Windows' interface type (IfType) and the physical-media flag
/// would be exact but need `unsafe` FFI, which this crate forbids. Revisit if an owner's
/// machine advertises the wrong adapter first. Known case: with a Hyper-V *external* switch the
/// PC's real address moves to an adapter named "vEthernet (External...)", which this list
/// drops, so the engine finds no address (`--pair` then asks for `--bind <LAN IP>:47800` and
/// no mDNS is announced). Fix when seen: match the switch names the owner actually has.
const VIRTUAL_NAMES: &[&str] = &[
    "vethernet",
    "virtualbox",
    "vmware",
    "vmnet",
    "vboxnet",
    "hyper-v",
    "docker",
    "wsl",
    "loopback",
    "pseudo",
    "isatap",
    "teredo",
    "tailscale",
    "zerotier",
    "vpn",
];
const VIRTUAL_PREFIXES: &[&str] = &["veth", "br-", "virbr", "tun", "tap", "utun"];

/// Whether a tablet could dial `n`: interface up, not loopback, not link-local (169.254/16, no
/// DHCP answer) and not a virtual adapter.
fn reachable(n: &Nic) -> bool {
    let name = n.name.to_ascii_lowercase();
    let virt = name == "lo"
        || VIRTUAL_NAMES.iter().any(|s| name.contains(s))
        || VIRTUAL_PREFIXES.iter().any(|s| name.starts_with(s));
    n.up && !virt
        && !n.ip.is_loopback()
        && !n.ip.is_link_local()
        && !n.ip.is_unspecified()
        && !n.ip.is_multicast()
        && !n.ip.is_broadcast()
}

/// The addresses a tablet could dial ([`reachable`]), without duplicates. USB tethering comes
/// first (the cable is preferred when present, section 9), then private ranges (RFC 1918),
/// each group in the system's order.
pub fn suitable(nics: &[Nic]) -> Vec<Ipv4Addr> {
    let mut out: Vec<(Ipv4Addr, bool)> = Vec::new();
    for n in nics.iter().filter(|n| reachable(n)) {
        if !out.iter().any(|(ip, _)| *ip == n.ip) {
            out.push((n.ip, is_tether(n)));
        }
    }
    out.sort_by_key(|(ip, tether)| (!tether, !ip.is_private())); // stable
    out.into_iter().map(|(ip, _)| ip).collect()
}

/// The tethering adapter that carries this PC's default route (`default_ip` is the source
/// address Windows picks for the internet, [`default_route_ip`]), when another network could
/// carry it instead: then the PC's internet traffic goes through the tablet, over the cable the
/// stream uses (section 17, R3). `None` when the tablet is the only network: that is the
/// owner's choice.
pub fn route_thief(nics: &[Nic], default_ip: Option<Ipv4Addr>) -> Option<&Nic> {
    let ip = default_ip?;
    let thief = nics
        .iter()
        .find(|n| n.ip == ip && is_tether(n) && reachable(n))?;
    let other = nics.iter().any(|n| reachable(n) && !is_tether(n));
    other.then_some(thief)
}

/// Whether a session with `peer` runs over the USB tethering cable: `peer` is in the subnet of a
/// tethering adapter and of no other adapter that is up. Anything unclear (a VPN, a routed
/// address, the same subnet on two adapters) is `false`: treated as Wi-Fi, which is always safe.
pub fn over_tether(peer: IpAddr, nics: &[Nic]) -> bool {
    let IpAddr::V4(peer) = peer.to_canonical() else {
        return false;
    };
    let mut on_link = nics
        .iter()
        .filter(|n| n.up && Ipv4Net::new(n.ip, n.prefix).is_ok_and(|net| net.contains(&peer)))
        .peekable();
    on_link.peek().is_some() && on_link.all(is_tether)
}

/// The machine's interfaces now (IPv4 only).
pub fn interfaces() -> Vec<Nic> {
    let mut out = Vec::new();
    for i in netdev::get_interfaces() {
        let name = i.friendly_name.clone().unwrap_or_else(|| i.name.clone());
        for net in &i.ipv4 {
            out.push(Nic {
                name: name.clone(),
                description: i.description.clone().unwrap_or_default(),
                index: i.index,
                ip: net.addr(),
                prefix: net.prefix_len(),
                up: i.is_oper_up(),
            });
        }
    }
    out
}

/// The name (on Windows a GUID) of the Wi-Fi adapter that has the address `ip`; `None` if `ip`
/// belongs to another kind of adapter, such as a cable.
pub fn wifi_adapter(ip: IpAddr) -> Option<String> {
    wifi_among(netdev::get_interfaces(), ip)
}

fn wifi_among(interfaces: Vec<netdev::Interface>, ip: IpAddr) -> Option<String> {
    let IpAddr::V4(ip) = ip.to_canonical() else {
        return None;
    };
    interfaces
        .into_iter()
        .find(|i| {
            i.if_type == netdev::interface::types::InterfaceType::Wireless80211
                && i.ipv4.iter().any(|net| net.addr() == ip)
        })
        .map(|i| i.name)
}

/// [`suitable`] over one listing; `None` when the listing failed: `netdev` then gives no
/// interface at all, while a working one always has the loopback.
fn listed(nics: &[Nic]) -> Option<Vec<Ipv4Addr>> {
    (!nics.is_empty()).then(|| suitable(nics))
}

/// [`suitable`] over the machine's interfaces now.
pub fn lan_ipv4s() -> Vec<Ipv4Addr> {
    suitable(&interfaces())
}

/// The source address of this PC's default IPv4 route now: a UDP socket "connected" to a
/// documentation address (no packet is sent) is given the address the routing table picks.
/// `None` without a default route.
pub fn default_route_ip() -> Option<Ipv4Addr> {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    s.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    match s.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

/// One log line per USB tethering adapter of `nics` ([`interfaces`]), and a warning when it
/// carries the default route (R3, see [`route_thief`]) with the one-time administrator fix of
/// `docs/it/GUIDA.md`. Cold path.
pub fn tether_report(nics: &[Nic], default_ip: Option<Ipv4Addr>) -> Vec<String> {
    let mut out: Vec<String> = nics
        .iter()
        .filter(|n| is_tether(n) && reachable(n))
        .map(|n| format!("USB tethering on {} ({}, {})", n.name, n.description, n.ip))
        .collect();
    if let Some(n) = route_thief(nics, default_ip) {
        out.push(format!(
            "USB tethering on {} carries this PC's default route, so its internet goes through \
             the tablet; one-time fix in an administrator PowerShell (docs/it/GUIDA.md, \
             \"Tethering USB\"): Set-NetIPInterface -InterfaceIndex {} -InterfaceMetric 500",
            n.name, n.index
        ));
    }
    out
}

/// The addresses to advertise, and the first of them goes into the pairing URI, for a socket
/// bound at `bound`: every suitable address (`lan`) for a wildcard bind, the bound address
/// itself when it is one of them (the owner chose it), nothing otherwise (loopback, IPv6, an
/// address no real interface owns).
pub fn dial_addrs(bound: SocketAddr, lan: &[Ipv4Addr]) -> Vec<Ipv4Addr> {
    match bound.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => lan.to_vec(),
        IpAddr::V4(ip) if lan.contains(&ip) => vec![ip],
        _ => Vec::new(),
    }
}

/// At most this many addresses go into the pairing URI, so the QR stays easy to scan.
const PAIR_ADDRS: usize = 4;

/// The addresses for the pairing URI's `a=`, best first: the bound address when the owner
/// chose one with `--bind` (even loopback, for a test client on the same machine); for the
/// IPv4 wildcard `0.0.0.0` the first [`PAIR_ADDRS`] of `lan` (tethering first, [`suitable`]),
/// of which the tablet dials the first one on one of its own networks; empty when there is
/// none. `[::]` gets none too: on Windows an IPv6 socket is v6-only, so no IPv4 address would
/// reach it.
pub fn pair_ips(bound: SocketAddr, lan: &[Ipv4Addr]) -> Vec<String> {
    match bound.ip() {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED) => lan
            .iter()
            .take(PAIR_ADDRS)
            .map(ToString::to_string)
            .collect(),
        IpAddr::V6(ip) if ip.is_unspecified() => Vec::new(),
        ip => vec![ip.to_string()],
    }
}

/// The computer's name, for the instance name shown on the tablet.
fn computer_name() -> String {
    ["COMPUTERNAME", "HOSTNAME"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
        .unwrap_or_else(|| "PC".into())
}

/// DNS label of a name: ASCII letters, digits and hyphens, at most 63 characters.
fn host_label(name: &str) -> String {
    let l: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .take(63)
        .collect();
    let l = l.trim_matches('-');
    if l.is_empty() {
        "vetro".into()
    } else {
        l.into()
    }
}

/// A running advertisement.
pub struct Advertiser {
    daemon: ServiceDaemon,
    fullname: String,
}

impl Advertiser {
    /// Publishes `_vetro._udp.local.` on `port` with an A record per address of `addrs`,
    /// only on the interfaces that own them. TXT: the protocol major and `fingerprint`, never
    /// a secret. `addrs` must not be empty. [`Follower`] replaces it when they change.
    pub fn start(
        addrs: &[Ipv4Addr],
        port: u16,
        fingerprint: Fingerprint,
    ) -> Result<Self, mdns_sd::Error> {
        let name = computer_name();
        let advert = HostAdvert {
            major: PROTOCOL_VERSION.major,
            fingerprint: fingerprint.0,
        };
        let txt: Vec<(&str, String)> = advert.to_txt().into();
        let ips: Vec<IpAddr> = addrs.iter().map(|a| IpAddr::V4(*a)).collect();
        let mut info = ServiceInfo::new(
            SERVICE_TYPE,
            &name,
            &format!("{}.local.", host_label(&name)),
            &ips[..],
            port,
            &txt[..],
        )?;
        info.set_interfaces(addrs.iter().map(|a| IfKind::Addr((*a).into())).collect());
        let fullname = info.get_fullname().to_string();
        let daemon = ServiceDaemon::new()?;
        // Only the advertised addresses' interfaces answer: nothing on virtual adapters, no IPv6.
        daemon.disable_interface(IfKind::All)?;
        daemon.enable_interface(
            addrs
                .iter()
                .map(|a| IfKind::Addr((*a).into()))
                .collect::<Vec<_>>(),
        )?;
        daemon.register(info)?;
        Ok(Self { daemon, fullname })
    }
}

impl Drop for Advertiser {
    /// Sends the goodbye and stops the daemon thread; waits up to one second for each. Blocks:
    /// not on an async worker.
    fn drop(&mut self) {
        let wait = Duration::from_secs(1);
        if let Ok(rx) = self.daemon.unregister(&self.fullname) {
            let _ = rx.recv_timeout(wait);
        }
        if let Ok(rx) = self.daemon.shutdown() {
            let _ = rx.recv_timeout(wait);
        }
    }
}

/// How often [`Follower`] looks at the interfaces while no session runs: a PC whose network
/// comes up is on the tablet's list within about 6 s (one look, then about a second of mDNS
/// probing). One look is `netdev`'s `GetAdaptersAddresses` plus one `GetIfEntry2` per adapter,
/// which may reach the Wi-Fi driver, so there is none during a session.
const LOOK_EVERY: Duration = Duration::from_secs(5);

/// The engine's advertisement for as long as it runs: it starts when the PC gets a suitable
/// address and follows a change (section 5.5), on a thread of its own at normal priority that
/// sleeps through every session.
pub struct Follower {
    /// Whether a session runs; dropped to stop the thread.
    sessions: Option<mpsc::Sender<bool>>,
    thread: Option<JoinHandle<()>>,
}

impl Follower {
    /// Follows the network for a socket bound at `bound`.
    pub fn start(bound: SocketAddr, fingerprint: Fingerprint) -> std::io::Result<Self> {
        let (sessions, running) = mpsc::channel();
        let run = move || {
            let mut failure = String::new();
            let lans = looks(running, LOOK_EVERY).map(|()| listed(&interfaces()));
            follow(bound, lans, |addrs| {
                match Advertiser::start(addrs, bound.port(), fingerprint) {
                    Ok(a) => {
                        crate::log(format_args!("advertising _vetro._udp on {addrs:?}"));
                        failure.clear();
                        Some(a)
                    }
                    Err(e) => {
                        // Tried again at every look: logged once, not every 5 s.
                        let e = e.to_string();
                        if e != failure {
                            crate::log(format_args!("mDNS off, trying again: {e}"));
                            failure = e;
                        }
                        None
                    }
                }
            });
        };
        let thread = std::thread::Builder::new()
            .name("vetro-mdns".into())
            .spawn(run)?;
        Ok(Self {
            sessions: Some(sessions),
            thread: Some(thread),
        })
    }

    /// A session starts (`true`: no look until it ends) or has ended (`false`: one look now).
    /// Never blocks.
    pub fn session(&self, running: bool) {
        if let Some(s) = &self.sessions {
            let _ = s.send(running);
        }
    }
}

impl Drop for Follower {
    /// Withdraws the advertisement and ends the thread. Blocks like [`Advertiser`]'s drop: not
    /// on an async worker.
    fn drop(&mut self) {
        drop(self.sessions.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// When to look: now, then every `every` while no session runs (`running`, see
/// [`Follower::session`]) and at once when one ends, until the other end is dropped.
fn looks(running: mpsc::Receiver<bool>, every: Duration) -> impl Iterator<Item = ()> {
    let mut session = false;
    let wait = move || {
        loop {
            let news = if session {
                running.recv().ok()?
            } else {
                match running.recv_timeout(every) {
                    Ok(news) => news,
                    Err(mpsc::RecvTimeoutError::Timeout) => return Some(()),
                    Err(mpsc::RecvTimeoutError::Disconnected) => return None,
                }
            };
            // Only the latest counts: another session may have started meanwhile.
            session = running.try_iter().last().unwrap_or(news);
            if !session {
                return Some(());
            }
        }
    };
    std::iter::once(()).chain(std::iter::from_fn(wait))
}

/// Keeps one registration for the current set of addresses to advertise ([`dial_addrs`] of each
/// look at the LAN addresses), none while there is no address, and withdraws the last one when
/// `lans` ends. A changed set withdraws the old registration before it registers the new one, a
/// failed registration is tried again at the next look, and an unchanged set does nothing. A
/// failed listing (`None`) says nothing about the network: the registration stays.
/// shortcut: a change on one network withdraws the PC from all of them, so it leaves the
/// tablet's list for a second or two; update the running `mdns-sd` service if that bothers.
fn follow<A>(
    bound: SocketAddr,
    lans: impl Iterator<Item = Option<Vec<Ipv4Addr>>>,
    mut register: impl FnMut(&[Ipv4Addr]) -> Option<A>,
) {
    let mut current = None;
    let mut advert = None;
    for lan in lans.flatten() {
        let addrs = dial_addrs(bound, &lan);
        let mut set = addrs.clone();
        set.sort_unstable(); // the system may list the same addresses in another order
        if current.as_ref() == Some(&set) && (set.is_empty() || advert.is_some()) {
            continue;
        }
        drop(advert.take());
        if addrs.is_empty() {
            crate::log(format_args!(
                "mDNS off: no suitable LAN IPv4 address for {bound}"
            ));
        } else {
            advert = register(&addrs);
        }
        current = Some(set);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nic(name: &str, ip: &str, up: bool) -> Nic {
        Nic {
            name: name.into(),
            description: String::new(),
            index: 9,
            ip: ip.parse().unwrap(),
            prefix: 24,
            up,
        }
    }

    /// A USB tethering adapter as Windows names it: "Ethernet N", driver in the description.
    fn tether(description: &str, ip: &str, index: u32) -> Nic {
        Nic {
            name: format!("Ethernet {index}"),
            description: description.into(),
            index,
            ip: ip.parse().unwrap(),
            prefix: 24,
            up: true,
        }
    }

    const RNDIS: &str = "Remote NDIS based Internet Sharing Device";

    #[test]
    fn tethering_is_recognised_by_driver_as_run_hil_does() {
        // The same names as tools/hil/run-hil.ps1 -SelfTest ($TetherDriver).
        for d in [
            RNDIS,
            "SAMSUNG Mobile USB Remote NDIS Network Device",
            "UsbNcm Host Device",
            "remote ndis compatible device",
        ] {
            assert!(is_tether(&tether(d, "192.168.42.10", 21)), "{d}");
        }
        for d in [
            "Intel(R) Wi-Fi 6E AX211 160MHz",
            "Realtek USB GbE Family Controller", // a USB Ethernet dongle is no tablet
            "Hyper-V Virtual Ethernet Adapter",
            "",
        ] {
            assert!(!is_tether(&tether(d, "192.168.42.10", 21)), "{d}");
        }
    }

    #[test]
    fn a_session_is_on_usb_only_when_its_peer_is_on_the_cable_alone() {
        let wifi = nic("Wi-Fi", "192.168.1.20", true);
        let usb = tether(RNDIS, "10.42.0.7", 21);
        let on = |peer: &str, nics: &[Nic]| over_tether(peer.parse().unwrap(), nics);
        let both = [wifi.clone(), usb.clone()];
        assert!(on("10.42.0.129", &both));
        assert!(on("::ffff:10.42.0.129", &both), "IPv4-mapped");
        assert!(!on("192.168.1.30", &both), "Wi-Fi");
        assert!(!on("10.42.1.129", &both), "outside the /24: routed");
        assert!(!on("100.101.102.104", &both), "a VPN or a routed address");
        assert!(
            !on("fe80::1", &both),
            "IPv6: the engine listens on IPv4 only"
        );
        assert!(!on("10.42.0.129", &[wifi]));
        assert!(!on("10.42.0.129", &[]));
        // The same subnet on both: the address does not say which link it is.
        let same = [nic("Wi-Fi", "10.42.0.20", true), usb.clone()];
        assert!(!on("10.42.0.129", &same));
        assert!(!on("10.42.0.129", &[usb.clone(), same[0].clone()]));
        // An adapter that is down does not count, on either side.
        let wifi_down = nic("Wi-Fi", "10.42.0.20", false);
        assert!(on("10.42.0.129", &[wifi_down, usb.clone()]));
        assert!(!on("10.42.0.129", &[Nic { up: false, ..usb }]));
    }

    #[test]
    fn tethering_comes_first() {
        let nics = [
            nic("Wi-Fi", "192.168.1.20", true),
            nic("Ethernet 3", "100.64.0.9", true),
            tether(RNDIS, "10.42.0.7", 21), // Android 11+ picks a random private subnet
            tether("UsbNcm Host Device", "169.254.3.4", 22), // on, no DHCP answer yet
        ];
        let ips: Vec<String> = suitable(&nics).iter().map(ToString::to_string).collect();
        assert_eq!(ips, ["10.42.0.7", "192.168.1.20", "100.64.0.9"]);
    }

    #[test]
    fn tethering_that_holds_the_default_route_is_reported() {
        let wifi = nic("Wi-Fi", "192.168.1.20", true);
        let usb = tether(RNDIS, "192.168.42.10", 21);
        let ip = |s: &str| Some(s.parse().unwrap());
        let both = [wifi.clone(), usb.clone()];
        assert_eq!(route_thief(&both, ip("192.168.42.10")), Some(&usb));
        assert_eq!(
            route_thief(&both, ip("192.168.1.20")),
            None,
            "Wi-Fi keeps it"
        );
        assert_eq!(route_thief(&both, None), None, "no default route at all");
        // The tablet is this PC's only network: its route is the owner's choice, not R3.
        assert_eq!(
            route_thief(std::slice::from_ref(&usb), ip("192.168.42.10")),
            None
        );
        // The log names the adapter, and only a stolen route adds the fix with its index.
        let quiet = tether_report(&both, ip("192.168.1.20"));
        assert_eq!(quiet.len(), 1, "{quiet:?}");
        assert!(quiet[0].contains("Ethernet 21") && quiet[0].contains("192.168.42.10"));
        let warned = tether_report(&both, ip("192.168.42.10"));
        assert_eq!(warned.len(), 2, "{warned:?}");
        assert!(warned[1].contains("-InterfaceIndex 21 "), "{warned:?}");
        let down = Nic { up: false, ..usb };
        assert_eq!(route_thief(&[wifi, down], ip("192.168.42.10")), None);
    }

    #[test]
    fn the_machine_is_read_for_real() {
        let nics = interfaces();
        assert!(nics.iter().any(|n| n.ip.is_loopback()), "{nics:?}");
        #[cfg(windows)]
        assert_eq!(computer_name(), std::env::var("COMPUTERNAME").unwrap());
    }

    #[test]
    fn pair_uri_lists_the_bind_or_the_lan_addresses_tethering_first() {
        let lan: Vec<Ipv4Addr> = [
            "10.42.0.7",
            "192.168.1.20",
            "10.0.0.5",
            "10.0.0.6",
            "10.0.0.8",
        ]
        .iter()
        .map(|s| s.parse().unwrap())
        .collect();
        let at = |s: &str, lan: &[Ipv4Addr]| pair_ips(s.parse().unwrap(), lan).join(",");
        assert_eq!(
            at("0.0.0.0:47800", &lan),
            "10.42.0.7,192.168.1.20,10.0.0.5,10.0.0.6"
        );
        assert_eq!(at("192.168.1.20:47800", &lan), "192.168.1.20");
        assert_eq!(at("127.0.0.1:1", &lan), "127.0.0.1");
        assert_eq!(at("[::]:47800", &lan), "", "v6-only socket on Windows");
        assert_eq!(at("0.0.0.0:47800", &[]), "", "no interface: refuse");
    }

    #[test]
    fn a_session_on_a_cable_has_no_wifi_adapter() {
        use netdev::interface::types::InterfaceType;
        let interfaces = || {
            [
                ("wifi", InterfaceType::Wireless80211, "192.168.1.9/24"),
                ("cable", InterfaceType::Ethernet, "10.42.0.7/24"),
            ]
            .map(|(name, if_type, net)| netdev::Interface {
                name: name.into(),
                if_type,
                ipv4: vec![net.parse().unwrap()],
                ..netdev::Interface::dummy()
            })
            .to_vec()
        };
        let at = |ip: &str| wifi_among(interfaces(), ip.parse().unwrap());
        assert_eq!(at("10.42.0.7"), None);
        assert_eq!(at("192.168.1.10"), None, "no adapter has it");
        assert_eq!(at("192.168.1.9").as_deref(), Some("wifi"));
        assert_eq!(at("::ffff:192.168.1.9").as_deref(), Some("wifi"));
    }

    #[test]
    fn filters_what_a_tablet_cannot_reach() {
        let nics = [
            nic("Loopback Pseudo-Interface 1", "127.0.0.1", true),
            nic("lo", "127.0.0.1", true),
            nic("Wi-Fi", "169.254.10.2", true), // no DHCP answer
            nic("vEthernet (WSL)", "172.28.0.1", true),
            nic("VirtualBox Host-Only Network", "192.168.56.1", true),
            nic("VMware Network Adapter VMnet8", "192.168.17.1", true),
            nic("docker0", "172.17.0.1", true),
            nic("Tailscale", "100.101.102.103", true),
            nic("Ethernet 2", "192.168.1.9", false), // cable out
            nic("Wi-Fi", "0.0.0.0", true),
            nic("Wi-Fi", "224.0.0.251", true),
        ];
        assert!(suitable(&nics).is_empty());
    }

    #[test]
    fn keeps_wifi_and_usb_tethering_private_first_without_duplicates() {
        let nics = [
            nic("Ethernet 3", "100.64.0.9", true), // CGNAT range, still a real adapter
            nic("Wi-Fi", "192.168.1.20", true),
            nic("Wi-Fi", "192.168.1.20", true),
            nic("Ethernet 4", "192.168.42.129", true), // tethering by name only: no driver given
            nic("Local Area Connection", "10.0.0.5", true), // starts with "lo", is not "lo"
        ];
        let ips: Vec<String> = suitable(&nics).iter().map(ToString::to_string).collect();
        assert_eq!(
            ips,
            ["192.168.1.20", "192.168.42.129", "10.0.0.5", "100.64.0.9"]
        );
    }

    #[test]
    fn dial_addrs_follow_the_bind() {
        let lan: Vec<Ipv4Addr> = vec!["192.168.1.20".parse().unwrap(), "10.0.0.5".parse().unwrap()];
        let at = |s: &str| dial_addrs(s.parse().unwrap(), &lan);
        assert_eq!(at("0.0.0.0:47800"), lan);
        assert_eq!(at("10.0.0.5:47800"), vec![lan[1]]);
        assert!(at("127.0.0.1:47800").is_empty());
        assert!(at("172.16.0.9:47800").is_empty()); // not an interface address we know
        assert!(at("[::]:47800").is_empty());
        assert!(dial_addrs("0.0.0.0:1".parse().unwrap(), &[]).is_empty());
    }

    #[test]
    fn host_label_is_a_dns_label() {
        assert_eq!(host_label("My PC (2)"), "My-PC--2");
        assert_eq!(host_label("---"), "vetro");
        assert_eq!(host_label(&"a".repeat(100)).len(), 63);
    }

    /// What [`follow`] registers (`+`) and withdraws (`-`) for a socket bound at `bound`, one
    /// entry of `lans` per look (`FAILED`: a listing that failed); the first `failures`
    /// registrations fail (`!`).
    fn followed(bound: &str, lans: &[&[&str]], mut failures: usize) -> Vec<String> {
        use std::cell::RefCell;
        struct Fake<'a>(&'a RefCell<Vec<String>>, String);
        impl Drop for Fake<'_> {
            fn drop(&mut self) {
                self.0.borrow_mut().push(format!("-{}", self.1));
            }
        }
        let seen = RefCell::new(Vec::new());
        let lans = lans.iter().map(|lan| {
            (*lan != FAILED).then(|| {
                lan.iter()
                    .map(|ip| ip.parse().unwrap())
                    .collect::<Vec<Ipv4Addr>>()
            })
        });
        follow(bound.parse().unwrap(), lans, |addrs| {
            let addrs: Vec<String> = addrs.iter().map(ToString::to_string).collect();
            let addrs = addrs.join(",");
            if failures > 0 {
                failures -= 1;
                seen.borrow_mut().push(format!("!{addrs}"));
                return None;
            }
            seen.borrow_mut().push(format!("+{addrs}"));
            Some(Fake(&seen, addrs))
        });
        seen.into_inner()
    }

    const ANY: &str = "0.0.0.0:47800";
    const FAILED: &[&str] = &["failed"];

    #[test]
    fn a_failed_listing_keeps_the_registration() {
        assert_eq!(listed(&[]), None, "not even a loopback: the listing failed");
        let lo = nic("Loopback Pseudo-Interface 1", "127.0.0.1", true);
        assert_eq!(listed(&[lo]), Some(vec![]), "no network");
        let lans: [&[&str]; 6] = [FAILED, &["10.0.0.5"], FAILED, &["10.0.0.5"], FAILED, &[]];
        assert_eq!(followed(ANY, &lans, 0), ["+10.0.0.5", "-10.0.0.5"]);
    }

    #[test]
    fn one_registration_per_set_of_addresses() {
        let (wifi, cable, new) = ("192.168.1.20", "10.42.0.7", "192.168.1.31");
        let lans: [&[&str]; 10] = [
            &[], // engine started before the network
            &[],
            &[wifi],
            &[wifi],
            &[cable, wifi], // cable plugged in
            &[wifi, cable], // same set, listed in another order
            &[new],         // DHCP gave another address, cable out
            &[],            // network gone
            &[],
            &[wifi],
        ];
        assert_eq!(
            followed(ANY, &lans, 0),
            [
                "+192.168.1.20",
                "-192.168.1.20", // the old one goes before the new one comes
                "+10.42.0.7,192.168.1.20",
                "-10.42.0.7,192.168.1.20",
                "+192.168.1.31",
                "-192.168.1.31",
                "+192.168.1.20",
                "-192.168.1.20", // the engine stops
            ]
        );
        assert!(followed(ANY, &[&[], &[]], 0).is_empty());
    }

    #[test]
    fn a_failed_registration_is_tried_again() {
        let lans: [&[&str]; 4] = [&["10.0.0.5"]; 4];
        assert_eq!(
            followed(ANY, &lans, 2),
            ["!10.0.0.5", "!10.0.0.5", "+10.0.0.5", "-10.0.0.5"]
        );
    }

    #[test]
    fn an_explicit_bind_is_advertised_only_while_its_address_exists() {
        let lans: [&[&str]; 4] = [
            &["10.0.0.5", "192.168.1.20"],
            &["10.0.0.5"],     // another network changed
            &["192.168.1.31"], // a new address, where this socket does not listen
            &["10.0.0.5"],
        ];
        assert_eq!(
            followed("10.0.0.5:47800", &lans, 0),
            ["+10.0.0.5", "-10.0.0.5", "+10.0.0.5", "-10.0.0.5"]
        );
        assert!(followed("127.0.0.1:47800", &lans, 0).is_empty());
    }

    #[test]
    fn looks_at_once_then_until_stopped() {
        let (stop, running) = mpsc::channel();
        let mut hourly = looks(running, Duration::from_secs(3600));
        assert_eq!(hourly.next(), Some(()), "the first look does not wait");
        drop(stop);
        assert_eq!(
            hourly.next(),
            None,
            "a stop does not wait for the next look"
        );
        let (_stop, running) = mpsc::channel();
        assert_eq!(looks(running, Duration::from_millis(1)).take(3).count(), 3);
    }

    #[test]
    fn no_look_during_a_session_and_one_when_it_ends() {
        let long = Duration::from_millis(100);
        let (sessions, running) = mpsc::channel();
        let mut often = looks(running, Duration::from_millis(1));
        often.next();
        sessions.send(true).unwrap();
        let start = std::time::Instant::now();
        let session = std::thread::spawn(move || {
            std::thread::sleep(long);
            sessions.send(false).unwrap();
            sessions
        });
        assert_eq!(often.next(), Some(()));
        assert!(start.elapsed() >= long, "a look during the session");
        drop(session.join().unwrap());

        let (sessions, running) = mpsc::channel();
        let mut hourly = looks(running, Duration::from_secs(3600));
        hourly.next();
        sessions.send(true).unwrap();
        sessions.send(false).unwrap();
        assert_eq!(hourly.next(), Some(()), "at once, not a period later");
        for s in [true, false, true] {
            sessions.send(s).unwrap();
        }
        drop(sessions);
        assert_eq!(hourly.next(), None, "the next session has started");
    }
}
