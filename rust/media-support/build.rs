fn main() {
    let package = std::env::var("CARGO_PKG_NAME").unwrap();
    let capability = if package == "rptadv-file-adapter" {
        "file"
    } else {
        "speech"
    };
    println!("cargo:rustc-check-cfg=cfg(file_adapter)");
    println!("cargo:rustc-check-cfg=cfg(speech_adapter)");
    println!("cargo:rustc-cfg={capability}_adapter");
    if capability == "speech" {
        println!("cargo:rerun-if-env-changed=RPTADV_SHERPA_WORKER_PATH");
        if let Ok(path) = std::env::var("RPTADV_SHERPA_WORKER_PATH") {
            println!("cargo:rustc-env=RPTADV_SHERPA_WORKER_PATH={path}");
        }
    }
    println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,librptadv_{capability}_adapter.so.2");
}
