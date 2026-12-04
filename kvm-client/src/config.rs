//! Client settings, stored as JSON in `%APPDATA%\kvm\client.json`
//! (`~/.config/kvm/client.json` elsewhere); the password goes in the system
//! keyring instead.

use crate::secret;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::PathBuf;

/// Keyring user name for the client's password.
const WHO: &str = "client";

/// Which server to connect to.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub enum Choice {
    /// The first one found on the LAN.
    Auto,
    /// The one advertised under `Config::pinned`.
    Pinned,
    /// The address in `Config::server`.
    Manual,
}

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
pub struct Config {
    /// "ip:port" of the server, for Choice::Manual. Only an IP literal is
    /// accepted, so no DNS lookup can leave the LAN.
    pub server: String,
    /// The mDNS name of the server, for Choice::Pinned.
    pub pinned: String,
    /// None in files from older versions, which only had `server`.
    choice: Option<Choice>,
    /// Must match the server's password.
    /// Kept in the system keyring, never written to the settings file.
    #[serde(skip)]
    pub password: String,
    /// Where older versions stored the password in plain text; moved to the
    /// keyring on load.
    #[serde(rename = "password", skip_serializing)]
    plaintext: String,
}

impl Config {
    /// The settings, and why the password couldn't be read from the keyring
    /// if it couldn't (the rest still comes from the file; the password is
    /// then empty and must not be saved over the real one).
    pub fn load() -> (Self, Option<String>) {
        let mut cfg: Self = std::fs::read_to_string(path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        match secret::load(WHO) {
            Ok(password) => cfg.password = password,
            Err(e) => return (cfg, Some(e)),
        }
        if !cfg.plaintext.is_empty() {
            // An older version kept the password in the file: move it.
            if cfg.password.is_empty() {
                cfg.password = cfg.plaintext.clone();
            }
            match cfg.save() {
                Ok(()) => cfg.plaintext.clear(),
                Err(e) => crate::app::warn(format!(
                    "could not move the password out of the settings file: {e}"
                )),
            }
        }
        (cfg, None)
    }

    /// Writes the password to the keyring, then everything else to the file.
    pub fn save(&self) -> Result<(), String> {
        secret::store(WHO, &self.password)?;
        let path = path();
        let json = serde_json::to_string_pretty(self).expect("serialize config");
        std::fs::create_dir_all(path.parent().expect("config dir"))
            .and_then(|()| std::fs::write(path, json))
            .map_err(|e| e.to_string())
    }

    pub fn choice(&self) -> Choice {
        self.choice.unwrap_or(if self.server.trim().is_empty() {
            Choice::Auto
        } else {
            Choice::Manual
        })
    }

    pub fn set_choice(&mut self, choice: Choice) {
        self.choice = Some(choice);
    }

    /// The configured server address, if any; errors if it's not a LAN IP.
    pub fn server_addr(&self) -> Result<Option<SocketAddr>, String> {
        let s = self.server.trim();
        if s.is_empty() {
            return Ok(None);
        }
        let addr: SocketAddr = s
            .parse()
            .map_err(|_| format!("{s:?} is not an ip:port address"))?;
        if !crate::proto::is_lan(addr.ip()) {
            return Err(format!("{} is not a private LAN address", addr.ip()));
        }
        Ok(Some(addr))
    }
}

fn path() -> PathBuf {
    let var = |name| std::env::var_os(name).filter(|v| !v.is_empty());
    let base = var("APPDATA")
        .or_else(|| var("XDG_CONFIG_HOME"))
        .map(PathBuf::from)
        .or_else(|| var("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("kvm").join("client.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_never_written_to_file() {
        let cfg = Config {
            server: "192.168.1.10:7878".into(),
            password: "secret".into(),
            plaintext: "old".into(),
            ..Default::default()
        };
        let json = serde_json::to_string(&cfg).unwrap();
        assert!(
            !json.contains("password") && !json.contains("secret"),
            "{json}"
        );

        // An older file's plaintext password is picked up for migration.
        let old: Config = serde_json::from_str(r#"{"server":"","password":"p"}"#).unwrap();
        assert_eq!((old.plaintext.as_str(), old.password.as_str()), ("p", ""));
    }

    #[test]
    fn older_files_keep_their_choice() {
        let typed: Config = serde_json::from_str(r#"{"server":"192.168.1.10:7878"}"#).unwrap();
        assert_eq!(typed.choice(), Choice::Manual);
        let blank: Config = serde_json::from_str(r#"{"server":""}"#).unwrap();
        assert_eq!(blank.choice(), Choice::Auto);
    }
}
