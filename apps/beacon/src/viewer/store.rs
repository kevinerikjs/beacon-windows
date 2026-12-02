//! Computers this PC can view (BEAM-155), in %APPDATA%\Beacon\viewer-pairings.json, apart
//! from the devices that may view this PC (paired-devices.json). The viewer has its own device
//! id, made once. Each secret is sealed with DPAPI for the signed-in Windows account.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Serialize, Deserialize, Clone)]
struct Entry {
    /// The computer's name as it introduced itself (pair_success / auth_success deviceName).
    name: String,
    /// Addresses it was reached at, most recent first.
    #[serde(default)]
    addresses: Vec<String>,
    /// DPAPI blob, hex.
    sealed: String,
    #[serde(default)]
    last_seen: u64,
    /// "windows", or None for a Mac.
    #[serde(default)]
    platform: Option<String>,
    /// Its Beam Anywhere id (auth_success `anywhereHost`), to name it in the purchase list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    anywhere_host: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
struct File {
    device_id: String,
    hosts: Vec<Entry>,
}

/// A paired computer, for the Connect window.
#[derive(Clone, Debug)]
pub struct Paired {
    pub name: String,
    pub address: Option<String>,
    pub last_seen: u64,
    pub platform: Option<String>,
}

pub struct ViewerStore {
    path: PathBuf,
    file: Mutex<File>,
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn new_device_id() -> String {
    let mut b = [0u8; 16];
    let _ = getrandom::fill(&mut b);
    b[6] = (b[6] & 0x0F) | 0x40;
    b[8] = (b[8] & 0x3F) | 0x80;
    let h = hex::encode_upper(b);
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

impl ViewerStore {
    pub fn open() -> Self {
        let path = crate::logging::data_dir().join("viewer-pairings.json");
        let mut file: File = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(crate::logging::strip_bom(&b)).ok()).unwrap_or_default();
        let fresh = file.device_id.is_empty();
        if fresh {
            file.device_id = new_device_id();
        }
        let store = Self { path, file: Mutex::new(file) };
        if fresh {
            store.save(&store.file.lock().unwrap());
        }
        store
    }

    fn save(&self, file: &File) {
        if let Ok(bytes) = serde_json::to_vec_pretty(file) {
            let tmp = self.path.with_extension("tmp");
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &self.path);
            }
        }
    }

    /// This PC's id as a viewer (never the host's own identity).
    pub fn device_id(&self) -> String {
        self.file.lock().unwrap().device_id.clone()
    }

    /// The paired computer for a name (Bonjour, the paired list) or an address, and its secret.
    pub fn find(&self, name: Option<&str>, address: &str) -> Option<(String, [u8; 32])> {
        let f = self.file.lock().unwrap();
        let addr = normalise(address);
        let e = name
            .and_then(|n| f.hosts.iter().find(|e| e.name.eq_ignore_ascii_case(n)))
            .or_else(|| f.hosts.iter().find(|e| e.addresses.iter().any(|a| normalise(a) == addr)))?;
        let plain = crate::store::unprotect(&hex::decode(&e.sealed).ok()?)?;
        Some((e.name.clone(), plain.try_into().ok()?))
    }

    pub fn store(&self, name: &str, address: &str, platform: Option<&str>, secret: [u8; 32]) {
        let Some(sealed) = crate::store::protect(&secret) else {
            log::error!("DPAPI could not seal the viewer pairing");
            return;
        };
        let mut f = self.file.lock().unwrap();
        f.hosts.retain(|e| !e.name.eq_ignore_ascii_case(name));
        f.hosts.push(Entry { name: name.into(), addresses: vec![address.into()], sealed: hex::encode(sealed), last_seen: now(), platform: platform.map(str::to_string), anywhere_host: None });
        self.save(&f);
    }

    /// Records a sign-in at `address` (None: through Beam Anywhere, which has no address to keep).
    pub fn touch(&self, name: &str, address: Option<&str>, platform: Option<&str>, anywhere_host: Option<&str>) {
        let mut f = self.file.lock().unwrap();
        if let Some(e) = f.hosts.iter_mut().find(|e| e.name.eq_ignore_ascii_case(name)) {
            if let Some(address) = address {
                e.addresses.retain(|a| normalise(a) != normalise(address));
                e.addresses.insert(0, address.into());
                e.addresses.truncate(6);
            }
            e.last_seen = now();
            e.platform = platform.map(str::to_string);
            if anywhere_host.is_some() {
                e.anywhere_host = anywhere_host.map(str::to_string);
            }
            self.save(&f);
        }
    }

    /// The Beam Anywhere id a paired computer told us (auth_success `anywhereHost`).
    pub fn anywhere_host(&self, name: &str) -> Option<String> {
        let f = self.file.lock().unwrap();
        f.hosts.iter().find(|e| e.name.eq_ignore_ascii_case(name)).and_then(|e| e.anywhere_host.clone()).filter(|h| !h.is_empty())
    }

    /// The name of the paired computer with this Beam Anywhere id.
    pub fn name_for_anywhere_host(&self, id: &str) -> Option<String> {
        let f = self.file.lock().unwrap();
        f.hosts.iter().find(|e| e.anywhere_host.as_deref() == Some(id)).map(|e| e.name.clone())
    }

    pub fn rename(&self, old: &str, new: &str) {
        let mut f = self.file.lock().unwrap();
        if let Some(e) = f.hosts.iter_mut().find(|e| e.name.eq_ignore_ascii_case(old)) {
            e.name = new.into();
            self.save(&f);
        }
    }

    pub fn forget(&self, name: &str) {
        let mut f = self.file.lock().unwrap();
        f.hosts.retain(|e| !e.name.eq_ignore_ascii_case(name));
        self.save(&f);
    }

    pub fn list(&self) -> Vec<Paired> {
        let f = self.file.lock().unwrap();
        let mut v: Vec<Paired> = f
            .hosts
            .iter()
            .map(|e| Paired { name: e.name.clone(), address: e.addresses.first().cloned(), last_seen: e.last_seen, platform: e.platform.clone() })
            .collect();
        v.sort_by(|a, b| b.last_seen.cmp(&a.last_seen));
        v
    }
}

/// `host` and `host:7979` are the same place.
fn normalise(a: &str) -> String {
    let a = a.trim().to_lowercase();
    a.strip_suffix(":7979").map(str::to_string).unwrap_or(a)
}
