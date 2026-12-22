//! LAN discovery of the engine: which addresses to give out, and the mDNS advertisement
//! (ARCHITECTURE section 5.5, "Discovery").
//!
//! The listening socket is IPv4-only (section 8, "Listening address"), so only A records are
//! published: an AAAA record would point the client at an address nothing listens on.

use mdns_sd::{IfKind, ServiceDaemon, ServiceInfo};
use netdev::ipnet::Ipv4Net;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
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
    /// a secret. `addrs` must not be empty.
    /// shortcut: the address list is fixed at start; a network change (Wi-Fi roam, tethering
    /// plugged in) needs a restart until the tray re-registers on change (M1-12).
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
}
