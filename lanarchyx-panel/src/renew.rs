//! The counter window after an update of the hub: the file it was started from is another one now, so it
//! starts that in its own place. The service cannot do this: the window belongs to the counter's desktop.
//!
//! In a thread of its own: the desktop does not draw a window that is behind another one, so anything done
//! while drawing waits until someone brings it to the front (seen with 0.6.1).

use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use lanarchyx_common::status::Status;

pub struct OwnFile {
    path: PathBuf,
    id: (u64, u64),
}

fn id(path: &PathBuf) -> Option<(u64, u64)> {
    std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

impl OwnFile {
    pub fn now() -> Option<OwnFile> {
        let path = std::env::current_exe().ok()?;
        Some(OwnFile { id: id(&path)?, path })
    }

    fn replaced(&self) -> bool {
        id(&self.path).is_some_and(|now| now != self.id)
    }

    /// Only once the new hub service runs: an update that fails puts the old window back.
    fn due(&self, status: &Path, busy: &AtomicBool) -> bool {
        !busy.load(Ordering::Relaxed)
            && self.replaced()
            && Status::load(status).is_ok_and(|s| s.version != env!("CARGO_PKG_VERSION"))
    }

    pub fn watch(self, status: PathBuf, busy: Arc<AtomicBool>) {
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(5));
            if self.due(&status, &busy) {
                // Does not come back when it works.
                let e = Command::new(&self.path).args(std::env::args_os().skip(1)).exec();
                eprintln!("lanarchyx-panel: could not open again: {e}");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sees_its_file_being_replaced_but_not_removed() {
        let path = std::env::temp_dir().join(format!("panel-renew-{}", std::process::id()));
        std::fs::write(&path, "old").unwrap();
        let own = OwnFile { id: id(&path).unwrap(), path: path.clone() };
        assert!(!own.replaced());
        let new = path.with_extension("new");
        std::fs::write(&new, "new").unwrap();
        std::fs::rename(&new, &path).unwrap();
        assert!(own.replaced());

        let status = path.with_extension("json");
        let hub = |v: &str| Status { version: v.into(), ..Default::default() }.save_to(&status).unwrap();
        let busy = AtomicBool::new(false);
        assert!(!own.due(&status, &busy), "the hub is not running");
        hub(env!("CARGO_PKG_VERSION"));
        assert!(!own.due(&status, &busy), "the hub is still this version");
        hub("99.0.0");
        assert!(own.due(&status, &busy));
        busy.store(true, Ordering::Relaxed);
        assert!(!own.due(&status, &busy), "someone is typing a PIN");
        busy.store(false, Ordering::Relaxed);
        std::fs::remove_file(&status).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(!own.replaced());
    }
}
