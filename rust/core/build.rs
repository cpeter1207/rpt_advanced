//! Select released functional libraries and reject incompatible installed ABIs.

use std::{env, path::PathBuf, process::Command};

fn pkg_config(args: &[&str]) -> String {
    let output = Command::new("pkg-config")
        .args(args)
        .output()
        .expect("pkg-config is required for released providers");
    assert!(
        output.status.success(),
        "released provider development package is required: pkg-config {args:?}"
    );
    String::from_utf8(output.stdout)
        .expect("pkg-config UTF-8")
        .trim()
        .to_owned()
}

fn main() {
    // Both immutable tables come from one linked provider and its installed headers.
    bindgen::Builder::default()
        .header_contents(
            "catalog.h",
            "#include <rptadvmedia/rptadvmedia_projection.h>",
        )
        .allowlist_type("rptadv_(catalog|projection)_.*")
        .allowlist_function("rptadv_media_(catalog|projection)_descriptor_v1")
        .allowlist_var("RPTADV_(MEDIA_)?(CATALOG|PROJECTION)_.*")
        .prepend_enum_name(false)
        .layout_tests(false)
        .generate_comments(false)
        .derive_default(true)
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .generate()
        .expect("generate Fluent provider bindings")
        .write_to_file(PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("catalog.rs"))
        .expect("write Fluent provider bindings");
    println!("cargo:rustc-link-lib=dylib=rptadvmedia");
    pkg_config(&["--atleast-version=0.1.0~alpha4", "rptadvdtmf"]);
    assert_eq!(
        pkg_config(&["--variable=recurrence_abi_version", "rptadvschedule"]),
        "1",
        "rptadvschedule recurrence development ABI"
    );
    for provider in [
        "rptadvtone",
        "rptadvmorse",
        "rptadvdtmf",
        "rptadvtemplate",
        "rptadvschedule",
    ] {
        assert_eq!(
            pkg_config(&["--variable=abi_version", provider]),
            "1",
            "{provider} ABI major"
        );
        let libdir = pkg_config(&["--variable=libdir", provider]);
        assert!(
            !libdir.is_empty(),
            "{provider} library directory is missing"
        );
        println!("cargo:rustc-link-search=native={libdir}");
        println!("cargo:rustc-link-lib=dylib={provider}");
    }
}
