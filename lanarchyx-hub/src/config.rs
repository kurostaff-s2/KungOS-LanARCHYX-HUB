//! The hub's settings: `/etc/lanarchyx-hub/config.toml`, root only (it holds the token).
//!
//! The token is the café's wake helper token from the portal (PCs page, "Hub and Turn on",
//! Add helper). The server sees the hub as that wake helper.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::Path;

pub const CONFIG_PATH: &str = "/etc/lanarchyx-hub/config.toml";
pub const DEFAULT_API_BASE: &str = "https://os.kurocadence.com";
/// Same place the Python helper keeps its hub key, so moving a café from the Python helper
/// to this service keeps the key and the PCs need no new one.
pub const HUB_KEY: &str = "/etc/kungos-hub/id_ed25519";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Config {
    pub api_base: String,
    pub token: String,
    #[serde(default = "default_newt")]
    pub newt_container: String,
    #[serde(default = "default_cache")]
    pub cache_container: String,
    #[serde(default = "default_cache_dir")]
    pub cache_dir: String,
    #[serde(default = "default_cache_log")]
    pub cache_log: String,
    #[serde(default = "default_hub_key")]
    pub hub_key: String,
    /// The cache storage's mount point; empty skips the mount check.
    #[serde(default = "default_cache_mount")]
    pub cache_mount: String,
    /// LanCache's DNS container, which the failsafe stops when the cache cannot serve.
    #[serde(default = "default_dns")]
    pub dns_container: String,
    #[serde(default = "default_true")]
    pub cache_failsafe: bool,
    /// LanCache's folder: docker-compose.yml and .env.
    #[serde(default = "default_setup_dir")]
    pub cache_setup_dir: String,
    /// Correct LanCache's addresses when this box's network changes.
    #[serde(default = "default_true")]
    pub cache_auto_address: bool,
}

fn default_newt() -> String {
    "newt".into()
}
fn default_cache() -> String {
    "lancache".into()
}
fn default_cache_dir() -> String {
    "/srv/lancache/cache".into()
}
fn default_cache_log() -> String {
    "/srv/lancache/logs/access.log".into()
}
fn default_hub_key() -> String {
    HUB_KEY.into()
}
fn default_cache_mount() -> String {
    "/srv/lancache".into()
}
fn default_dns() -> String {
    "lancache-dns".into()
}
fn default_setup_dir() -> String {
    "/opt/lancache".into()
}
fn default_true() -> bool {
    true
}

impl Config {
    pub fn new(api_base: &str, token: &str) -> Config {
        Config {
            api_base: api_base.trim().trim_end_matches('/').to_string(),
            token: token.trim().to_string(),
            newt_container: default_newt(),
            cache_container: default_cache(),
            cache_dir: default_cache_dir(),
            cache_log: default_cache_log(),
            hub_key: default_hub_key(),
            cache_mount: default_cache_mount(),
            dns_container: default_dns(),
            cache_failsafe: true,
            cache_setup_dir: default_setup_dir(),
            cache_auto_address: true,
        }
    }

    pub fn parse(text: &str) -> Result<Config, String> {
        let mut cfg: Config = toml::from_str(text).map_err(|e| format!("config: {e}"))?;
        cfg.api_base = cfg.api_base.trim().trim_end_matches('/').to_string();
        cfg.token = cfg.token.trim().to_string();
        cfg.check()?;
        Ok(cfg)
    }

    pub fn check(&self) -> Result<(), String> {
        if !self.api_base.starts_with("https://") && !self.api_base.starts_with("http://") {
            return Err(format!("api_base must start with https:// (got {:?})", self.api_base));
        }
        if !self.token.starts_with("wh_") || self.token.len() < 10 {
            return Err("token must be the wake helper token from the portal (starts with wh_)".into());
        }
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Config, String> {
        let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Config::parse(&text)
    }

    pub fn to_toml(&self) -> String {
        format!(
            "# lanarchyx-hub settings. Root only: the token signs this hub in to KungOS.\n\
             # If it leaks, remove the helper on the portal and add a new one.\n{}",
            toml::to_string(self).expect("config serialises")
        )
    }

    /// Write with mode 0600 in a 0700 directory, replacing any older file in one step.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let dir = path.parent().unwrap_or(Path::new("/"));
        fs::create_dir_all(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        let tmp = path.with_extension("toml.new");
        {
            use std::io::Write;
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)?;
            f.write_all(self.to_toml().as_bytes())?;
            f.sync_all()?;
        }
        fs::rename(&tmp, path)
    }
}

/// Server and token out of an installed Python wake helper (`API_BASE = '...'`,
/// `TOKEN = '...'`), so `install` can take a café over from it without retyping the token.
pub fn from_python_helper(text: &str) -> Option<Config> {
    let value = |name: &str| -> Option<String> {
        text.lines().find_map(|line| {
            let rest = line.trim().strip_prefix(name)?.trim_start().strip_prefix('=')?.trim();
            let q = rest.chars().next().filter(|c| *c == '\'' || *c == '"')?;
            let inner = &rest[1..];
            Some(inner[..inner.find(q)?].to_string())
        })
    };
    let cfg = Config::new(&value("API_BASE")?, &value("TOKEN")?);
    cfg.check().ok()?;
    Some(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_fills_defaults_and_trims() {
        let cfg = Config::parse("api_base = \"https://os.example.com/\"\ntoken = \" wh_abcdefghij \"\n").unwrap();
        assert_eq!(cfg.api_base, "https://os.example.com");
        assert_eq!(cfg.token, "wh_abcdefghij");
        assert_eq!(cfg.newt_container, "newt");
        assert_eq!(cfg.cache_dir, "/srv/lancache/cache");
        assert_eq!(cfg.cache_mount, "/srv/lancache");
        assert_eq!(cfg.dns_container, "lancache-dns");
        assert!(cfg.cache_failsafe);
        assert_eq!(cfg.cache_setup_dir, "/opt/lancache");
        assert!(cfg.cache_auto_address);
    }

    #[test]
    fn parse_refuses_a_token_that_is_not_a_helper_token() {
        let err = Config::parse("api_base = \"https://x\"\ntoken = \"st_abcdefghij\"\n").unwrap_err();
        assert!(err.contains("wh_"));
    }

    #[test]
    fn round_trips_through_toml() {
        let cfg = Config::new("https://os.example.com", "wh_abcdefghij");
        assert_eq!(Config::parse(&cfg.to_toml()).unwrap(), cfg);
    }

    #[test]
    fn reads_an_installed_python_helper() {
        let py = "API_BASE = 'https://os.kurocadence.com'\nTOKEN = 'wh_secret_123'\nVERSION = '1.1.0'\n";
        let cfg = from_python_helper(py).unwrap();
        assert_eq!(cfg.api_base, "https://os.kurocadence.com");
        assert_eq!(cfg.token, "wh_secret_123");
    }

    #[test]
    fn ignores_an_unfilled_python_template() {
        let py = "API_BASE = '__API_BASE__'\nTOKEN = '__TOKEN__'\n";
        assert!(from_python_helper(py).is_none());
    }
}
