//! The user's other devices that run `ano web`, where sessions can work too:
//! each with its address and the token it asks for.
//!
//! They are state written by ano, not settings: a token is a secret that
//! does not belong in a config file shared as dotfiles, and a device added
//! on the page is used at once, without a restart.

use crate::infrastructure::fs::{atomic_write, lock_in, private, user_directory};
use anyhow::{bail, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{io::ErrorKind, path::PathBuf};

const FILE: &str = "devices.json";
const LOCK_FILE: &str = "devices.lock";
/// Where `ano web` listens unless told otherwise.
const DEFAULT_PORT: u16 = 8787;
const MAX_NAME_CHARS: usize = 60;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub address: Address,
    /// The settings of both are kept the same.
    #[serde(default = "yes")]
    pub share: bool,
}

fn yes() -> bool {
    true
}

/// Where the device's `ano web` is reached.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Address {
    /// Without a query and a slash at the end.
    pub url: String,
    /// `None` for one that asks for none (`--no-auth`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

/// Not the token, which would end up in logs.
impl std::fmt::Debug for Address {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Address")
            .field("url", &self.url)
            .field("token", &self.token.as_ref().map(|_| "..."))
            .finish()
    }
}

impl std::fmt::Debug for Device {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Device")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("address", &self.address)
            .field("share", &self.share)
            .finish()
    }
}

impl Address {
    /// From what `ano web` prints for other machines
    /// (`http://host:8787/?token=...`), or just a host.
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        if text.is_empty() {
            bail!("ano web が表示した URL を入力してください");
        }
        let named_scheme = text.contains("://");
        let full = if named_scheme {
            text.to_string()
        } else {
            format!("http://{text}")
        };
        let mut url = reqwest::Url::parse(&full)
            .with_context(|| format!("「{text}」は URL ではありません"))?;
        if !matches!(url.scheme(), "http" | "https") {
            bail!("http:// か https:// の URL を入力してください");
        }
        if !url.username().is_empty() || url.password().is_some() {
            bail!("ユーザー名やパスワードの入った URL は使えません");
        }
        // `url` says nothing of a port that is the scheme's own. Colons in
        // brackets are of an IPv6 address.
        let host = text.split(['/', '?', '#']).next().unwrap_or_default();
        let after = host.rsplit(']').next().unwrap_or_default();
        let names_port = after.rsplit_once(':').is_some_and(|(_, p)| !p.is_empty());
        if !named_scheme && !names_port {
            url.set_port(Some(DEFAULT_PORT)).ok();
        }
        let token = url
            .query_pairs()
            .find(|(name, value)| name == "token" && !value.is_empty())
            .map(|(_, value)| value.into_owned());
        url.set_query(None);
        url.set_fragment(None);
        Ok(Self {
            url: url.as_str().trim_end_matches('/').to_string(),
            token,
        })
    }

    /// The host, to name a device that says nothing about itself.
    pub fn host(&self) -> String {
        reqwest::Url::parse(&self.url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .unwrap_or_else(|| self.url.clone())
    }
}

/// `name` as a device can be called, or `None` when it says nothing.
pub fn clean_name(name: &str) -> Option<String> {
    let name: String = name
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(MAX_NAME_CHARS)
        .collect();
    (!name.is_empty()).then_some(name)
}

/// The devices of each user, in one file that only the user may read.
#[derive(Debug, Clone)]
pub struct DeviceStore {
    root: Option<PathBuf>,
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    devices: Vec<Device>,
}

impl DeviceStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: Some(root.into()),
        }
    }

    /// `devices` in the OS data directory.
    pub fn default_location() -> Self {
        Self {
            root: directories::ProjectDirs::from("", "", "ano")
                .map(|dirs| dirs.data_dir().join("devices")),
        }
    }

    fn folder(&self, user: &str) -> Result<PathBuf> {
        let root = self
            .root
            .as_ref()
            .context("cannot locate the registered devices: the home directory is unknown")?;
        user_directory(root, user)
    }

    /// The devices of `user`, in the order they were added.
    pub fn list(&self, user: &str) -> Result<Vec<Device>> {
        let path = self.folder(user)?.join(FILE);
        match std::fs::read(&path) {
            Ok(bytes) => Ok(serde_json::from_slice::<Saved>(&bytes)
                .with_context(|| format!("invalid file {}", path.display()))?
                .devices),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error).with_context(|| format!("failed to read {}", path.display())),
        }
    }

    pub fn get(&self, user: &str, id: &str) -> Result<Option<Device>> {
        Ok(self.list(user)?.into_iter().find(|device| device.id == id))
    }

    /// Change the devices of `user` with `change`, and keep the result.
    fn update<T>(
        &self,
        user: &str,
        change: impl FnOnce(&mut Vec<Device>) -> Result<T>,
    ) -> Result<T> {
        let folder = self.folder(user)?;
        let _lock = lock_in(&folder, LOCK_FILE)?;
        let mut devices = self.list(user)?;
        let result = change(&mut devices)?;
        let bytes = serde_json::to_vec_pretty(&Saved { devices })?;
        atomic_write(&folder.join(FILE), &bytes, private())?;
        Ok(result)
    }

    /// Keep the device at `address` as `name`. One already kept with that
    /// URL gets the new token instead, and the name when `renamed`.
    pub fn add(&self, user: &str, name: String, renamed: bool, address: Address) -> Result<Device> {
        self.update(user, |devices| {
            if let Some(known) = devices
                .iter_mut()
                .find(|device| device.address.url == address.url)
            {
                known.address = address;
                if renamed {
                    known.name = name;
                }
                return Ok(known.clone());
            }
            let device = Device {
                id: uuid::Uuid::new_v4().simple().to_string(),
                name,
                address,
                share: true,
            };
            devices.push(device.clone());
            Ok(device)
        })
    }

    /// Give the device `id` another name or address, or have it share the
    /// settings or not; `None` without it.
    pub fn change(
        &self,
        user: &str,
        id: &str,
        name: Option<String>,
        address: Option<Address>,
        share: Option<bool>,
    ) -> Result<Option<Device>> {
        self.update(user, |devices| {
            if let Some(address) = &address {
                if devices
                    .iter()
                    .any(|device| device.id != id && device.address.url == address.url)
                {
                    bail!("{} は別のデバイスとして登録されています", address.url);
                }
            }
            let Some(device) = devices.iter_mut().find(|device| device.id == id) else {
                return Ok(None);
            };
            if let Some(name) = name {
                device.name = name;
            }
            if let Some(address) = address {
                device.address = address;
            }
            if let Some(share) = share {
                device.share = share;
            }
            Ok(Some(device.clone()))
        })
    }

    /// Forget the device `id`. Returns whether there was one.
    pub fn remove(&self, user: &str, id: &str) -> Result<bool> {
        self.update(user, |devices| {
            let before = devices.len();
            devices.retain(|device| device.id != id);
            let removed = devices.len() != before;
            if removed {
                std::fs::remove_file(self.agreed_path(user, id)?).ok();
            }
            Ok(removed)
        })
    }

    /// `id` is one of a registered device, so a plain name.
    fn agreed_path(&self, user: &str, id: &str) -> Result<PathBuf> {
        Ok(self.folder(user)?.join(format!("shared-{id}.json")))
    }

    /// What the settings were when this device last agreed on them with the
    /// device `id` at `url`; `None` when it never did.
    pub fn agreed<T: DeserializeOwned>(
        &self,
        user: &str,
        id: &str,
        url: &str,
    ) -> Result<Option<T>> {
        let bytes = match std::fs::read(self.agreed_path(user, id)?) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("failed to read the shared settings"),
        };
        // One that cannot be read is as if there were none: then the two are
        // compared anew.
        let kept: Option<(String, T)> = serde_json::from_slice(&bytes).ok();
        Ok(kept.filter(|(at, _)| at == url).map(|(_, agreed)| agreed))
    }

    pub fn agree<T: Serialize>(&self, user: &str, id: &str, url: &str, agreed: &T) -> Result<()> {
        let bytes = serde_json::to_vec(&(url, agreed))?;
        atomic_write(&self.agreed_path(user, id)?, &bytes, private())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_read_from_what_ano_web_prints() {
        let parse = |text: &str| {
            let address = Address::parse(text).unwrap();
            (address.url, address.token)
        };
        assert_eq!(
            parse(" http://192.168.1.5:8787/?token=abc \n"),
            ("http://192.168.1.5:8787".into(), Some("abc".into()))
        );
        assert_eq!(parse("mac.local"), ("http://mac.local:8787".into(), None));
        assert_eq!(parse("mac.local:80").0, "http://mac.local");
        assert_eq!(parse("[fe80::1]").0, "http://[fe80::1]:8787");
        assert_eq!(
            parse("mac.local:9000/?token=t"),
            ("http://mac.local:9000".into(), Some("t".into()))
        );
        // Behind a proxy that ends TLS, maybe under a path.
        assert_eq!(
            parse("https://example.com/ano/?token="),
            ("https://example.com/ano".into(), None)
        );
        for wrong in ["", "ftp://host/", "http://user:pass@host/", "http://"] {
            assert!(Address::parse(wrong).is_err(), "{wrong}");
        }
        let shown = format!("{:?}", Address::parse("h:1/?token=secret").unwrap());
        assert!(!shown.contains("secret"), "{shown}");
    }

    #[test]
    fn devices_are_kept_for_each_user_and_only_the_user_reads_them() {
        let root = tempfile::tempdir().unwrap();
        let store = DeviceStore::new(root.path().join("devices"));
        let address = |text: &str| Address::parse(text).unwrap();
        assert!(store.list("a").unwrap().is_empty());
        let mac = store
            .add("a", "Mac".into(), false, address("mac:1/?token=x"))
            .unwrap();
        store.add("a", "PC".into(), false, address("pc:1")).unwrap();
        // The same place again: its token changed.
        let again = store
            .add("a", "Other".into(), false, address("mac:1/?token=y"))
            .unwrap();
        assert_eq!(
            (again.id.as_str(), again.name.as_str()),
            (mac.id.as_str(), "Mac")
        );
        assert_eq!(again.address.token.as_deref(), Some("y"));
        assert_eq!(store.list("a").unwrap().len(), 2);
        assert!(store.list("b").unwrap().is_empty());

        let renamed = store
            .change("a", &mac.id, Some("Studio".into()), None, None)
            .unwrap()
            .unwrap();
        assert_eq!(renamed.address, again.address);
        assert!(store
            .change("a", &mac.id, None, Some(address("pc:1")), None)
            .is_err());
        assert!(store
            .change("a", "missing", None, None, None)
            .unwrap()
            .is_none());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file = std::fs::metadata(root.path().join("devices/a/devices.json")).unwrap();
            assert_eq!(file.permissions().mode() & 0o777, 0o600);
        }
        assert!(store.remove("a", &mac.id).unwrap());
        assert!(!store.remove("a", &mac.id).unwrap());
        assert_eq!(store.list("a").unwrap()[0].name, "PC");
    }
}
