//! Embeds kvm-common's icon (assets/kvm.ico) in the Windows executable, for
//! Explorer, the taskbar and shortcuts. Builds for Windows from another OS
//! skip it.
fn main() {
    let ico = std::env::var("DEP_KVM_COMMON_ICO").expect("kvm-common passes its icon path");
    println!("cargo::rerun-if-changed={ico}");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon(&ico)
            .compile()
            .expect("embed the Windows icon");
    }
}
