//! The counter window after an update of the hub: the file it was started from is another one now, so it
//! starts that in its own place. The service cannot do this: the window belongs to the counter's desktop.

use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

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

    /// Does not come back when it works. `hub` is the version of the running service.
    pub fn renew_if_replaced(&self, hub: &str) {
        if hub != env!("CARGO_PKG_VERSION") && self.replaced() {
            let e = Command::new(&self.path).args(std::env::args_os().skip(1)).exec();
            eprintln!("lanarchyx-panel: could not open again: {e}");
        }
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
        std::fs::remove_file(&path).unwrap();
        assert!(!own.replaced());
    }
}
