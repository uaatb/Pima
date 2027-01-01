//! Embed the application manifest (Common Controls v6 + Per-Monitor DPI) that
//! GPUI's Windows backend expects. `assets/app.res.o` is generated from
//! `assets/app.rc` with Microsoft's rc.exe + windres; see `tools/build_assets.ps1`.

fn main() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let object = format!(
        "{}/assets/app.res.o",
        manifest_dir.replace('\\', "/")
    );
    println!("cargo:rerun-if-changed=assets/app.res.o");
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/app.manifest");
    println!("cargo:rustc-link-arg={object}");
}
