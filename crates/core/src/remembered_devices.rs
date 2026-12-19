//! Plugins the person approved once, remembered across broker restarts.
//!
//! Only a SHA-256 digest of each device token is stored, so reading this file does not let
//! anyone connect. A plugin is recognised only by the provider it was approved for, and an entry
//! that goes unused for `UNUSED_TTL` is forgotten.
use semwright_types::{DeviceToken, Error, Result, unique_id};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const VERSION: u32 = 1;
const MAX_DEVICES: usize = 32;
pub(crate) const UNUSED_TTL: Duration = Duration::from_secs(180 * 24 * 60 * 60);

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Device {
    provider: String,
    client: String,
    detail: String,
    token_sha256: String,
    approved_unix: u64,
    last_used_unix: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Store {
    version: u32,
    devices: Vec<Device>,
}

pub(crate) struct RememberedDevices {
    path: PathBuf,
    devices: Vec<Device>,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

fn digest(token: &DeviceToken) -> String {
    hex::encode(Sha256::digest(token.expose().as_bytes()))
}

/// Compare without stopping at the first differing byte.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |difference, (x, y)| difference | (x ^ y))
            == 0
}

/// 64 lowercase hex characters from two version-4 UUIDs: 244 random bits.
pub(crate) fn new_token() -> Result<DeviceToken> {
    DeviceToken::new(format!("{}{}", unique_id(), unique_id()))
}

impl RememberedDevices {
    /// A missing or unreadable file starts empty: the worst outcome is one more question.
    pub fn open(path: &Path) -> Self {
        let devices = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Store>(&bytes).ok())
            .filter(|store| store.version == VERSION)
            .map(|store| store.devices)
            .unwrap_or_default();
        let mut remembered = Self {
            path: path.to_owned(),
            devices,
        };
        remembered.prune(now_unix());
        remembered
    }

    fn prune(&mut self, now: u64) {
        self.devices
            .retain(|device| now.saturating_sub(device.last_used_unix) < UNUSED_TTL.as_secs());
    }

    /// True when `token` was issued for `provider`; refreshes its last use.
    pub fn recognise(&mut self, provider: &str, token: &DeviceToken) -> bool {
        let now = now_unix();
        self.prune(now);
        let wanted = digest(token);
        let Some(device) = self
            .devices
            .iter_mut()
            .find(|device| device.provider == provider && same(&device.token_sha256, &wanted))
        else {
            return false;
        };
        device.last_used_unix = now;
        // Recognition does not depend on recording the time of use.
        let _ = self.save();
        true
    }

    /// The plugin holding `token` disconnected on purpose: it must ask again next time.
    pub fn forget(&mut self, provider: &str, token: &DeviceToken) -> Result<()> {
        let wanted = digest(token);
        let before = self.devices.len();
        self.devices
            .retain(|device| !(device.provider == provider && same(&device.token_sha256, &wanted)));
        if self.devices.len() == before {
            return Ok(());
        }
        self.save()
    }

    /// Remember a newly approved plugin, forgetting the least recently used one when full.
    pub fn remember(
        &mut self,
        provider: &str,
        client: &str,
        detail: &str,
        token: &DeviceToken,
    ) -> Result<()> {
        let now = now_unix();
        self.prune(now);
        if self.devices.len() >= MAX_DEVICES
            && let Some(oldest) = self
                .devices
                .iter()
                .enumerate()
                .min_by_key(|(_, device)| device.last_used_unix)
                .map(|(index, _)| index)
        {
            self.devices.remove(oldest);
        }
        self.devices.push(Device {
            provider: provider.to_owned(),
            client: client.chars().take(64).collect(),
            detail: detail.chars().take(256).collect(),
            token_sha256: digest(token),
            approved_unix: now,
            last_used_unix: now,
        });
        self.save()
    }

    /// Write a temporary file next to the store, then rename it over, so a crash never leaves
    /// a half-written store.
    fn save(&self) -> Result<()> {
        let store = Store {
            version: VERSION,
            devices: self.devices.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&store)?;
        let parent = self
            .path
            .parent()
            .ok_or_else(|| Error::invalid("Remembered device store has no directory"))?;
        let temporary = parent.join(format!(".remembered-devices-{}.tmp", unique_id()));
        std::fs::write(&temporary, bytes)?;
        std::fs::rename(&temporary, &self.path).inspect_err(|_| {
            let _ = std::fs::remove_file(&temporary);
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remembered_plugin_is_recognised_after_a_restart_only_for_its_provider() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("remembered-devices.json");
        let token = new_token().unwrap();
        RememberedDevices::open(&path)
            .remember("driver:figma", "Figma plugin", "Brand kit", &token)
            .unwrap();
        let stored = std::fs::read_to_string(&path).unwrap();
        assert!(!stored.contains(token.expose()), "only a digest is stored");

        let mut restarted = RememberedDevices::open(&path);
        assert!(restarted.recognise("driver:figma", &token));
        assert!(!restarted.recognise("driver:blender", &token));
        assert!(!restarted.recognise("driver:figma", &new_token().unwrap()));
        restarted.forget("driver:figma", &token).unwrap();
        assert!(!RememberedDevices::open(&path).recognise("driver:figma", &token));
    }

    #[test]
    fn unused_entries_expire_and_the_store_stays_bounded() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("remembered-devices.json");
        let mut devices = RememberedDevices::open(&path);
        let old = new_token().unwrap();
        devices
            .remember("driver:figma", "Figma plugin", "", &old)
            .unwrap();
        devices.devices[0].last_used_unix = now_unix() - UNUSED_TTL.as_secs() - 1;
        assert!(!devices.recognise("driver:figma", &old));
        for _ in 0..MAX_DEVICES + 3 {
            devices
                .remember("driver:figma", "Figma plugin", "", &new_token().unwrap())
                .unwrap();
        }
        assert_eq!(devices.devices.len(), MAX_DEVICES);
    }

    #[test]
    fn a_damaged_store_starts_empty() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("remembered-devices.json");
        std::fs::write(&path, b"{not json").unwrap();
        assert!(RememberedDevices::open(&path).devices.is_empty());
    }
}
