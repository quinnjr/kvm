//! Shared by kvm-server and kvm-client (the client compiles this same file via
//! `#[path]`): the mDNS name, the LAN-only rule and the wire protocol.
//!
//! Handshake, one line each, right after the TCP connect:
//!   client -> server: hello = "<width> <height> <client-nonce>"
//!   server -> client: "<server-nonce> <server-proof>"
//!   client -> server: "<client-proof>"
//! proof = HMAC-SHA256(password, role, bound hello, server-nonce), where the
//! bound hello is "<server ip> <hello>" with the IP the client dialled. Each
//! side checks the other's proof, so the password never crosses the network,
//! a client never obeys a server that doesn't know it, and an impostor can't
//! relay the handshake to the real server (it would be dialling another IP).
//!
//! Then the server sends one line per event: hex(ChaCha20-Poly1305(json
//! rdev::EventType, space-padded to a multiple of 64 bytes)), or an encrypted
//! blank as a heartbeat every 2 s when idle. The key is HMAC(password, "session", bound hello, server-nonce),
//! unique to the connection; the nonce is the line number. So events can't be
//! read, and lines can't be forged, replayed, reordered or moved into another
//! connection.

use chacha20poly1305::ChaCha20Poly1305;
use chacha20poly1305::aead::Aead;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use std::io::{self, BufRead, Read};
use std::net::{IpAddr, Shutdown, TcpStream};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::Duration;

/// mDNS service type the server advertises and the client browses for.
pub const SERVICE: &str = "_kvm._tcp.local.";

/// Longest line either side will read; anything longer is an error.
const MAX_LINE: u64 = 4096;

/// True for private-LAN addresses only: RFC 1918, link-local, loopback,
/// IPv6 unique-local. Anything else (i.e. the internet) is refused.
pub fn is_lan(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local() || v4.is_loopback(),
        IpAddr::V6(v6) => v6.is_unique_local() || v6.is_unicast_link_local() || v6.is_loopback(),
    }
}

/// Shuts `stream` down unless the returned guard is dropped within `secs`: a
/// hard limit on a whole handshake, however slowly the peer drips bytes.
pub fn deadline(stream: &TcpStream, secs: u64) -> io::Result<Sender<()>> {
    let (guard, wait) = channel::<()>();
    let stream = stream.try_clone()?;
    std::thread::spawn(move || {
        if wait.recv_timeout(Duration::from_secs(secs)) == Err(RecvTimeoutError::Timeout) {
            let _ = stream.shutdown(Shutdown::Both);
        }
    });
    Ok(guard)
}

/// Reads one line of at most `MAX_LINE` bytes into `line` (without the
/// newline). Returns Ok(false) at end of stream.
pub fn read_line(reader: &mut impl BufRead, line: &mut String) -> io::Result<bool> {
    line.clear();
    if reader.take(MAX_LINE).read_line(line)? == 0 {
        return Ok(false);
    }
    if line.pop() != Some('\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "line too long or cut off",
        ));
    }
    Ok(true)
}

/// The hello as both proofs and the session key see it: prefixed with the
/// server's address, so a handshake only works on the connection it was made for.
pub fn bound_hello(server_ip: IpAddr, hello: &str) -> String {
    format!("{} {hello}", server_ip.to_canonical())
}

/// A fresh random challenge.
pub fn nonce() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("OS random number generator");
    hex(&bytes)
}

/// Proof that `role` ("server" or "client") knows the password.
pub fn proof(password: &str, role: &str, hello: &str, server_nonce: &str) -> String {
    hex(&mac(password.as_bytes(), &[role, hello, server_nonce])
        .finalize()
        .into_bytes())
}

/// Checks a proof from the other side (constant-time).
pub fn verify(password: &str, role: &str, hello: &str, server_nonce: &str, proof: &str) -> bool {
    unhex(proof).is_some_and(|bytes| {
        mac(password.as_bytes(), &[role, hello, server_nonce])
            .verify_slice(&bytes)
            .is_ok()
    })
}

/// Encrypts (server) or decrypts (client) the event lines of one connection.
pub struct Session {
    cipher: ChaCha20Poly1305,
    seq: u64,
}

impl Session {
    pub fn new(password: &str, hello: &str, server_nonce: &str) -> Self {
        let key = mac(password.as_bytes(), &["session", hello, server_nonce]);
        let cipher = ChaCha20Poly1305::new_from_slice(&key.finalize().into_bytes())
            .expect("HMAC-SHA256 output is a 32-byte key");
        Self { cipher, seq: 0 }
    }

    /// The line number as a nonce: never repeats under a connection's key,
    /// since only the server encrypts and it counts up.
    fn nonce(&mut self) -> chacha20poly1305::Nonce {
        let mut nonce = [0u8; 12];
        nonce[4..].copy_from_slice(&self.seq.to_be_bytes());
        self.seq += 1;
        nonce.into()
    }

    #[allow(dead_code)] // server side only
    /// The next line to send for `json` (empty for a heartbeat), with newline.
    pub fn seal(&mut self, json: &str) -> String {
        // Padded with spaces to a multiple of PAD bytes, so a line's length
        // doesn't tell which key it is (JSON ignores trailing spaces).
        let mut padded = json.to_string();
        padded.extend(std::iter::repeat_n(' ', PAD - json.len() % PAD));
        let nonce = self.nonce();
        let sealed = self
            .cipher
            .encrypt(&nonce, padded.as_bytes())
            .expect("event fits in a ChaCha20-Poly1305 message");
        format!("{}\n", hex(&sealed))
    }

    #[allow(dead_code)] // client side only
    /// The json of a received line, or None if it wasn't sealed for this
    /// connection at this position.
    pub fn open(&mut self, line: &str) -> Option<String> {
        let sealed = unhex(line)?;
        let nonce = self.nonce();
        let json = self.cipher.decrypt(&nonce, sealed.as_slice()).ok()?;
        let json = String::from_utf8(json).ok()?;
        Some(json.trim_end_matches(' ').to_string())
    }
}

/// Sealed events are padded to a multiple of this many bytes (see seal).
const PAD: usize = 64;

fn mac(key: &[u8], parts: &[&str]) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes any key");
    for part in parts {
        mac.update(part.as_bytes());
        mac.update(b"\n");
    }
    mac
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_round_trip() {
        let (hello, s) = (format!("1920 1080 {}", nonce()), nonce());
        let p = proof("hunter2", "server", &hello, &s);
        assert!(verify("hunter2", "server", &hello, &s, &p));
        assert!(!verify("wrong", "server", &hello, &s, &p)); // wrong password
        assert!(!verify("hunter2", "client", &hello, &s, &p)); // reflected proof
        assert!(!verify("hunter2", "server", "1 1 x", &s, &p)); // other hello
        assert!(!verify("hunter2", "server", &hello, &s, "zz")); // garbage

        // A proof the real server made for a relay's connection (to its own
        // IP) doesn't verify for the client, which dialled the impostor's IP.
        let real = bound_hello("192.168.1.10".parse().unwrap(), &hello);
        let dialled = bound_hello("192.168.1.66".parse().unwrap(), &hello);
        let p = proof("hunter2", "server", &real, &s);
        assert!(!verify("hunter2", "server", &dialled, &s, &p));
    }

    #[test]
    fn session_lines() {
        let mut tx = Session::new("pw", "1 1 a", "b");
        let mut rx = Session::new("pw", "1 1 a", "b");
        let (l1, l2) = (tx.seal("{\"x\":1}"), tx.seal(""));
        let (l1, l2) = (l1.trim_end_matches('\n'), l2.trim_end_matches('\n'));
        assert!(!l1.contains("x"), "event must not be readable: {l1}");
        assert_eq!(rx.open(l1).as_deref(), Some("{\"x\":1}"));
        assert_eq!(rx.open(l2).as_deref(), Some("")); // heartbeat
        // Every key looks the same on the wire.
        let lens: Vec<usize> = ["KeyA", "Backspace", "Space"]
            .map(|k| tx.seal(&format!("{{\"KeyPress\":\"{k}\"}}")).len())
            .into_iter()
            .chain([tx.seal("").len()])
            .collect();
        assert!(lens.iter().all(|&l| l == lens[0]), "{lens:?}");
        assert_eq!(rx.open(l1), None); // replay
        let mut other = Session::new("pw", "1 1 a", "c"); // another connection
        assert_eq!(other.open(l1), None);
        let mut flipped = l1.to_string(); // tampered ciphertext
        let last = if flipped.ends_with('0') { "1" } else { "0" };
        flipped.replace_range(flipped.len() - 1.., last);
        assert_eq!(Session::new("pw", "1 1 a", "b").open(&flipped), None);
        assert_eq!(Session::new("wrong", "1 1 a", "b").open(l1), None);
    }

    #[test]
    fn bounded_lines() {
        let mut line = String::new();
        let mut ok = io::Cursor::new(b"abc\nrest".to_vec());
        assert!(read_line(&mut ok, &mut line).unwrap());
        assert_eq!(line, "abc");
        let mut long = io::Cursor::new(vec![b'a'; 10_000]);
        assert!(read_line(&mut long, &mut line).is_err());
        assert!(!read_line(&mut io::Cursor::new(Vec::new()), &mut line).unwrap());
    }

    #[test]
    fn lan_only() {
        for ip in [
            "10.0.0.5",
            "172.16.1.1",
            "192.168.1.32",
            "169.254.3.4",
            "127.0.0.1",
            "fd00::1",
            "fe80::1",
            "::ffff:192.168.1.2",
        ] {
            assert!(is_lan(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "8.8.8.8",
            "172.32.0.1",
            "100.64.0.1",
            "2001:4860:4860::8888",
            "::ffff:8.8.8.8",
        ] {
            assert!(!is_lan(ip.parse().unwrap()), "{ip}");
        }
    }
}
