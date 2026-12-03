//! The password lives in the system keyring (Windows Credential Manager, or
//! the Secret Service on Linux), never in a settings file. Shared by both
//! crates: the client compiles this same file via `#[path]`.

use keyring::Error;

const SERVICE: &str = "kvm";

/// What to check when the keyring can't be reached.
const HINT: &str = if cfg!(windows) {
    ""
} else {
    " (is a Secret Service such as GNOME Keyring or KWallet running and unlocked?)"
};

/// The stored password for `who` ("server" or "client"); empty if none is
/// stored yet. An unreachable keyring is an error, not "no password".
pub fn load(who: &str) -> Result<String, String> {
    match keyring::Entry::new(SERVICE, who).and_then(|entry| entry.get_password()) {
        Ok(password) => Ok(password),
        Err(Error::NoEntry) => Ok(String::new()),
        Err(e) => Err(format!(
            "could not read the password from the system keyring: {e}{HINT}"
        )),
    }
}

pub fn store(who: &str, password: &str) -> Result<(), String> {
    writable_entry(who)
        .and_then(|entry| entry.set_password(password))
        .map_err(|e| format!("system keyring: {e}{HINT}"))
}

/// On Windows, keep the credential on this PC: the default ("Enterprise")
/// would roam to the domain's servers with a roaming profile.
#[cfg(windows)]
fn writable_entry(who: &str) -> keyring::Result<keyring_core::Entry> {
    if keyring::Entry::store_status().is_err() {
        return Err(Error::NoDefaultStore);
    }
    let local = std::collections::HashMap::from([("persistence", "Local")]);
    keyring_core::Entry::new_with_modifiers(SERVICE, who, &local)
}

#[cfg(not(windows))]
fn writable_entry(who: &str) -> keyring::Result<keyring_core::Entry> {
    keyring::Entry::new(SERVICE, who).map(|entry| entry.inner)
}
