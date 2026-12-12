//! Embeds an application manifest. The strip is a layered (per-pixel alpha)
//! child window inside the taskbar, which Windows only allows for programs
//! that declare Windows 8 or later in their manifest.

use embed_manifest::{embed_manifest, new_manifest};

fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_manifest(new_manifest("TrayStats")).expect("unable to embed manifest");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
