fn main() {
    println!("cargo:rustc-check-cfg=cfg(target_arch, values(\"tc32\"))");
    if std::env::var("TARGET").unwrap_or_default() != "tc32-unknown-none-elf" {
        return;
    }
    let directory = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rerun-if-changed=memory.x");
    println!("cargo:rustc-link-search={directory}");
    println!("cargo:rustc-link-arg=-Tmemory.x");
}
