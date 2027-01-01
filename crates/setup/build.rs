//! Packs what gets installed, as built beside this program, into it.

use std::path::{Path, PathBuf};

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    // Somewhere under <profile>/build.
    let built = out.ancestors().find(|d| d.ends_with("build")).and_then(Path::parent).unwrap();
    let mut files = vec![PathBuf::from("neutrino.exe"), PathBuf::from("neutrino_camera.dll")];
    let driver = std::fs::read_dir(built.join("NeutrinoVDD"));
    files.extend(driver.into_iter().flatten().flatten().map(|f| Path::new("NeutrinoVDD").join(f.file_name())));
    assert!(
        files.len() > 2 && files.iter().all(|f| built.join(f).exists()),
        "build the host, the camera and the driver first (docs/BUILDING.md)"
    );
    let list: Vec<_> = files.iter().map(|f| format!("({f:?}, include_bytes!({:?}))", built.join(f))).collect();
    std::fs::write(out.join("files.rs"), format!("[{}]", list.join(", "))).unwrap();
    for f in &files {
        println!("cargo:rerun-if-changed={}", built.join(f).display());
    }

    println!("cargo:rerun-if-changed=assets");
    embed_resource::compile("assets/setup.rc", embed_resource::NONE).manifest_optional().unwrap();
}
