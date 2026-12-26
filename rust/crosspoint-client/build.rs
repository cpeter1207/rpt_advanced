//! Require the released audio crosspoint provider's development ABI.
use std::process::Command;

fn pkg_config(args: &[&str]) -> String {
    let output = Command::new("pkg-config")
        .args(args)
        .output()
        .expect("pkg-config is required for the crosspoint provider");
    assert!(
        output.status.success(),
        "released crosspoint development package is required: pkg-config {args:?}"
    );
    String::from_utf8(output.stdout)
        .expect("pkg-config UTF-8")
        .trim()
        .to_owned()
}

fn main() {
    const PROVIDER: &str = "rptadv_audio_crosspoint";
    pkg_config(&["--atleast-version=0.1.2", PROVIDER]);
    assert_eq!(pkg_config(&["--variable=abi_version", PROVIDER]), "1");
    let libdir = pkg_config(&["--variable=libdir", PROVIDER]);
    assert!(
        !libdir.is_empty(),
        "{PROVIDER} library directory is missing"
    );
    println!("cargo:rustc-link-search=native={libdir}");
    println!("cargo:rustc-link-lib=dylib={PROVIDER}");
}
