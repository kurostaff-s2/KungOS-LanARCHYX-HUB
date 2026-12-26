//! The hub's end of a PC's cable test (iStation `net_test`): plain HTTP on port 7780, for
//! machines on the café network only.
//!
//!   GET  /down   zeros until the PC has enough (at most `MAX_TIME`)
//!   POST /up     reads and throws away what the PC sends
//!   GET  /ping   an empty answer

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};

pub const PORT: u16 = 7780;
const MAX_TIME: Duration = Duration::from_secs(10);
/// Enough for two PCs testing at once with several streams each.
const MAX_OPEN: usize = 16;
static OPEN: AtomicUsize = AtomicUsize::new(0);

/// The café network is a /24: the hub's own first three numbers.
fn same_network(peer: IpAddr, own: Ipv4Addr) -> bool {
    match peer {
        IpAddr::V4(p) => p.octets()[..3] == own.octets()[..3],
        IpAddr::V6(_) => false,
    }
}

fn respond(mut s: &TcpStream, code: &str, length: Option<u64>) -> io::Result<()> {
    let length = length.map(|n| format!("Content-Length: {n}\r\n")).unwrap_or_default();
    write!(s, "HTTP/1.1 {code}\r\nContent-Type: application/octet-stream\r\n{length}Connection: close\r\n\r\n")
}

fn serve(s: TcpStream) -> io::Result<()> {
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    s.set_write_timeout(Some(Duration::from_secs(5)))?;
    s.set_nodelay(true)?;
    let end = Instant::now() + MAX_TIME;
    let mut r = BufReader::with_capacity(64 * 1024, &s);
    let mut head = String::new();
    let mut length = 0u64;
    loop {
        let mut line = String::new();
        if (&mut r).take(4096).read_line(&mut line)? == 0 || head.len() > 16 * 1024 {
            return Ok(());
        }
        if line.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("content-length")) {
            let _ = k;
            length = v.trim().parse().unwrap_or(0);
        }
        head.push_str(&line);
    }
    let mut buf = vec![0u8; 64 * 1024];
    match head.lines().next().unwrap_or("").split(' ').take(2).collect::<Vec<_>>()[..] {
        ["GET", "/ping"] => respond(&s, "200 OK", Some(0)),
        ["GET", "/down"] => {
            respond(&s, "200 OK", None)?;
            while Instant::now() < end {
                (&s).write_all(&buf)?;
            }
            Ok(())
        }
        ["POST", "/up"] => {
            while length > 0 && Instant::now() < end {
                match r.read(&mut buf)? {
                    0 => return Ok(()),
                    n => length = length.saturating_sub(n as u64),
                }
            }
            respond(&s, "200 OK", Some(0))
        }
        _ => respond(&s, "404 Not Found", Some(0)),
    }
}

fn accept(listener: TcpListener, own: impl Fn() -> Option<Ipv4Addr>) {
    for s in listener.incoming().flatten() {
        let allowed = matches!((s.peer_addr(), own()), (Ok(p), Some(o)) if same_network(p.ip(), o));
        if !allowed || OPEN.load(SeqCst) >= MAX_OPEN {
            continue;
        }
        OPEN.fetch_add(1, SeqCst);
        std::thread::spawn(move || {
            let _ = serve(s);
            OPEN.fetch_sub(1, SeqCst);
        });
    }
}

pub fn start() {
    std::thread::spawn(|| match TcpListener::bind(("0.0.0.0", PORT)) {
        Ok(l) => accept(l, || crate::health::lan_ip().ok()?.parse().ok()),
        Err(e) => crate::log(format!("PC cable tests off: port {PORT}: {e}")),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(own: Ipv4Addr) -> std::net::SocketAddr {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap();
        std::thread::spawn(move || accept(l, move || Some(own)));
        at
    }

    fn talk(at: std::net::SocketAddr, send: &[u8], take: u64) -> Vec<u8> {
        let mut s = TcpStream::connect(at).unwrap();
        s.write_all(send).unwrap();
        let mut out = Vec::new();
        let _ = s.take(take).read_to_end(&mut out);
        out
    }

    #[test]
    fn answers_pings_downloads_and_uploads() {
        let at = server(Ipv4Addr::new(127, 0, 0, 9));
        assert!(talk(at, b"GET /ping HTTP/1.1\r\nHost: h\r\n\r\n", 999).starts_with(b"HTTP/1.1 200"));
        assert_eq!(talk(at, b"GET /down HTTP/1.1\r\n\r\n", 3_000_000).len(), 3_000_000);
        let mut up = b"POST /up HTTP/1.1\r\ncontent-length: 500000\r\n\r\n".to_vec();
        up.resize(up.len() + 500_000, 1);
        assert!(talk(at, &up, 999).starts_with(b"HTTP/1.1 200"));
        assert!(talk(at, b"GET /etc/passwd HTTP/1.1\r\n\r\n", 999).starts_with(b"HTTP/1.1 404"));
    }

    /// Serves port 7780 for a minute, for iStation's `tests_this_machine` (by hand: `-- --ignored`).
    #[test]
    #[ignore]
    fn serve_a_minute() {
        start();
        std::thread::sleep(Duration::from_secs(60));
    }

    #[test]
    fn other_networks_get_nothing() {
        let at = server(Ipv4Addr::new(192, 168, 2, 138));
        assert!(talk(at, b"GET /ping HTTP/1.1\r\n\r\n", 999).is_empty());
        assert!(same_network("192.168.2.20".parse().unwrap(), Ipv4Addr::new(192, 168, 2, 138)));
        assert!(!same_network("100.106.251.47".parse().unwrap(), Ipv4Addr::new(192, 168, 2, 138)));
    }
}
