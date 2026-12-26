//! The media library owns immutable Fluent objects. Its linked descriptors
//! and function pointers live at least as long as the controller.
use super::{CatalogError, MessageArgument, MessageForms};
use std::{collections::BTreeMap, ffi::c_void, ptr, slice, sync::OnceLock};

#[allow(warnings, missing_docs, clippy::all)]
pub(super) mod ffi {
    include!(concat!(env!("OUT_DIR"), "/catalog.rs"));
}
use ffi::*;

pub(super) struct Api {
    pub catalog: &'static rptadv_media_catalog_descriptor,
    pub projection: &'static rptadv_media_projection_descriptor,
}

// Read only the advertised prefix before borrowing a complete descriptor.
macro_rules! descriptor {
    ($name:ident, $table:ty, $id:expr, $($slot:ident),+) => {
        unsafe fn $name<'a>(raw: *const $table) -> Result<&'a $table, CatalogError> {
            if raw.is_null()
                || unsafe { ptr::addr_of!((*raw).struct_size).read() } < size_of::<$table>() as u32
            {
                return Err(CatalogError::InvalidMessage);
            }
            // SAFETY: the library lends all advertised bytes until unload.
            let table = unsafe { &*raw };
            if table.abi_version != 1
                || table.capability != *$id
                || [$(table.$slot.is_some()),+].contains(&false)
            {
                return Err(CatalogError::InvalidMessage);
            }
            Ok(table)
        }
    };
}
descriptor!(
    catalog,
    rptadv_media_catalog_descriptor,
    b"rptadv.catalog\0\0",
    capture,
    release,
    prepare,
    from_sources,
    destroy,
    inspect,
    warning,
    format,
    format_bounded_attributes
);
descriptor!(
    projection,
    rptadv_media_projection_descriptor,
    b"rptadv.project\0\0",
    parse,
    release_pattern,
    parts,
    project,
    inspect,
    compile,
    release_fragment,
    render,
    fragment_eq,
    warmup,
    clone_pattern,
    pattern_eq
);

pub(super) fn api() -> Result<&'static Api, CatalogError> {
    static API: OnceLock<Result<Api, CatalogError>> = OnceLock::new();
    API.get_or_init(|| {
        // SAFETY: both getters return static immutable descriptors in this linked DSO.
        unsafe {
            Ok(Api {
                catalog: catalog(rptadv_media_catalog_descriptor_v1())?,
                projection: projection(rptadv_media_projection_descriptor_v1())?,
            })
        }
    })
    .as_ref()
    .map_err(|error| *error)
}

pub(super) fn check(code: i32) -> Result<(), CatalogError> {
    match code {
        RPTADV_CATALOG_OK => Ok(()),
        RPTADV_CATALOG_TOO_LONG => Err(CatalogError::OutputTooLong),
        RPTADV_CATALOG_INVALID_ENGLISH => Err(CatalogError::InvalidEnglish),
        _ => Err(CatalogError::InvalidMessage),
    }
}

type Release = unsafe extern "C" fn(*mut c_void);

pub(super) struct Handle {
    raw: *mut c_void,
    release: Release,
}

// SAFETY: a published v1 object is immutable. Ownership transfer for projection
// requires exclusive access. The last owner waits for all borrows before release.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Handle {
    pub fn acquire(
        release: Release,
        create: impl FnOnce(*mut *mut c_void) -> i32,
    ) -> Result<Self, CatalogError> {
        let mut handle = Self {
            raw: ptr::null_mut(),
            release,
        };
        handle.replace(create)?;
        Ok(handle)
    }

    pub fn replace(
        &mut self,
        operation: impl FnOnce(*mut *mut c_void) -> i32,
    ) -> Result<(), CatalogError> {
        check(operation(&mut self.raw))?;
        if self.raw.is_null() {
            return Err(CatalogError::InvalidMessage);
        }
        Ok(())
    }

    pub fn ptr(&self) -> *const c_void {
        self.raw
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: every owned handle has its matching destructor, which accepts
        // null even after project consumed the original candidate on failure.
        unsafe { (self.release)(self.raw) }
    }
}

pub(super) fn view(text: &str) -> rptadv_catalog_text {
    rptadv_catalog_text {
        data: text.as_ptr(),
        len: text.len(),
    }
}

// SAFETY: the caller supplies a live, borrowed UTF-8 provider span.
pub(super) unsafe fn copy(text: rptadv_catalog_text) -> String {
    if text.len == 0 {
        return String::new();
    }
    // SAFETY: nonempty spans use one allocation and are valid until callback return.
    unsafe { std::str::from_utf8_unchecked(slice::from_raw_parts(text.data, text.len)) }.to_owned()
}

pub(super) fn arguments(input: &BTreeMap<String, MessageArgument>) -> Vec<rptadv_catalog_argument> {
    input
        .iter()
        .map(|(name, value)| {
            let mut arg = rptadv_catalog_argument {
                name: view(name),
                ..Default::default()
            };
            match value {
                MessageArgument::Forms(forms) => {
                    arg.kind = RPTADV_CATALOG_FORMS;
                    arg.forms = rptadv_catalog_forms {
                        text: view(&forms.text),
                        tts: view(&forms.tts),
                        morse: view(&forms.morse),
                    };
                }
                MessageArgument::Number(value) => {
                    arg.kind = RPTADV_CATALOG_NUMBER;
                    arg.number = *value;
                }
            }
            arg
        })
        .collect()
}

pub(super) fn render(
    call: impl FnOnce(rptadv_catalog_sink, *mut c_void) -> i32,
) -> Result<MessageForms, CatalogError> {
    unsafe extern "C" fn receive(context: *mut c_void, forms: rptadv_catalog_forms) {
        // SAFETY: only this synchronous call writes the result. Copy every
        // borrowed string before returning control to the renderer.
        unsafe {
            *context.cast::<Option<MessageForms>>() = Some(MessageForms {
                text: copy(forms.text),
                tts: copy(forms.tts),
                morse: copy(forms.morse),
            });
        }
    }
    let mut result = None;
    check(call(Some(receive), ptr::from_mut(&mut result).cast()))?;
    result.ok_or(CatalogError::InvalidMessage)
}

pub(super) type Format = unsafe extern "C" fn(
    *const c_void,
    rptadv_catalog_text,
    *const rptadv_catalog_argument,
    usize,
    rptadv_catalog_sink,
    *mut c_void,
) -> i32;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_truncated_and_incompatible_tables_fail_before_use() {
        let api = api().unwrap();
        macro_rules! reject {
            ($table:ident, $operation:ident) => {{
                // SAFETY: the copied table is live for each validation. A null
                // pointer represents an unavailable descriptor.
                unsafe {
                    assert!($table(ptr::null()).is_err());
                    let mut copy = *api.$table;
                    copy.struct_size -= 1;
                    assert!($table(&copy).is_err());
                    copy = *api.$table;
                    copy.abi_version += 1;
                    assert!($table(&copy).is_err());
                    copy = *api.$table;
                    copy.capability[15] = 1;
                    assert!($table(&copy).is_err());
                    copy = *api.$table;
                    copy.$operation = None;
                    assert!($table(&copy).is_err());
                }
            }};
        }
        reject!(catalog, format_bounded_attributes);
        reject!(projection, clone_pattern);
    }

    #[test]
    fn successful_calls_must_supply_the_object_or_rendered_forms() {
        let release = api().unwrap().catalog.destroy.unwrap();
        assert!(Handle::acquire(release, |_| RPTADV_CATALOG_OK).is_err());
        assert_eq!(
            render(|_, _| RPTADV_CATALOG_OK),
            Err(CatalogError::InvalidMessage)
        );
        assert_eq!(
            check(RPTADV_CATALOG_INVALID_ENGLISH),
            Err(CatalogError::InvalidEnglish)
        );
        assert_eq!(
            check(RPTADV_CATALOG_TOO_LONG),
            Err(CatalogError::OutputTooLong)
        );
    }
}
