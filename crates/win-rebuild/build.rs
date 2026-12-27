//! Embeds a Windows VERSIONINFO resource and an application manifest in win-rebuild.exe.
//!
//! An unsigned binary with no version information or manifest looks more like malware to
//! antivirus heuristics; this gives Windows the publisher, product and version.
//!
//! Only the MSVC target embeds resources (rc.exe from the Windows SDK). Other targets, such
//! as the x86_64-pc-windows-gnu cross build in CI, skip this step.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=win-rebuild.manifest");

    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if os != "windows" || env != "msvc" {
        return;
    }

    let version = env!("CARGO_PKG_VERSION");
    let mut res = winresource::WindowsResource::new();
    res.set("CompanyName", "NightConcept")
        .set("ProductName", "nix-win")
        .set(
            "FileDescription",
            "nix-win: nix-darwin and Home Manager for Windows",
        )
        .set("InternalName", "win-rebuild")
        .set("OriginalFilename", "win-rebuild.exe")
        .set(
            "LegalCopyright",
            "Copyright (c) 2026 Danny Solivan. MIT License.",
        )
        .set("FileVersion", version)
        .set("ProductVersion", version)
        .set_manifest_file("win-rebuild.manifest");
    if let Err(e) = res.compile() {
        panic!("failed to embed Windows resources: {e}");
    }
}
