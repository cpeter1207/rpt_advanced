//! Generate only the released v1 descriptor and its public ABI types.
fn main() {
    println!("cargo:rustc-link-lib=dylib=rptadvcontrollerapi");
    bindgen::Builder::default()
        .header_contents(
            "controller.h",
            "#include <rptadvcontrollerapi/rptadvcontrollerapi.h>",
        )
        .allowlist_function("rptadv_controller_api_descriptor_v1")
        .allowlist_var("RPTADV_CONTROLLER_API_ABI")
        .layout_tests(false)
        .generate_comments(false)
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .generate()
        .expect("controller API descriptor")
        .write_to_file(
            std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("abi.rs"),
        )
        .expect("write controller API bindings");
}
