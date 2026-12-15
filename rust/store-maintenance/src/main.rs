//! Thin local client of the checked versioned dynamic product maintenance boundary.
#![deny(warnings)]
use libloading::Library;
use serde_json::{Value, json};
use std::{
    ffi::{c_char, c_void},
    path::Path,
    process::ExitCode,
};

const RESPONSE_LIMIT: usize = 64 * 1024;
const REQUEST_LIMIT: usize = 64 * 1024;

#[repr(C)]
#[derive(Clone, Copy)]
struct Header {
    size: u32,
    abi: u32,
    capability: [u8; 16],
}
type Sink = unsafe extern "C" fn(*mut c_void, *const c_char, usize);
type Run = unsafe extern "C" fn(u32, *const c_char, usize, Option<Sink>, *mut c_void) -> i32;
#[repr(C)]
struct Descriptor {
    header: Header,
    run: Option<Run>,
}
fn product_valid(header: &Header) -> bool {
    header.size == 96 && header.abi == 8 && header.capability == *b"rptadv.prod8\0\0\0\0"
}
fn maintenance_header_valid(header: &Header) -> bool {
    header.size as usize == std::mem::size_of::<Descriptor>()
        && header.abi == 1
        && header.capability == *b"rptadv.store1\0\0\0"
}
unsafe fn maintenance_run(api: *const Descriptor) -> Result<Run, ()> {
    if api.is_null()
        || !api.is_aligned()
        || !maintenance_header_valid(unsafe { &*api.cast::<Header>() })
    {
        return Err(());
    }
    // The complete-size prefix was checked before borrowing the function-pointer tail.
    unsafe { &*api }.run.ok_or(())
}
fn request(args: &[String]) -> Result<(u32, Vec<u8>), ()> {
    if args.len() < 3 {
        return Err(());
    }
    let mut value = json!({"store_root":args[1],"store_uuid":args[2]});
    let expected = |text: &str| {
        if text == "none" {
            Value::Null
        } else {
            json!(text)
        }
    };
    let operation = match (args[0].as_str(), args.len()) {
        ("init", 4) => {
            value["write_key_id"] = json!(args[3]);
            7
        }
        ("inspect", 3) => 1,
        ("gc", 4) => {
            value["expected_state_sha256"] = expected(&args[3]);
            2
        }
        ("backup", 4) => {
            value["other_root"] = json!(args[3]);
            3
        }
        ("restore", 7) => {
            value["other_root"] = json!(args[3]);
            value["write_key_id"] = json!(args[4]);
            value["expected_state_sha256"] = expected(&args[5]);
            value["working_sha256"] = json!(args[6]);
            4
        }
        ("verify-restore", 4) => {
            value["write_key_id"] = json!(args[3]);
            8
        }
        ("rotate", 6) => {
            value["write_key_id"] = json!(args[3]);
            value["new_key_id"] = json!(args[4]);
            value["expected_state_sha256"] = expected(&args[5]);
            5
        }
        ("retain", 6) => {
            value["expected_state_sha256"] = expected(&args[3]);
            value["write_key_id"] = json!(args[4]);
            value["retained_recovery"] = serde_json::from_str(&args[5]).map_err(|_| ())?;
            6
        }
        _ => return Err(()),
    };
    let bytes = value.to_string().into_bytes();
    if bytes.len() > REQUEST_LIMIT {
        return Err(());
    }
    Ok((operation, bytes))
}
struct Output {
    bytes: Vec<u8>,
    invalid: bool,
}
unsafe extern "C" fn output(context: *mut c_void, bytes: *const c_char, length: usize) {
    // This callback is invoked synchronously with our live Output as its context.
    let output = unsafe { &mut *context.cast::<Output>() };
    // Only this callback appends bytes, so the accumulated length is already within the limit.
    let remaining = RESPONSE_LIMIT - output.bytes.len();
    if bytes.is_null() || length > remaining || output.bytes.try_reserve(length).is_err() {
        output.invalid = true;
        return;
    }
    // The checked product owns this borrowed readable result span for this call.
    output
        .bytes
        .extend_from_slice(unsafe { std::slice::from_raw_parts(bytes.cast::<u8>(), length) });
}
fn execute(path: &Path, operation: u32, request: &[u8]) -> Result<bool, ()> {
    // Only the installed/private versioned product is loaded; it must obey its getter ABI.
    let library = unsafe { Library::new(path) }.map_err(|_| ())?;
    let product = unsafe {
        library.get::<unsafe extern "C" fn() -> *const Header>(b"rptadv_product_descriptor_v1\0")
    }
    .map_err(|_| ())?;
    let product = unsafe { product() };
    if product.is_null() || !product.is_aligned() || !product_valid(unsafe { &*product }) {
        return Err(());
    }
    let getter = unsafe {
        library.get::<unsafe extern "C" fn() -> *const Descriptor>(
            b"rptadv_product_store_maintenance_descriptor_v1\0",
        )
    }
    .map_err(|_| ())?;
    let run = unsafe { maintenance_run(getter()) }?;
    let mut result = Output {
        bytes: Vec::new(),
        invalid: false,
    };
    // Retain the DSO and caller buffers through the synchronous versioned callback.
    let status = unsafe {
        run(
            operation,
            request.as_ptr().cast::<c_char>(),
            request.len(),
            Some(output),
            (&mut result as *mut Output).cast::<c_void>(),
        )
    };
    if result.invalid {
        return Err(());
    }
    let text = String::from_utf8(result.bytes).map_err(|_| ())?;
    if text.is_empty() {
        return Err(());
    }
    println!("{text}");
    Ok(status == 0)
}
fn dispatch(args: &[String], path: &Path) -> ExitCode {
    let result = request(args).and_then(|(operation, bytes)| execute(path, operation, &bytes));
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(()) => {
            eprintln!(
                "Protected-store command unavailable or invalid. Use init ROOT UUID KEY_ID; inspect ROOT UUID; gc ROOT UUID STATE; backup ROOT UUID DEST; verify-restore BACKUP UUID KEY_ID; restore ROOT UUID BACKUP KEY_ID STATE_OR_none WORKING_OR_empty; rotate ROOT UUID OLD_KEY_ID NEW_KEY_ID STATE; retain ROOT UUID STATE KEY_ID ROOTS_JSON."
            );
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let path = Path::new(env!("RPT_ADVANCED_LIBDIR")).join("librptadv_product.so.3");
    dispatch(&args, &path)
}

#[cfg(test)]
mod provider_tests;

#[cfg(test)]
mod tests {
    use super::*;
    unsafe extern "C" fn run(
        _: u32,
        _: *const c_char,
        _: usize,
        _: Option<Sink>,
        _: *mut c_void,
    ) -> i32 {
        0
    }
    #[test]
    fn optional_boundary_requires_complete_exact_versioned_table() {
        let mut api = Descriptor {
            header: Header {
                size: 32,
                abi: 1,
                capability: *b"rptadv.store1\0\0\0",
            },
            run: Some(run),
        };
        assert!(unsafe { maintenance_run(&api) }.is_ok());
        api.header.size = 24;
        assert!(unsafe { maintenance_run(&api) }.is_err());
        api.header.size = 32;
        api.header.abi = 2;
        assert!(unsafe { maintenance_run(&api) }.is_err());
        api.header.abi = 1;
        api.header.capability[0] = 0;
        assert!(unsafe { maintenance_run(&api) }.is_err());
        api.header.capability = *b"rptadv.store1\0\0\0";
        api.run = None;
        assert!(unsafe { maintenance_run(&api) }.is_err());
    }
    #[test]
    fn validates_current_product_and_rejects_previous_or_malformed_headers() {
        let current = Header {
            size: 96,
            abi: 8,
            capability: *b"rptadv.prod8\0\0\0\0",
        };
        assert!(product_valid(&current));
        for previous_or_malformed in [
            Header {
                size: 128,
                abi: 7,
                capability: *b"rptadv.prod7\0\0\0\0",
            },
            Header {
                size: 88,
                ..current
            },
            Header {
                size: 104,
                ..current
            },
            Header { abi: 7, ..current },
            Header {
                capability: [0; 16],
                ..current
            },
        ] {
            assert!(!product_valid(&previous_or_malformed));
        }
    }

    #[test]
    fn maintenance_commands_encode_their_distinct_preconditions() {
        for (words, expected_operation, fields) in [
            (
                &["init", "store", "id", "key"][..],
                7,
                json!({"write_key_id":"key"}),
            ),
            (&["inspect", "store", "id"], 1, json!({})),
            (
                &["gc", "store", "id", "none"],
                2,
                json!({"expected_state_sha256":null}),
            ),
            (
                &["backup", "store", "id", "backup"],
                3,
                json!({"other_root":"backup"}),
            ),
            (
                &[
                    "restore", "store", "id", "backup", "key", "state", "working",
                ],
                4,
                json!({"other_root":"backup","write_key_id":"key","expected_state_sha256":"state","working_sha256":"working"}),
            ),
            (
                &["verify-restore", "store", "id", "key"],
                8,
                json!({"write_key_id":"key"}),
            ),
            (
                &["rotate", "store", "id", "current", "next", "state"],
                5,
                json!({"write_key_id":"current","new_key_id":"next","expected_state_sha256":"state"}),
            ),
            (
                &["retain", "store", "id", "state", "key", "[]"],
                6,
                json!({"write_key_id":"key","expected_state_sha256":"state","retained_recovery":[]}),
            ),
        ] {
            let (operation, bytes) =
                request(&words.iter().map(|word| (*word).into()).collect::<Vec<_>>()).unwrap();
            let mut expected = json!({"store_root":"store","store_uuid":"id"});
            expected
                .as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            assert_eq!(operation, expected_operation, "{words:?}");
            assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);
        }
    }

    #[test]
    fn malformed_and_oversized_requests_are_rejected_before_loading_the_provider() {
        for words in [
            &["inspect", "store"][..],
            &["unsupported", "store", "id"],
            &["inspect", "store", "id", "extra"],
            &["verify-restore", "store", "id"],
            &["verify-restore", "store", "id", "key", "extra"],
            &["retain", "store", "id", "state", "key", "["],
        ] {
            let args = words.iter().map(|word| (*word).into()).collect::<Vec<_>>();
            assert_eq!(request(&args), Err(()), "{words:?}");
        }
        assert_eq!(
            request(&["inspect".into(), "x".repeat(64 * 1024), "id".into()]),
            Err(())
        );
    }

    #[test]
    fn provider_output_checks_the_entire_response_before_reading_a_chunk() {
        let mut result = Output {
            bytes: Vec::new(),
            invalid: false,
        };
        let context = (&mut result as *mut Output).cast::<c_void>();
        let chunk = vec![b'x'; 32 * 1024];
        // Both chunks fit exactly. Reusing that span for an extra byte must not advance the output.
        unsafe {
            output(context, chunk.as_ptr().cast(), chunk.len());
            output(context, chunk.as_ptr().cast(), chunk.len());
            output(context, chunk.as_ptr().cast(), 1);
        }
        assert_eq!(result.bytes.len(), 64 * 1024);
        assert!(result.bytes.iter().all(|&byte| byte == b'x'));
        assert!(result.invalid);

        let mut result = Output {
            bytes: Vec::new(),
            invalid: false,
        };
        let context = (&mut result as *mut Output).cast::<c_void>();
        // A null pointer must be rejected even for an empty chunk.
        unsafe { output(context, std::ptr::null(), 0) };
        assert!(result.bytes.is_empty());
        assert!(result.invalid);
    }
}
