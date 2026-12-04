//! The parts [kvm-server](https://crates.io/crates/kvm-server) and
//! [kvm-client](https://crates.io/crates/kvm-client) share: the wire protocol
//! (`proto`), the password in the system keyring (`secret`) and the desktop
//! app around them (`app`). Not meant for other uses: the API follows the
//! programs' needs.

pub mod app;
pub mod proto;
pub mod secret;
