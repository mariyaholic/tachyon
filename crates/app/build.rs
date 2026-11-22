use std::env;
use std::fs;
use std::path::Path;
use std::process::Command;

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    println!("cargo:rerun-if-changed=assets/icons/tachyon.ico");

    let manifest_dir = match env::var("CARGO_MANIFEST_DIR") {
        Ok(dir) => dir,
        Err(_) => return,
    };
    let out_dir = match env::var("OUT_DIR") {
        Ok(dir) => dir,
        Err(_) => return,
    };

    let ico_path = Path::new(&manifest_dir).join("assets/icons/tachyon.ico");
    if !ico_path.exists() {
        return;
    }

    let out_path = Path::new(&out_dir);
    let rc_path = out_path.join("tachyon_icon.rc");

    // Use forward slashes for the icon path in the RC string so rc.exe and windres parse it reliably.
    let ico_str = ico_path.to_string_lossy().replace('\\', "/");
    let rc_content = format!("1 ICON \"{}\"\n", ico_str);

    if fs::write(&rc_path, rc_content).is_err() {
        return;
    }

    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    if target_env == "msvc" {
        let res_path = out_path.join("tachyon_icon.res");
        let rc_str = rc_path.to_string_lossy();
        let res_str = res_path.to_string_lossy();

        // Try running rc.exe
        let success = Command::new("rc.exe")
            .args(["/nologo", "/fo", &res_str, &rc_str])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

        if success && res_path.exists() {
            println!("cargo:rustc-link-arg-bin=tachyon={}", res_path.display());
        } else {
            println!(
                "cargo:warning=rc.exe/windres not found; tachyon.exe will not embed tachyon.ico"
            );
        }
    } else {
        // GNU / MinGW
        let res_path = out_path.join("tachyon_icon.o");
        let rc_str = rc_path.to_string_lossy();
        let res_str = res_path.to_string_lossy();

        let mut compiled = false;
        for windres in &["x86_64-w64-mingw32-windres", "windres"] {
            let success = Command::new(windres)
                .args(["-O", "coff", "-i", &rc_str, "-o", &res_str])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);

            if success && res_path.exists() {
                compiled = true;
                break;
            }
        }

        if compiled {
            println!("cargo:rustc-link-arg-bin=tachyon={}", res_path.display());
        } else {
            println!(
                "cargo:warning=rc.exe/windres not found; tachyon.exe will not embed tachyon.ico"
            );
        }
    }
}
