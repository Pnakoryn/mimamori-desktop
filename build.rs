//! Links the icon into the Windows `.exe`; Explorer and the taskbar take it from there.
//!
//! The `.res` holds the 16 to 256 px icons, compiled from `packaging/mimamori-desktop.svg` with
//! `rsvg-convert`, `magick` (into an `.ico`) and `llvm-rc` (`1 ICON "app.ico"`), so a build needs
//! no resource compiler.

fn main() {
    let file = "packaging/mimamori-desktop.res";
    println!("cargo:rerun-if-changed={file}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let dir = env!("CARGO_MANIFEST_DIR");
        println!("cargo:rustc-link-arg-bins={dir}/{file}");
    }
}
