//! Internet speed from the hub. Several downloads run side by side for a few seconds, in
//! 5 MB pieces: Cloudflare refuses large ones (HTTP 429, 2026-12-26). When it refuses, a file
//! server in Mumbai stands in for the download.

use lanarchyx_common::net::Speed;
use std::io::Read;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const DOWN: [&str; 2] =
    ["https://speed.cloudflare.com/__down?bytes=5000000", "https://bom-in-ping.vultr.com/vultr.com.100MB.bin"];
const UP: &str = "https://speed.cloudflare.com/__up";
const STREAMS: usize = 6;
const UP_PIECE: usize = 2_000_000;
/// Not counted: connections are still speeding up.
const WARM: Duration = Duration::from_secs(1);
const MEASURE: Duration = Duration::from_secs(5);

static BUSY: Mutex<()> = Mutex::new(());

fn mbps(bytes: u64, over: Duration) -> Option<f64> {
    (bytes > 0).then(|| (bytes as f64 * 8.0 / over.as_secs_f64() / 1e5).round() / 10.0)
}

/// Run `STREAMS` workers and count what they move after the warm-up.
fn measure(work: impl Fn(&AtomicU64, &AtomicBool) + Send + Sync + 'static) -> Option<f64> {
    let (count, stop) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
    let work = Arc::new(work);
    for _ in 0..STREAMS {
        let (count, stop, work) = (count.clone(), stop.clone(), work.clone());
        std::thread::spawn(move || work(&count, &stop));
    }
    std::thread::sleep(WARM);
    let (before, from) = (count.load(Relaxed), Instant::now());
    std::thread::sleep(MEASURE);
    let moved = count.load(Relaxed) - before;
    stop.store(true, Relaxed);
    mbps(moved, from.elapsed())
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new().timeout(Duration::from_secs(12)).user_agent(crate::api::USER_AGENT).build()
}

fn download(agent: &ureq::Agent, count: &AtomicU64, stop: &AtomicBool) {
    let mut from = 0;
    let mut buf = vec![0u8; 64 * 1024];
    while !stop.load(Relaxed) && from < DOWN.len() {
        let Ok(resp) = agent.get(DOWN[from]).call() else {
            from += 1;
            continue;
        };
        let mut body = resp.into_reader();
        while !stop.load(Relaxed) {
            match body.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => count.fetch_add(n as u64, Relaxed),
                Err(_) => return,
            };
        }
    }
}

/// Zeros that count themselves as they are sent.
struct Sending<'a> {
    left: usize,
    count: &'a AtomicU64,
    stop: &'a AtomicBool,
}

impl Read for Sending<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.stop.load(Relaxed) {
            return Err(std::io::Error::other("done"));
        }
        let n = buf.len().min(self.left);
        buf[..n].fill(0);
        self.left -= n;
        self.count.fetch_add(n as u64, Relaxed);
        Ok(n)
    }
}

fn upload(agent: &ureq::Agent, count: &AtomicU64, stop: &AtomicBool) {
    while !stop.load(Relaxed) {
        let sent = agent
            .post(UP)
            .set("Content-Length", &UP_PIECE.to_string())
            .send(Sending { left: UP_PIECE, count, stop });
        if sent.is_err() {
            return;
        }
    }
}

/// The middle of five connection times: the round trip to the internet.
fn ping_ms() -> Option<f64> {
    let to = ("1.1.1.1", 443).to_socket_addrs().ok()?.next()?;
    let mut t: Vec<f64> = (0..5)
        .filter_map(|_| {
            let from = Instant::now();
            TcpStream::connect_timeout(&to, Duration::from_secs(2)).ok()?;
            Some(from.elapsed().as_secs_f64() * 1000.0)
        })
        .collect();
    t.sort_by(f64::total_cmp);
    t.get(t.len() / 2).map(|ms| (ms * 10.0).round() / 10.0)
}

/// About 13 s. One at a time: two would share the line and both read low.
pub fn test() -> Result<Speed, String> {
    let _one = BUSY.try_lock().map_err(|_| "A speed test is already running".to_string())?;
    let ping_ms = ping_ms();
    let a = agent();
    let b = a.clone();
    let down_mbps = measure(move |c, s| download(&a, c, s));
    let up_mbps = measure(move |c, s| upload(&b, c, s));
    if down_mbps.is_none() && up_mbps.is_none() {
        return Err("The speed test servers did not answer. The internet may be down.".into());
    }
    Ok(Speed { at: lanarchyx_common::status::now(), down_mbps, up_mbps, ping_ms })
}

pub fn print() -> Result<(), String> {
    println!("Testing, about 15 seconds...");
    let s = test()?;
    let show = |v: Option<f64>, unit: &str| v.map(|v| format!("{v} {unit}")).unwrap_or_else(|| "no answer".into());
    println!("Download: {}", show(s.down_mbps, "Mbit/s"));
    println!("Upload:   {}", show(s.up_mbps, "Mbit/s"));
    println!("Ping:     {}", show(s.ping_ms, "ms"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_become_megabits() {
        assert_eq!(mbps(62_500_000, Duration::from_secs(5)), Some(100.0));
        assert_eq!(mbps(0, Duration::from_secs(5)), None);
    }

    #[test]
    fn an_upload_piece_ends_and_is_counted() {
        let (count, stop) = (AtomicU64::new(0), AtomicBool::new(false));
        let mut s = Sending { left: 100_000, count: &count, stop: &stop };
        assert_eq!(std::io::copy(&mut s, &mut std::io::sink()).unwrap(), 100_000);
        assert_eq!(count.load(Relaxed), 100_000);
        stop.store(true, Relaxed);
        assert!(s.read(&mut [0; 8]).is_err());
    }
}
