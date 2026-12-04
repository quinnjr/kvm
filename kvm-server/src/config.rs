//! Server settings, stored as JSON in `%APPDATA%\kvm\server.json` on Windows
//! and `~/.config/kvm/server.json` elsewhere; the password goes in the system
//! keyring instead.

use crate::secret;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Keyring user name for the server's password.
const WHO: &str = "server";

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub enum Edge {
    Left,
    Right,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Config {
    /// Which side of this desktop the client's screen sits on.
    pub edge: Edge,
    pub port: u16,
    /// Shared secret; the client must be set to the same one.
    /// Kept in the system keyring, never written to the settings file.
    #[serde(skip)]
    pub password: String,
    /// Where older versions stored the password in plain text; moved to the
    /// keyring on load.
    #[serde(rename = "password", skip_serializing)]
    plaintext: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            edge: Edge::Right,
            port: 7878,
            password: String::new(),
            plaintext: String::new(),
        }
    }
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
}

fn path() -> PathBuf {
    let var = |name| std::env::var_os(name).filter(|v| !v.is_empty());
    let base = var("APPDATA")
        .or_else(|| var("XDG_CONFIG_HOME"))
        .map(PathBuf::from)
        .or_else(|| var("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("kvm").join("server.json")
}
