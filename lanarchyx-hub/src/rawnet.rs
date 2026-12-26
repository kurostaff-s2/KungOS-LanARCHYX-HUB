//! Checks that need whole Ethernet frames: a cable loop, two machines on one address, a
//! second router handing out addresses, and which PCs answer on the cable (Windows ignores
//! ping, but every machine that is on answers ARP). Root only.

use nix::libc;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

pub type Mac = [u8; 6];
const BROADCAST: Mac = [0xff; 6];
const ETH_IP: u16 = 0x0800;
const ETH_ARP: u16 = 0x0806;
/// Set aside by IEEE for local experiments: no other device uses or answers it.
const ETH_PROBE: u16 = 0x88B5;
const PROBE_MARK: &[u8] = b"lanarchyx-loop-probe";

pub fn mac_text(m: &Mac) -> String {
    m.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

/// A packet socket on one interface for one kind of frame.
struct Raw {
    fd: i32,
    index: i32,
}

impl Drop for Raw {
    fn drop(&mut self) {
        unsafe { libc::close(self.fd) };
    }
}

impl Raw {
    fn open(iface: &str, kind: u16) -> Result<Raw, String> {
        let err = |what: &str| format!("{what}: {}", io::Error::last_os_error());
        let name = std::ffi::CString::new(iface).map_err(|e| e.to_string())?;
        unsafe {
            let index = libc::if_nametoindex(name.as_ptr()) as i32;
            if index == 0 {
                return Err(err(iface));
            }
            let fd = libc::socket(libc::AF_PACKET, libc::SOCK_RAW | libc::SOCK_CLOEXEC, kind.to_be() as i32);
            if fd < 0 {
                return Err(err("packet socket"));
            }
            let raw = Raw { fd, index };
            let mut addr: libc::sockaddr_ll = std::mem::zeroed();
            addr.sll_family = libc::AF_PACKET as u16;
            addr.sll_protocol = kind.to_be();
            addr.sll_ifindex = index;
            let len = std::mem::size_of::<libc::sockaddr_ll>() as u32;
            if libc::bind(fd, &addr as *const _ as *const libc::sockaddr, len) != 0 {
                return Err(err("bind"));
            }
            Ok(raw)
        }
    }

    fn send(&self, frame: &[u8]) -> Result<(), String> {
        unsafe {
            let mut addr: libc::sockaddr_ll = std::mem::zeroed();
            addr.sll_family = libc::AF_PACKET as u16;
            addr.sll_ifindex = self.index;
            addr.sll_halen = 6;
            addr.sll_addr[..6].copy_from_slice(&frame[..6]);
            let n = libc::sendto(
                self.fd,
                frame.as_ptr() as *const _,
                frame.len(),
                0,
                &addr as *const _ as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_ll>() as u32,
            );
            if n < 0 { Err(format!("send: {}", io::Error::last_os_error())) } else { Ok(()) }
        }
    }

    /// Every frame that came in from the cable until `wait` is over (`seen` false stops early).
    fn listen(&self, wait: Duration, mut seen: impl FnMut(&[u8]) -> bool) {
        let end = Instant::now() + wait;
        let mut buf = [0u8; 2048];
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            unsafe {
                let mut p = libc::pollfd { fd: self.fd, events: libc::POLLIN, revents: 0 };
                if libc::poll(&mut p, 1, left.as_millis().max(1) as i32) <= 0 {
                    continue;
                }
                let mut from: libc::sockaddr_ll = std::mem::zeroed();
                let mut len = std::mem::size_of::<libc::sockaddr_ll>() as u32;
                let n = libc::recvfrom(
                    self.fd,
                    buf.as_mut_ptr() as *mut _,
                    buf.len(),
                    libc::MSG_DONTWAIT,
                    &mut from as *mut _ as *mut libc::sockaddr,
                    &mut len,
                );
                // Linux shows a packet socket this machine's own frames too: not from the cable.
                if n <= 0 || from.sll_pkttype == libc::PACKET_OUTGOING {
                    continue;
                }
                if !seen(&buf[..n as usize]) {
                    return;
                }
            }
        }
    }
}

fn ethernet(to: &Mac, from: &Mac, kind: u16) -> Vec<u8> {
    let mut f = Vec::with_capacity(400);
    f.extend_from_slice(to);
    f.extend_from_slice(from);
    f.extend_from_slice(&kind.to_be_bytes());
    f
}

// ---- cable loop

fn is_probe(frame: &[u8], own: &Mac, id: u64) -> bool {
    frame.get(6..12) == Some(own)
        && frame.get(12..14) == Some(&ETH_PROBE.to_be_bytes())
        && frame.get(14..14 + PROBE_MARK.len()) == Some(PROBE_MARK)
        && frame.get(14 + PROBE_MARK.len()..22 + PROBE_MARK.len()) == Some(&id.to_be_bytes())
}

/// Send one broadcast and see whether it comes back in: only a loop returns it.
pub fn looped(iface: &str, own: &Mac) -> Result<bool, String> {
    let raw = Raw::open(iface, ETH_PROBE)?;
    let id = nonce();
    let mut f = ethernet(&BROADCAST, own, ETH_PROBE);
    f.extend_from_slice(PROBE_MARK);
    f.extend_from_slice(&id.to_be_bytes());
    f.resize(60, 0);
    raw.send(&f)?;
    let mut back = false;
    raw.listen(Duration::from_millis(700), |frame| {
        back = is_probe(frame, own, id);
        !back
    });
    Ok(back)
}

fn nonce() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1)
}

// ---- who answers for which address

fn arp_request(own_mac: &Mac, own_ip: Ipv4Addr, target: Ipv4Addr) -> Vec<u8> {
    let mut f = ethernet(&BROADCAST, own_mac, ETH_ARP);
    f.extend_from_slice(&[0, 1, 8, 0, 6, 4, 0, 1]); // Ethernet, IPv4, request
    f.extend_from_slice(own_mac);
    f.extend_from_slice(&own_ip.octets());
    f.extend_from_slice(&[0; 6]);
    f.extend_from_slice(&target.octets());
    f.resize(60, 0);
    f
}

fn arp_reply(frame: &[u8]) -> Option<(Ipv4Addr, Mac)> {
    if frame.len() < 42 || frame[12..22] != [8, 6, 0, 1, 8, 0, 6, 4, 0, 2] {
        return None;
    }
    let ip = Ipv4Addr::new(frame[28], frame[29], frame[30], frame[31]);
    Some((ip, frame[22..28].try_into().ok()?))
}

/// Ask for every address twice; the machines that answered for each.
pub fn who_has(
    iface: &str,
    own_mac: &Mac,
    own_ip: Ipv4Addr,
    targets: &[Ipv4Addr],
) -> Result<BTreeMap<Ipv4Addr, BTreeSet<Mac>>, String> {
    let raw = Raw::open(iface, ETH_ARP)?;
    let mut out: BTreeMap<Ipv4Addr, BTreeSet<Mac>> = BTreeMap::new();
    for _ in 0..2 {
        for t in targets {
            raw.send(&arp_request(own_mac, own_ip, *t))?;
        }
        raw.listen(Duration::from_millis(600), |frame| {
            if let Some((ip, mac)) = arp_reply(frame).filter(|(ip, _)| targets.contains(ip)) {
                out.entry(ip).or_default().insert(mac);
            }
            true
        });
    }
    // This hub's own address: an answer from the cable is another machine using it.
    raw.send(&arp_request(own_mac, Ipv4Addr::UNSPECIFIED, own_ip))?;
    raw.listen(Duration::from_millis(300), |frame| {
        if let Some((ip, mac)) = arp_reply(frame).filter(|(ip, mac)| *ip == own_ip && mac != own_mac) {
            out.entry(ip).or_default().insert(mac);
        }
        true
    });
    Ok(out)
}

// ---- who hands out addresses

fn checksum(b: &[u8]) -> u16 {
    let mut sum: u32 = b.chunks(2).map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)]) as u32).sum();
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// A DHCP question ("who can give me an address?"). It carries the hub's own card, so a server
/// answers with the hub's reserved address and no other address is held.
fn dhcp_discover(own: &Mac, xid: u32) -> Vec<u8> {
    let mut d = vec![1, 1, 6, 0];
    d.extend_from_slice(&xid.to_be_bytes());
    d.extend_from_slice(&[0, 0, 0x80, 0]); // answer by broadcast
    d.extend_from_slice(&[0; 16]);
    d.extend_from_slice(own);
    d.resize(236, 0);
    d.extend_from_slice(&[99, 130, 83, 99, 53, 1, 1, 255]);
    d.resize(300, 0);

    let udp_len = (d.len() + 8) as u16;
    let mut ip = vec![0x45, 0];
    ip.extend_from_slice(&(udp_len + 20).to_be_bytes());
    ip.extend_from_slice(&[0, 0, 0, 0, 64, 17, 0, 0, 0, 0, 0, 0, 255, 255, 255, 255]);
    let sum = checksum(&ip);
    ip[10..12].copy_from_slice(&sum.to_be_bytes());

    let mut f = ethernet(&BROADCAST, own, ETH_IP);
    f.extend_from_slice(&ip);
    f.extend_from_slice(&[0, 68, 0, 67]);
    f.extend_from_slice(&udp_len.to_be_bytes());
    f.extend_from_slice(&[0, 0]); // no UDP checksum: allowed in IPv4
    f.extend_from_slice(&d);
    f
}

/// The server behind an offer to question `xid`: its own id (option 54), else who sent it.
fn dhcp_offer(frame: &[u8], xid: u32) -> Option<Ipv4Addr> {
    if frame.get(12..14)? != ETH_IP.to_be_bytes() || *frame.get(23)? != 17 {
        return None;
    }
    let ip = frame.get(14..)?;
    let udp = ip.get((ip[0] & 0x0f) as usize * 4..)?;
    if udp.get(0..4)? != [0, 67, 0, 68] {
        return None;
    }
    let d = udp.get(8..)?;
    if d.get(4..8)? != xid.to_be_bytes() || d.get(236..240)? != [99, 130, 83, 99] {
        return None;
    }
    let (mut kind, mut server, mut at) = (0, None, 240);
    while let Some(&code) = d.get(at) {
        match code {
            0 => at += 1,
            255 => break,
            _ => {
                let len = *d.get(at + 1)? as usize;
                let v = d.get(at + 2..at + 2 + len)?;
                match (code, v) {
                    (53, [k]) => kind = *k,
                    (54, &[a, b, c, e]) => server = Some(Ipv4Addr::new(a, b, c, e)),
                    _ => {}
                }
                at += 2 + len;
            }
        }
    }
    (kind == 2).then(|| server.unwrap_or(Ipv4Addr::new(ip[12], ip[13], ip[14], ip[15])))
}

pub fn dhcp_servers(iface: &str, own: &Mac) -> Result<BTreeSet<Ipv4Addr>, String> {
    let raw = Raw::open(iface, ETH_IP)?;
    let xid = nonce() as u32;
    raw.send(&dhcp_discover(own, xid))?;
    let mut out = BTreeSet::new();
    raw.listen(Duration::from_millis(2500), |frame| {
        out.extend(dhcp_offer(frame, xid));
        true
    });
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: Mac = [0xe8, 0x9c, 0x25, 0xdd, 0x91, 0xdd];

    #[test]
    fn only_this_hubs_own_probe_counts_as_a_loop() {
        let mut f = ethernet(&BROADCAST, &OWN, ETH_PROBE);
        f.extend_from_slice(PROBE_MARK);
        f.extend_from_slice(&7u64.to_be_bytes());
        assert!(is_probe(&f, &OWN, 7));
        assert!(!is_probe(&f, &OWN, 8));
        assert!(!is_probe(&f, &[1; 6], 7));
        assert!(!is_probe(&f[..30], &OWN, 7));
    }

    #[test]
    fn reads_an_arp_reply_and_not_a_request() {
        let mut f = arp_request(&OWN, Ipv4Addr::new(192, 168, 2, 138), Ipv4Addr::new(192, 168, 2, 1));
        assert_eq!(f.len(), 60);
        assert_eq!(arp_reply(&f), None);
        f[21] = 2;
        assert_eq!(arp_reply(&f), Some((Ipv4Addr::new(192, 168, 2, 138), OWN)));
        assert_eq!(arp_reply(&f[..41]), None);
    }

    /// A server's answer to `dhcp_discover`, from 192.168.1.1.
    fn offer(xid: u32, kind: u8, named: bool) -> Vec<u8> {
        let mut f = dhcp_discover(&OWN, xid);
        f[26..30].copy_from_slice(&[192, 168, 1, 1]);
        f[34..38].copy_from_slice(&[0, 67, 0, 68]);
        let opt = 14 + 20 + 8 + 240;
        f[opt + 2] = kind;
        if named {
            f[opt + 3..opt + 10].copy_from_slice(&[54, 4, 192, 168, 2, 1, 255]);
        }
        f
    }

    #[test]
    fn reads_who_offered_an_address() {
        assert_eq!(dhcp_offer(&offer(9, 2, true), 9), Some(Ipv4Addr::new(192, 168, 2, 1)));
        assert_eq!(dhcp_offer(&offer(9, 2, false), 9), Some(Ipv4Addr::new(192, 168, 1, 1)));
        assert_eq!(dhcp_offer(&offer(9, 2, true), 8), None, "someone else's question");
        assert_eq!(dhcp_offer(&offer(9, 5, true), 9), None, "not an offer");
        assert_eq!(dhcp_offer(&dhcp_discover(&OWN, 9), 9), None, "our own question");
        let whole = offer(9, 2, true);
        for n in 0..whole.len() {
            dhcp_offer(&whole[..n], 9); // cut short: no panic
        }
    }

    #[test]
    fn the_ip_header_adds_up() {
        assert_eq!(checksum(&dhcp_discover(&OWN, 1)[14..34]), 0);
    }
}
