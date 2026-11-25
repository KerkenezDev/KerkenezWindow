use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=resources/KerkenezWindow.rc");
    println!("cargo:rerun-if-changed=resources/KerkenezDev.ico");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR missing"));
    let out_obj = out_dir.join("kerkenez_icon.o");

    let status = Command::new("windres")
        .args([
            "--target=pe-x86-64",
            "-O",
            "coff",
            "-i",
            "resources/KerkenezWindow.rc",
            "-o",
        ])
        .arg(&out_obj)
        .status()
        .expect("Failed to invoke windres to compile application icon resource");

    assert!(status.success(), "windres failed with status {status}");
    println!("cargo:rustc-link-arg-bin=KerkenezWindow={}", out_obj.display());
}
