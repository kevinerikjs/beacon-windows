//! Paired devices in %APPDATA%\Beacon\paired-devices.json. Each secret is sealed with DPAPI
//! for the signed-in Windows account, so the file is useless on another account or PC.

use beacon_host_core::PairingStore;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};

#[derive(Serialize, Deserialize, Clone)]
struct Entry {
    id: String,
    name: String,
    /// DPAPI blob, hex.
    sealed: String,
    /// Unix seconds of the last sign-in (or the pairing).
    #[serde(default)]
    last_seen: u64,
}

/// A paired device as Settings lists it.
pub struct Device {
    pub id: String,
    pub name: String,
    pub last_seen: u64,
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[derive(Serialize, Deserialize, Default)]
struct File {
    devices: Vec<Entry>,
}

pub struct DpapiStore {
    path: PathBuf,
    file: Mutex<File>,
}

impl DpapiStore {
    pub fn open(path: PathBuf) -> Self {
        let file = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(crate::logging::strip_bom(&b)).ok()).unwrap_or_default();
        Self { path, file: Mutex::new(file) }
    }

    fn save(&self, file: &File) {
        if let Ok(bytes) = serde_json::to_vec_pretty(file) {
            let tmp = self.path.with_extension("tmp");
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &self.path);
            }
        }
    }

    pub fn count(&self) -> usize {
        self.file.lock().unwrap().devices.len()
    }

    /// Paired devices for Settings, oldest first.
    pub fn device_list(&self) -> Vec<Device> {
        self.file.lock().unwrap().devices.iter().map(|e| Device { id: e.id.clone(), name: e.name.clone(), last_seen: e.last_seen }).collect()
    }

    /// Records a sign-in.
    pub fn touch(&self, id: &str) {
        let mut f = self.file.lock().unwrap();
        if let Some(e) = f.devices.iter_mut().find(|e| e.id == id) {
            e.last_seen = now();
            self.save(&f);
        }
    }

    pub fn forget(&self, id: &str) {
        let mut f = self.file.lock().unwrap();
        f.devices.retain(|e| e.id != id);
        self.save(&f);
    }

    pub fn forget_all(&self) {
        let mut f = self.file.lock().unwrap();
        f.devices.clear();
        self.save(&f);
    }
}

fn blob_to_vec(blob: &CRYPT_INTEGER_BLOB) -> Vec<u8> {
    let v = unsafe { std::slice::from_raw_parts(blob.pbData, blob.cbData as usize).to_vec() };
    unsafe {
        let _ = LocalFree(Some(HLOCAL(blob.pbData as _)));
    }
    v
}

pub(crate) fn protect(data: &[u8]) -> Option<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe { CryptProtectData(&input, PCWSTR::null(), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()? };
    Some(blob_to_vec(&out))
}

pub(crate) fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe { CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()? };
    Some(blob_to_vec(&out))
}

impl PairingStore for DpapiStore {
    fn secret(&self, device_id: &str) -> Option<[u8; 32]> {
        let f = self.file.lock().unwrap();
        let e = f.devices.iter().find(|e| e.id == device_id)?;
        let plain = unprotect(&hex::decode(&e.sealed).ok()?)?;
        plain.try_into().ok()
    }

    fn store(&self, device_id: &str, device_name: &str, secret: [u8; 32]) {
        let Some(sealed) = protect(&secret) else {
            log::error!("DPAPI could not seal the pairing secret");
            return;
        };
        let mut f = self.file.lock().unwrap();
        f.devices.retain(|e| e.id != device_id);
        f.devices.push(Entry { id: device_id.into(), name: device_name.into(), sealed: hex::encode(sealed), last_seen: now() });
        self.save(&f);
        log::info!("paired {device_name}");
    }
}
