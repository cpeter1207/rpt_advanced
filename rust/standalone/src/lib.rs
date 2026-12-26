//! Standalone process setup and lifecycle.
#![deny(warnings, missing_docs)]

#[allow(warnings, missing_docs, clippy::all)]
pub(crate) mod abi {
    include!(concat!(env!("OUT_DIR"), "/abi.rs"));
}

/// Standalone AllStarLink destination lookup without Asterisk resolver APIs.
pub mod directory;
/// Signal-driven standalone process lifecycle.
pub mod foreground;
/// Asterisk-free implementations of product host services.
pub mod host_services;
/// Dynamically loaded outbound AllStarLink-compatible IAX2 client.
pub mod iax;
/// Runtime provider loading and version validation.
pub mod providers;
/// Safe ordered activation of one standalone CM119 radio path.
pub mod radio_activation;
/// Bound physical station reservations and their control callbacks.
pub mod radio_host;
/// Product start/reload/stop lifetime for the standalone process.
pub mod runtime;
mod station_plan;

/// Validate the managed service bootstrap and selected configuration.
pub mod configuration;
pub use configuration::{ConfigError, check_config};

#[cfg(test)]
fn gateway_pcm_test_sdk() -> gateway_pcm::Sdk {
    let path = std::env::var_os("RPTADV_GATEWAY_COMMON_DSO")
        .unwrap_or_else(|| "librptadv_gateway_pcm.so.1".into());
    // SAFETY: The runner installs the signed provider or supplies a verified SDK override.
    unsafe { gateway_pcm::Sdk::load_verified(std::path::Path::new(&path)) }
        .expect("load verified Gateway PCM test SDK")
}

/// A native test-only companion with one explicit contract failure. All normal
/// operations use the installed provider, through its public immutable table.
#[cfg(test)]
fn fault_gateway_pcm_sdk(mode: u32) -> gateway_pcm::Sdk {
    use std::{fs, process::Command};
    let dir = std::env::temp_dir().join(format!("rptadv-pcm-fault-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&dir).unwrap();
    let source = dir.join("provider.c");
    let library = dir.join("provider.so");
    fs::write(
        &source,
        r#"
#include <rptadv_gateway_pcm_v1.h>
#include <dlfcn.h>
#include <pthread.h>

static void *library;
static const struct rptadv_pcm_sdk_v1 *base;
static struct rptadv_pcm_sdk_v1 table;
static pthread_once_t once = PTHREAD_ONCE_INIT;

#if MODE == 1
static int32_t event_error(struct rptadv_pcm_events *events, uint64_t now,
                           struct rptadv_pcm_event_v1 *out) {
    (void)events; (void)now; (void)out; return -1;
}
#elif MODE == 2
static int32_t audio_error(struct rptadv_pcm_audio *audio, uint64_t now,
                           struct rptadv_pcm_block_v1 *out) {
    (void)audio; (void)now; (void)out; return -1;
}
#elif MODE == 3
static int32_t stale_audio(struct rptadv_pcm_audio *audio, uint64_t now,
                           struct rptadv_pcm_block_v1 *out) {
    int32_t result = base->receive(audio, now, out);
    if (result == 1) out->expires = now;
    return result;
}
#endif

static void initialize(void) {
    library = dlopen("librptadv_gateway_pcm.so.1", RTLD_NOW | RTLD_LOCAL);
    if (!library) return;
    const struct rptadv_pcm_sdk_v1 *(*entry)(void) = dlsym(library, "rptadv_gateway_pcm_v1");
    if (!entry) return;
    base = entry();
    if (!base || base->size < sizeof(table)) return;
    table = *base;
    table.size = sizeof(table);
#if MODE == 1
    table.receive_event = event_error;
#elif MODE == 2
    table.receive = audio_error;
#elif MODE == 3
    table.receive = stale_audio;
#elif MODE == 4
    table.publish_received = NULL;
    table.receive_with_origin = NULL;
#endif
}
const struct rptadv_pcm_sdk_v1 *rptadv_gateway_pcm_v1(void) {
    pthread_once(&once, initialize);
    return table.size ? &table : NULL;
}
__attribute__((destructor)) static void release_provider(void) {
    if (library) dlclose(library);
}
"#,
    )
    .unwrap();
    let include =
        std::env::var_os("RPTADV_GATEWAY_PCM_INCLUDE").unwrap_or_else(|| "/usr/include".into());
    let output = Command::new("cc")
        .args(["-shared", "-fPIC", "-Wall", "-Wextra", "-Werror"])
        .arg(format!("-DMODE={mode}"))
        .arg("-I")
        .arg(include)
        .arg(&source)
        .args(["-ldl", "-pthread", "-o"])
        .arg(&library)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // Only this explicitly built local test library is loaded; the released
    // SDK and normal fixture never see an altered descriptor.
    let sdk = unsafe { gateway_pcm::Sdk::load_verified(&library) }.unwrap();
    fs::remove_file(source).unwrap();
    fs::remove_file(library).unwrap();
    fs::remove_dir(dir).unwrap();
    sdk
}
