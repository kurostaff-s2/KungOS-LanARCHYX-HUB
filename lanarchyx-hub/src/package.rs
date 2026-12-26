//! The signed update package (`.hubpkg`): both programs in one file.
//!
//! `LHUBPKG1` | Ed25519 signature (64) | payload; the signature is over `CONTEXT` + payload.
//! Payload: manifest length (4, big endian) | manifest (JSON) | the files, one after the other.
//! Made by `packaging/release.py`. KungOS checks the same things (`domains/shared/hub_package.py`)
//! before it keeps one; this check is the one that counts for this machine.

use ring::digest;
use ring::signature::{UnparsedPublicKey, ED25519};
use serde::Deserialize;

const MAGIC: &[u8] = b"LHUBPKG1";
const CONTEXT: &[u8] = b"KungOS cafe hub package v1\0";
pub const FILES: [&str; 2] = ["lanarchyx-hub", "lanarchyx-panel"];

/// The public half of the key `packaging/release.py` signs with.
pub const PUBLIC_KEY: [u8; 32] = [
    0xfd, 0x2b, 0xba, 0x84, 0xd2, 0x4b, 0x9d, 0x0e, 0x19, 0xf1, 0x12, 0xa7, 0x77, 0x47, 0x91, 0x6d,
    0x47, 0x5b, 0x80, 0xb2, 0x27, 0xf0, 0xc4, 0xcc, 0xa8, 0xd6, 0x73, 0x3e, 0xb0, 0xce, 0x81, 0x9a,
];

#[derive(Deserialize)]
struct Manifest {
    app: String,
    version: String,
    files: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    name: String,
    size: usize,
    sha256: String,
}

#[derive(Debug)]
pub struct Package<'a> {
    pub version: String,
    /// In the order of `FILES`.
    pub files: Vec<(&'static str, &'a [u8])>,
}

pub fn sha256_hex(data: &[u8]) -> String {
    digest::digest(&digest::SHA256, data).as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// `1.2.3` as numbers; anything else is no version.
pub fn version_key(v: &str) -> Option<[u32; 3]> {
    let mut parts = v.split('.').map(|p| p.parse::<u32>().ok());
    let key = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(key)
}

pub fn open<'a>(data: &'a [u8], public_key: &[u8]) -> Result<Package<'a>, String> {
    let rest = data.strip_prefix(MAGIC).filter(|r| r.len() > 68).ok_or("not a café hub package")?;
    let (signature, payload) = rest.split_at(64);
    let signed = [CONTEXT, payload].concat();
    UnparsedPublicKey::new(&ED25519, public_key)
        .verify(&signed, signature)
        .map_err(|_| "the package is not signed with the café hub key")?;
    let (size, body) = payload.split_at(4);
    let size = u32::from_be_bytes(size.try_into().unwrap()) as usize;
    let manifest = body.get(..size).ok_or("the package is cut off")?;
    let m: Manifest = serde_json::from_slice(manifest).map_err(|e| format!("the package's contents list: {e}"))?;
    if m.app != "cafe-hub" || !m.files.iter().map(|f| f.name.as_str()).eq(FILES) {
        return Err("the package is for something else".into());
    }
    version_key(&m.version).ok_or("the package has no proper version")?;
    let mut left = &body[size..];
    let mut files = Vec::new();
    for (name, f) in FILES.into_iter().zip(&m.files) {
        if f.size > left.len() {
            return Err("the package is cut off".into());
        }
        let (file, after) = left.split_at(f.size);
        if sha256_hex(file) != f.sha256 {
            return Err(format!("{name} in the package is damaged"));
        }
        files.push((name, file));
        left = after;
    }
    if !left.is_empty() {
        return Err("the package has something extra in it".into());
    }
    Ok(Package { version: m.version, files })
}

/// `lanarchyx-hub check-package FILE`: what `packaging/release.py` runs on what it made.
pub fn check_file(path: &str) -> Result<(), String> {
    let data = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let p = open(&data, &PUBLIC_KEY)?;
    println!("{path}: version {}, signed by us, {} files", p.version, p.files.len());
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    pub fn key() -> Ed25519KeyPair {
        Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap()
    }

    pub fn make(version: &str, hub: &[u8], panel: &[u8]) -> Vec<u8> {
        let files = [hub, panel];
        let list: Vec<_> = FILES.iter().zip(files)
            .map(|(n, f)| serde_json::json!({"name": n, "size": f.len(), "sha256": sha256_hex(f)}))
            .collect();
        let manifest = serde_json::json!({"app": "cafe-hub", "version": version, "files": list}).to_string();
        let payload = [&(manifest.len() as u32).to_be_bytes()[..], manifest.as_bytes(), hub, panel].concat();
        let signature = key().sign(&[CONTEXT, &payload].concat());
        [MAGIC, signature.as_ref(), &payload].concat()
    }

    #[test]
    fn opens_ours_and_refuses_the_rest() {
        let public = key().public_key().as_ref().to_vec();
        let good = make("0.7.0", b"hub", b"panel");
        let p = open(&good, &public).unwrap();
        assert_eq!((p.version.as_str(), p.files[0], p.files[1].1), ("0.7.0", ("lanarchyx-hub", &b"hub"[..]), &b"panel"[..]));
        // one changed byte, another key, cut off, something else
        for at in [10, 80, good.len() - 1] {
            let mut bad = good.clone();
            bad[at] ^= 1;
            assert!(open(&bad, &public).is_err(), "byte {at}");
        }
        assert!(open(&good, &PUBLIC_KEY).is_err());
        assert!(open(&good[..good.len() - 1], &public).is_err());
        assert!(open(b"LHUBPKG1", &public).is_err());
        assert!(open(b"", &public).is_err());
        assert!(open(&make("seven", b"hub", b"panel"), &public).is_err());
    }

    #[test]
    fn versions_are_three_numbers_in_order() {
        assert!(version_key("0.10.0") > version_key("0.9.9"));
        for bad in ["", "1.2", "1.2.3.4", "1.2.x", "v1.2.3"] {
            assert_eq!(version_key(bad), None, "{bad}");
        }
    }
}
