//! Wake-on-LAN: the magic packet (6 x 0xFF, then the MAC 16 times) sent to every broadcast
//! address this machine has, on UDP ports 9 and 7, as the Python helper does.

use std::collections::BTreeSet;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};

pub fn parse_mac(text: &str) -> Result<[u8; 6], String> {
    let hex: String = text.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    let stripped: String = text.chars().filter(|c| !matches!(c, ':' | '-' | '.' | ' ')).collect();
    if hex.len() != 12 || stripped.len() != 12 {
        return Err(format!("bad MAC {text:?}"));
    }
    let mut mac = [0u8; 6];
    for (i, byte) in mac.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(|_| format!("bad MAC {text:?}"))?;
    }
    if mac == [0u8; 6] || mac == [0xffu8; 6] {
        return Err(format!("bad MAC {text:?}"));
    }
    Ok(mac)
}

pub fn magic_packet(mac: &[u8; 6]) -> [u8; 102] {
    let mut p = [0xffu8; 102];
    for i in 0..16 {
        p[6 + i * 6..12 + i * 6].copy_from_slice(mac);
    }
    p
}

/// 255.255.255.255 plus each up, non-loopback interface's IPv4 broadcast address.
pub fn broadcast_targets() -> Vec<Ipv4Addr> {
    use nix::net::if_::InterfaceFlags;
    let mut out = BTreeSet::from([Ipv4Addr::BROADCAST]);
    if let Ok(addrs) = nix::ifaddrs::getifaddrs() {
        for ifa in addrs {
            if ifa.flags.contains(InterfaceFlags::IFF_LOOPBACK) || !ifa.flags.contains(InterfaceFlags::IFF_UP) {
                continue;
            }
            if let Some(bc) = ifa.broadcast.as_ref().and_then(|s| s.as_sockaddr_in()) {
                let ip = bc.ip();
                if !ip.is_unspecified() {
                    out.insert(ip);
                }
            }
        }
    }
    out.into_iter().collect()
}

/// Send the packet; Ok with how many datagrams left, Err only when none could be sent.
pub fn send(mac_text: &str) -> Result<usize, String> {
    let mac = parse_mac(mac_text)?;
    let packet = magic_packet(&mac);
    let sock = UdpSocket::bind("0.0.0.0:0").map_err(|e| format!("socket: {e}"))?;
    sock.set_broadcast(true).map_err(|e| format!("broadcast: {e}"))?;
    let mut sent = 0;
    let mut last_err = String::new();
    for addr in broadcast_targets() {
        for port in [9u16, 7] {
            match sock.send_to(&packet, SocketAddrV4::new(addr, port)) {
                Ok(_) => sent += 1,
                Err(e) => last_err = format!("{addr}:{port}: {e}"),
            }
        }
    }
    if sent == 0 {
        return Err(format!("no packet left this machine ({last_err})"));
    }
    Ok(sent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_mac_forms() {
        let want = [0x00, 0xe0, 0x4c, 0x1c, 0xfc, 0xda];
        assert_eq!(parse_mac("00:E0:4C:1C:FC:DA").unwrap(), want);
        assert_eq!(parse_mac("00-e0-4c-1c-fc-da").unwrap(), want);
        assert_eq!(parse_mac("00e04c1cfcda").unwrap(), want);
    }

    #[test]
    fn refuses_bad_macs() {
        assert!(parse_mac("00:E0:4C:1C:FC").is_err());
        assert!(parse_mac("00:E0:4C:1C:FC:DZ").is_err());
        assert!(parse_mac("00:00:00:00:00:00").is_err());
        assert!(parse_mac("FF:FF:FF:FF:FF:FF").is_err());
    }

    #[test]
    fn packet_has_header_and_sixteen_copies() {
        let mac = [1, 2, 3, 4, 5, 6];
        let p = magic_packet(&mac);
        assert_eq!(&p[..6], &[0xff; 6]);
        for i in 0..16 {
            assert_eq!(&p[6 + i * 6..12 + i * 6], &mac);
        }
    }

    #[test]
    fn broadcast_targets_always_include_the_limited_broadcast() {
        assert!(broadcast_targets().contains(&Ipv4Addr::BROADCAST));
    }
}
