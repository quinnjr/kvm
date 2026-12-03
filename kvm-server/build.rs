//! Embeds packaging/icons/kvm.ico in the Windows executable, for Explorer,
//! the taskbar and shortcuts. Builds for Windows from another OS skip it.
fn main() {
    println!("cargo:rerun-if-changed=../packaging/icons/kvm.ico");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("../packaging/icons/kvm.ico")
            .compile()
            .expect("embed the Windows icon");
    }
}
