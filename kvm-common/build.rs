//! Passes the path of the Windows icon to the programs' build scripts (as
//! DEP_KVM_COMMON_ICO), which embed it in their executables: it ships in
//! this crate, so both use the one copy.
fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let ico = std::path::Path::new(&dir).join("assets").join("kvm.ico");
    println!("cargo::metadata=ico={}", ico.display());
    println!("cargo::rerun-if-changed=build.rs");
}
