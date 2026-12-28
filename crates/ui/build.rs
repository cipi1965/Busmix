//! Gives the Windows program its icon, which GPUI also uses for the window. `app/icon.ico` is made of `app/icon.png` by
//! `packages/windows/icon.py`.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=app/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let icon = std::env::current_dir().unwrap().join("app/icon.ico");
    // 1 is the one GPUI looks for
    let text = format!("1 ICON \"{}\"\n", icon.display().to_string().replace('\\', "\\\\"));
    std::fs::write(out.join("icon.rc"), text).unwrap();
    // LLVM's on the Mac, that of the Windows SDK in its command prompt
    // without folders: a path that begins with / would be an option
    let run = |program| Command::new(program).args(["/fo", "icon.res", "icon.rc"]).current_dir(&out).status();
    match run("llvm-rc").or_else(|_| run("rc")) {
        Ok(status) => assert!(status.success(), "the icon can't be compiled"),
        Err(_) => return println!("cargo:warning=Without llvm-rc or rc, busmix-ui.exe has no icon"),
    }
    println!("cargo:rustc-link-arg-bins={}", out.join("icon.res").display());
}
