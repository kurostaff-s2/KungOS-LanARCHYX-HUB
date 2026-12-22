//! A small DNS lookup (A records over UDP) against one chosen server. The system resolver
//! cannot do this: the cache setup has to know what *this* server answers.

use std::net::{Ipv4Addr, UdpSocket};
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(2);

fn question(id: u16, name: &str) -> Vec<u8> {
    let mut q = Vec::with_capacity(32 + name.len());
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]); // recursion wanted, one question
    for label in name.split('.') {
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 1, 0, 1]); // end of name, type A, class IN
    q
}

/// The position after the name at `at` (labels, or a pointer to an earlier name).
fn skip_name(b: &[u8], mut at: usize) -> Option<usize> {
    loop {
        match *b.get(at)? {
            0 => return Some(at + 1),
            n if n & 0xC0 == 0xC0 => return Some(at + 2),
            n => at += 1 + n as usize,
        }
    }
}

/// The A records in an answer. None when it is not a good answer to question `id`.
fn addresses(b: &[u8], id: u16) -> Option<Vec<Ipv4Addr>> {
    let word = |at: usize| Some(u16::from_be_bytes([*b.get(at)?, *b.get(at + 1)?]));
    if word(0)? != id || b.get(2)? & 0x80 == 0 || b.get(3)? & 0x0F != 0 {
        return None;
    }
    let mut at = 12;
    for _ in 0..word(4)? {
        at = skip_name(b, at)? + 4;
    }
    let mut found = Vec::new();
    for _ in 0..word(6)? {
        at = skip_name(b, at)?;
        let (kind, len) = (word(at)?, word(at + 8)? as usize);
        let data = b.get(at + 10..at + 10 + len)?;
        if let (1, &[a, b, c, d]) = (kind, data) {
            found.push(Ipv4Addr::new(a, b, c, d));
        }
        at += 10 + len;
    }
    Some(found)
}

pub fn lookup(server: Ipv4Addr, name: &str) -> Result<Vec<Ipv4Addr>, String> {
    let s = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(WAIT)).map_err(|e| e.to_string())?;
    s.connect((server, 53)).map_err(|e| e.to_string())?;
    let id = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(1)
        >> 4) as u16;
    s.send(&question(id, name)).map_err(|e| format!("{server}: {e}"))?;
    let mut buf = [0u8; 1500];
    let n = s.recv(&mut buf).map_err(|_| format!("{server} does not answer DNS"))?;
    addresses(&buf[..n], id).ok_or_else(|| format!("{server} could not look up {name}"))
}

/// Does this server resolve ordinary internet names?
pub fn answers(server: Ipv4Addr) -> bool {
    lookup(server, "store.steampowered.com").is_ok_and(|a| !a.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(id: u16) -> Vec<u8> {
        let mut b = question(id, "a.example.com");
        b[2] = 0x81;
        b[3] = 0x80;
        b[7] = 2; // two answers: a CNAME, then an A record
        b.extend_from_slice(&[0xC0, 12, 0, 5, 0, 1, 0, 0, 0, 60, 0, 4, 1, b'b', 0xC0, 14]);
        b.extend_from_slice(&[0xC0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 192, 168, 2, 138]);
        b
    }

    #[test]
    fn reads_the_address_behind_a_cname() {
        assert_eq!(addresses(&answer(7), 7), Some(vec![Ipv4Addr::new(192, 168, 2, 138)]));
    }

    #[test]
    fn refuses_errors_other_answers_and_cut_off_packets() {
        assert_eq!(addresses(&answer(7), 8), None);
        let mut servfail = answer(7);
        servfail[3] = 0x82;
        assert_eq!(addresses(&servfail, 7), None);
        let whole = answer(7);
        for n in 0..whole.len() {
            assert_eq!(addresses(&whole[..n], 7), None, "cut at {n}");
        }
    }
}
