//! Native version metadata for vodka.exe. The launcher gets its own
//! resource from tauri-build; keep the two on their Cargo package versions.
use std::env;
use std::path::PathBuf;
use std::process::Command;

fn compiler(msvc: bool) -> PathBuf {
    if let Some(rc) = env::var_os("RC").filter(|p| !p.is_empty()) {
        let rc = PathBuf::from(rc);
        // Keep relative RC paths relative to Cargo's package directory,
        // even though the resource compiler runs inside OUT_DIR.
        return if rc.components().count() > 1 {
            std::path::absolute(rc).expect("absolute resource compiler path")
        } else {
            rc
        };
    }
    if !msvc {
        return if cfg!(windows) { "windres" } else { "x86_64-w64-mingw32-windres" }.into();
    }
    if !cfg!(windows) {
        return "llvm-rc".into();
    }
    // Cargo may find the MSVC linker even outside a Developer shell. A
    // normal Kits installation puts rc.exe next to dxc.exe, not on PATH.
    if let Some(root) = env::var_os("ProgramFiles(x86)") {
        let bin = PathBuf::from(root).join("Windows Kits/10/bin");
        if let Some(rc) = std::fs::read_dir(bin)
            .into_iter()
            .flatten()
            .flatten()
            .map(|dir| dir.path().join("x64/rc.exe"))
            .filter(|file| file.is_file())
            .max()
        {
            return rc;
        }
    }
    "rc.exe".into()
}

pub fn embed() {
    println!("cargo:rerun-if-changed=build_support/windows_version.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=../../launcher/src-tauri/icons/icon.ico");
    println!("cargo:rerun-if-env-changed=RC");
    let [a, b, c] = ["MAJOR", "MINOR", "PATCH"].map(|part| {
        env::var(format!("CARGO_PKG_VERSION_{part}"))
            .expect("Cargo package version component")
            .parse::<u16>()
            .expect("Windows version components must fit in 16 bits")
    });
    let text = format!(
        r#"1 ICON "vodka.ico"
1 VERSIONINFO
FILEVERSION {a},{b},{c},0
PRODUCTVERSION {a},{b},{c},0
FILEFLAGSMASK 0x3fL
FILEFLAGS 0
FILEOS 0x40004L
FILETYPE 1
FILESUBTYPE 0
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "CompanyName", "RainCherb\0"
            VALUE "FileDescription", "VODKA 0.8 - NVIDIA ver. (Runtime)\0"
            VALUE "FileVersion", "{a}.{b}.{c}\0"
            VALUE "InternalName", "vodka\0"
            VALUE "OriginalFilename", "vodka.exe\0"
            VALUE "ProductName", "VODKA 0.8 - NVIDIA ver.\0"
            VALUE "ProductVersion", "{a}.{b}.{c}\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#
    );
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    // rc.exe and windres differ in their search rules. Keep every filename
    // inside the RC script local and ASCII, even in a non-ASCII checkout.
    let input = "vodka-version.rc";
    std::fs::write(out.join(input), text).expect("write runtime resource script");
    std::fs::copy("../../launcher/src-tauri/icons/icon.ico", out.join("vodka.ico")).expect("copy runtime icon");
    let msvc = env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    let output = if msvc { "vodka-version.res" } else { "vodka-version.o" };
    let tool = compiler(msvc);
    let mut cmd = Command::new(&tool);
    cmd.current_dir(&out);
    if msvc {
        cmd.args(["/fo", output, input]);
    } else {
        cmd.args(["-J", "rc", "-O", "coff", "-i", input, "-o", output]);
    }
    let status = cmd.status().unwrap_or_else(|e| panic!("{}: {e}; set RC to the resource compiler", tool.display()));
    assert!(status.success(), "failed to build vodka.exe version resource with {}", tool.display());
    println!("cargo:rustc-link-arg-bin=vodka={}", out.join(output).display());
}
