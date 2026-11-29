// The app shows the same web frontend as the website. Copy only what it needs
// into app-dist before Tauri embeds that folder in the program.
use std::{fs, io, path::Path};

// The graphics-card model is left out (235 MB); the app uses the CPU one.
const SKIP: &[&str] = &["model_fp16.onnx"];

fn copy(from: &Path, to: &Path) -> io::Result<()> {
    if from.is_dir() {
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)? {
            let name = entry?.file_name();
            if !SKIP.iter().any(|skip| name == *skip) {
                copy(&from.join(&name), &to.join(&name))?;
            }
        }
    } else {
        fs::copy(from, to)?;
    }
    Ok(())
}

fn main() {
    let frontend = Path::new("../frontend");
    let dist = Path::new("../app-dist");
    assert!(
        frontend.join("vendor/models").is_dir(),
        "Run scripts/fetch-rag-assets.sh first: document search needs its model files."
    );
    let _ = fs::remove_dir_all(dist);
    fs::create_dir_all(dist).expect("cannot create app-dist");
    for folder in ["html", "js", "css", "dist", "vendor", "img"] {
        println!("cargo:rerun-if-changed=../frontend/{folder}");
        copy(&frontend.join(folder), &dist.join(folder)).expect("cannot copy the frontend");
    }
    tauri_build::build()
}
