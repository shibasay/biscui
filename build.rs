use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/biscui.ico");
    println!("cargo:rerun-if-changed=assets/biscui.rc");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let rc_path = manifest_dir.join("assets").join("biscui.rc");
    let assets_dir = manifest_dir.join("assets");
    let res_path = out_dir.join("biscui.res");

    match Command::new("rc.exe")
        .arg("/nologo")
        .arg("/I")
        .arg(&assets_dir)
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status()
    {
        Ok(status) if status.success() => {
            println!("cargo:rustc-link-arg-bin=biscui={}", res_path.display());
        }
        Ok(status) => {
            println!(
                "cargo:warning=rc.exe exited with {}; skipping Windows EXE icon embedding",
                status
            );
        }
        Err(err) => {
            println!(
                "cargo:warning=rc.exe not found ({}); skipping Windows EXE icon embedding",
                err
            );
        }
    }
}
