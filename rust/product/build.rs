use std::{env, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=DEB_HOST_MULTIARCH");
    println!("cargo:rerun-if-env-changed=RPT_ADVANCED_LIBDIR");
    let multiarch = env::var("DEB_HOST_MULTIARCH").unwrap_or_else(|_| {
        match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
            Ok("x86_64") => "x86_64-linux-gnu".to_owned(),
            Ok("aarch64") => "aarch64-linux-gnu".to_owned(),
            other => panic!("unsupported Debian multiarch: {other:?}"),
        }
    });
    let directory = env::var("RPT_ADVANCED_LIBDIR")
        .unwrap_or_else(|_| format!("/usr/lib/{multiarch}/rpt_advanced"));
    println!("cargo:rustc-env=RPT_ADVANCED_LIBDIR={directory}");
    println!("cargo:rerun-if-changed=wrapper.h");
    println!("cargo:rerun-if-changed=include/rptadv_product.h");
    println!("cargo:rerun-if-changed=../control-abi/include/rptadv_control_adapter.h");
    println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,librptadv_product.so.3");
    println!("cargo:rerun-if-env-changed=URP_PRODUCT_INCLUDE");
    println!("cargo:rerun-if-env-changed=RPTADV_CODEC_INCLUDE");
    let radio_include =
        env::var("URP_PRODUCT_INCLUDE").unwrap_or_else(|_| "/usr/include".to_owned());
    let bindings = bindgen::Builder::default()
        .header("wrapper.h")
        .clang_arg("-I../media-support/include")
        .clang_arg("-I../control-abi/include")
        .clang_arg(format!("-I{radio_include}"))
        .clang_arg(format!(
            "-I{}",
            env::var("RPTADV_CODEC_INCLUDE")
                .unwrap_or_else(|_| "/usr/include/rptadv-codec".to_owned())
        ))
        .allowlist_type("rptadv_.*")
        .allowlist_type("Urp.*")
        .allowlist_function("usbradioplus_product_descriptor_v1")
        .allowlist_function("rpcr3_descriptor")
        .allowlist_function("rptadv_radio_descriptor")
        .allowlist_function("rptadv_samplerate_adapter_descriptor")
        .allowlist_function("rptadv_status_descriptor_v1")
        .allowlist_var("RPTADV_STATUS_ABI")
        .allowlist_function("rptadv_controller_api_descriptor_v1")
        .allowlist_var("RPTADV_CONTROLLER_API_ABI")
        .allowlist_var("RPCR3_.*")
        .allowlist_var("URP_NATIVE_.*")
        .allowlist_var("URP_RADIO_FEEDBACK_.*")
        .allowlist_var("URP_AST_.*")
        .allowlist_var("RPTADV_MEDIA_.*")
        .allowlist_var("RPTADV_PEER_EVENT_.*")
        .allowlist_var("RPTADV_PEER_PHONE_.*")
        .allowlist_var("RPTADV_PEER_REMOTE_HANGUP")
        .allowlist_var("RPTADV_SITE_.*")
        .allowlist_var("RPTADV_RADIO_CONTROL_.*")
        .allowlist_var("RPTADV_PEER_OBSERVATION_.*")
        .layout_tests(false)
        .generate_comments(false)
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .generate()
        .expect("generate product ABI bindings");
    bindings
        .write_to_file(PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("abi.rs"))
        .expect("write product ABI bindings");
    println!("cargo:rustc-link-lib=rate_adjusting_pcm_ring3");
    println!("cargo:rustc-link-lib=dylib=rptadvradio");
    println!("cargo:rustc-link-lib=dylib=rptadvstatus");
    println!("cargo:rustc-link-lib=dylib=rptadvcontrollerapi");
    println!("cargo:rustc-link-lib=rptadv_samplerate_adapter");
    println!("cargo:rustc-link-lib=dylib=usbradioplus_product");
}
