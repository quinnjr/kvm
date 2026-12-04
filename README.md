# kvm

Share one computer's keyboard and mouse with another on the same network,
as if their screens sat side by side. Move the pointer off the edge of one
screen and it carries on, with the keyboard, on the other.

- **KVM Server** runs on the computer whose keyboard and mouse you use
  (Windows or Linux).
- **KVM Client** runs on the computer you want to control (Windows or Linux
  with X11).

Both are desktop apps: a window with the status and settings, and on
Windows a tray icon. The client finds servers on the network by itself.

## Install

Installers (.msi and setup .exe for Windows, .deb and .rpm for Linux) are
on the [releases page](https://github.com/quinnjr/kvm/releases). With Rust
1.100 or later:

```sh
cargo install kvm-server   # on the computer with the keyboard and mouse
cargo install kvm-client   # on the computer to control
```

On Linux, building needs the X11 development libraries (for example
`libx11-dev libxi-dev libxtst-dev` on Debian and Ubuntu), and the server
needs access to the input devices: it shows what to run the first time.

## Security

Both sides must be set to the same password, which is kept in the system
keyring and never sent over the network: each side proves it knows it.
Every event is encrypted and authenticated. Connections only come from
private LAN addresses.

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option.
