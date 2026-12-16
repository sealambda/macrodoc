// SPDX-License-Identifier: MPL-2.0

fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "macos" || target_os == "ios" {
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
        println!("cargo:rustc-link-lib=framework=IOSurface");
    } else if target_os == "android" {
        println!("cargo:rustc-link-lib=nativewindow");
        println!("cargo:rustc-link-lib=android");
    }
}
