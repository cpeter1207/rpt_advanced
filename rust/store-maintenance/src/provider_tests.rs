use super::*;
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    fs,
    path::PathBuf,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

thread_local! {
    static REJECT_NEXT_ALLOCATION: Cell<bool> = const { Cell::new(false) };
}

struct TestAllocator;

// Only the test thread requesting one failed allocation affects the allocator.
unsafe impl GlobalAlloc for TestAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if REJECT_NEXT_ALLOCATION.try_with(|reject| reject.replace(false)) == Ok(true) {
            std::ptr::null_mut()
        } else {
            unsafe { System.alloc(layout) }
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: TestAllocator = TestAllocator;

#[test]
fn exhausted_output_buffer_is_reported_without_a_partial_reply() {
    let mut result = Output {
        bytes: Vec::new(),
        invalid: false,
    };
    let chunk = b"{}";
    let context = (&mut result as *mut Output).cast::<c_void>();
    REJECT_NEXT_ALLOCATION.set(true);
    // The callback's fallible reservation must handle the allocator refusing this small chunk.
    unsafe { output(context, chunk.as_ptr().cast(), chunk.len()) };
    assert!(result.bytes.is_empty());
    assert!(result.invalid);
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let path = std::env::temp_dir().join(format!(
            "rpt-store-provider-{}-{}",
            std::process::id(),
            now.as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const PROVIDER: &str = r#"
#include <stddef.h>
#include <stdint.h>
struct header {
    uint32_t size, abi;
    char capability[16];
};
typedef void (*sink)(void *, const char *, size_t);
typedef int32_t (*runner)(uint32_t, const char *, size_t, sink, void *);
struct descriptor {
    struct header header;
    runner run;
};

#if CASE != 2
const void *rptadv_product_descriptor_v1(void) {
    static const struct header product = {96, CASE == 5 ? 7 : 8, "rptadv.prod8"};
    if (CASE == 3) return NULL;
    if (CASE == 4) return (const char *)&product + 1;
    return &product;
}
#endif

#if CASE != 6
static int32_t run(uint32_t op, const char *request, size_t n, sink write, void *context) {
    if (op != 1 || !request || !n || !write) return -1;
    if (CASE == 11) {
        write(context, NULL, 10);
    } else if (CASE == 12) {
        static const char invalid_utf8[] = {(char)0xff};
        write(context, invalid_utf8, sizeof invalid_utf8);
    } else if (CASE != 13) {
        write(context, "{", 1);
        write(context, "}", 1);
    }
    return CASE == 1 ? -1 : 0;
}

const void *rptadv_product_store_maintenance_descriptor_v1(void) {
    static const struct descriptor api = {
        {CASE == 9 ? 24 : sizeof(struct descriptor), 1, "rptadv.store1"},
        CASE == 10 ? NULL : run
    };
    if (CASE == 7) return NULL;
    if (CASE == 8) return (const char *)&api + 1;
    return &api;
}
#endif
"#;

#[test]
fn loads_only_valid_provider_tables_and_reports_native_results() {
    let scratch = Scratch::new();
    let source = scratch.0.join("provider.c");
    fs::write(&source, PROVIDER).unwrap();
    let args = ["inspect".into(), "store".into(), "id".into()];
    let missing_library = scratch.0.join("missing.so");
    assert_eq!(dispatch(&args, &missing_library), ExitCode::FAILURE);
    let cases = [
        ("success", Ok(true)),
        ("native rejection", Ok(false)),
        ("missing product getter", Err(())),
        ("null product header", Err(())),
        ("misaligned product header", Err(())),
        ("incompatible product ABI", Err(())),
        ("missing maintenance getter", Err(())),
        ("null maintenance header", Err(())),
        ("misaligned maintenance header", Err(())),
        ("truncated maintenance descriptor", Err(())),
        ("missing maintenance callback", Err(())),
        ("null response data", Err(())),
        ("invalid response UTF-8", Err(())),
        ("empty response", Err(())),
    ];
    for (index, (name, expected)) in cases.into_iter().enumerate() {
        let library = scratch.0.join(format!("provider-{index}.so"));
        let output = Command::new("cc")
            .args([
                "-std=c11", "-Wall", "-Wextra", "-Werror", "-shared", "-fPIC",
            ])
            .arg(format!("-DCASE={index}"))
            .arg(&source)
            .arg("-o")
            .arg(&library)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "compile {name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(execute(&library, 1, b"{}"), expected, "{name}");
        let status = if expected == Ok(true) {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
        assert_eq!(dispatch(&args, &library), status, "{name}");
    }
}
