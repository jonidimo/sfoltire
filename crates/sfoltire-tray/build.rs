//! Embeds `assets/sfoltire.ico` into `sfoltire-tray.exe` when targeting Windows.
//!
//! Kept strictly under `[target.'cfg(windows)'.build-dependencies]` so Linux
//! and macOS builds pull zero extra crates while Windows native builds use
//! `winresource` (`rc.exe` / `windres`) and Unix cross-builds validate the
//! `.ico` asset (and compile it via `windres`/`llvm-windres` when available).

use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/sfoltire.ico");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let ico_path = manifest_dir.join("assets").join("sfoltire.ico");
    let ico_bytes = fs::read(&ico_path)
        .unwrap_or_else(|e| panic!("missing Windows icon {}: {e}", ico_path.display()));
    assert!(
        ico_bytes.len() > 22 && ico_bytes[0..4] == [0, 0, 1, 0],
        "invalid ICO header in {}",
        ico_path.display()
    );

    compile_icon_resource(&ico_path);
}

#[cfg(windows)]
fn compile_icon_resource(ico_path: &std::path::Path) {
    let mut res = winresource::WindowsResource::new();
    res.set_icon(ico_path.to_str().expect("utf-8 icon path"));
    res.compile()
        .expect("failed to compile Windows icon resource for sfoltire-tray.exe");
}

#[cfg(not(windows))]
fn compile_icon_resource(ico_path: &std::path::Path) {
    use std::process::Command;

    let windres = [
        "x86_64-w64-mingw32-windres",
        "llvm-windres",
        "llvm-windres-19",
        "llvm-windres-18",
        "windres",
    ]
    .into_iter()
    .find(|bin| {
        Command::new(bin)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    });

    let ar = ["x86_64-w64-mingw32-ar", "llvm-ar", "llvm-ar-19", "ar"]
        .into_iter()
        .find(|bin| {
            Command::new(bin)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        });

    let (Some(windres), Some(ar)) = (windres, ar) else {
        return;
    };

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let rc_path = out_dir.join("sfoltire_tray_icon.rc");
    let obj_path = out_dir.join("sfoltire_tray_icon.o");
    let lib_path = out_dir.join("libsfoltire_tray_icon.a");

    let escaped = ico_path
        .to_str()
        .expect("utf-8 icon path")
        .replace('\\', "/");
    if fs::write(&rc_path, format!("1 ICON \"{escaped}\"\n")).is_err() {
        return;
    }

    let rc_ok = Command::new(windres)
        .args([
            "--input",
            rc_path.to_str().unwrap(),
            "--output-format=coff",
            "--output",
            obj_path.to_str().unwrap(),
        ])
        .status()
        .is_ok_and(|s| s.success());
    if !rc_ok {
        return;
    }

    let _ = fs::remove_file(&lib_path);
    let ar_ok = Command::new(ar)
        .args([
            "crus",
            lib_path.to_str().unwrap(),
            obj_path.to_str().unwrap(),
        ])
        .status()
        .is_ok_and(|s| s.success());
    if ar_ok {
        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=sfoltire_tray_icon");
    }
}
