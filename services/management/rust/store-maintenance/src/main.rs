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
mod tests;
