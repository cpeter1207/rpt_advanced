//! Hardware-free configuration and peer preparation from the matched USBRadioPlus product DSO.
mod lifecycle;
mod resolved;
pub use lifecycle::{NativeBindings, NativeStation, PreparedUpdate, UpdateStatus};
mod policy;
pub use policy::ControllerRadioPolicy;
mod peer;
mod peer_observation;
pub(crate) use peer::PeerOutputObserver;
#[cfg(test)]
pub(crate) use peer_observation::ProviderOutputMeasurement;
pub(crate) use peer_observation::{ProviderOutput, ProviderOutputState};
mod station;
mod template;
use crate::abi;
use libloading::Library;
pub use peer::{PreparedPeer, PreparedRole};
use resolved::Api as ResolvedApi;
pub use station::{PreparedStation, StationInspection};
use std::{
    ffi::{CStr, OsStr, c_char, c_void},
    fmt,
    mem::size_of,
    path::Path,
    ptr::{self, NonNull},
    sync::Arc,
};

// The matched header and runtime table must both advertise physical preparation ABI 1.
const _: () = assert!(abi::URP_NATIVE_PHYSICAL_PREPARATION_ABI_VERSION == 1);

/// Value-free preparation or lifecycle diagnostic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreparationError {
    /// Required library or entry point is absent.
    Unavailable,
    /// Provider ABI, identity, required operation or returned object is invalid.
    Incompatible,
    /// Requests or owned objects do not belong to the same loaded provider.
    DifferentProvider,
    /// The candidate has a different stable port identity.
    DifferentPort,
    /// A reversible physical update is still pending.
    UpdateInProgress,
    /// No physical update is awaiting acknowledgment.
    NoUpdate,
    /// The released station template cannot acquire this selected signal.
    Unsupported(&'static str),
    /// More settings or samples than the provider ABI accepts.
    Limit,
    /// Provider status and its optional synchronous field identifier.
    Rejected {
        /// Native status.
        status: i32,
        /// Static field token copied while the provider remains loaded.
        field: Option<String>,
    },
}
impl fmt::Display for PreparationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => f.write_str("radio preparation provider unavailable"),
            Self::Incompatible => f.write_str("incompatible radio preparation provider"),
            Self::DifferentProvider => f.write_str("radio owners belong to different providers"),
            Self::Unsupported(field) => write!(f, "radio capability unavailable for {field}"),
            Self::DifferentPort => f.write_str("radio candidate belongs to another port"),
            Self::UpdateInProgress => f.write_str("radio update already pending"),
            Self::NoUpdate => f.write_str("no radio update pending"),
            Self::Limit => f.write_str("radio preparation bound exceeded"),
            Self::Rejected {
                status,
                field: Some(name),
            } => write!(f, "radio provider rejected {name} ({status})"),
            Self::Rejected {
                status,
                field: None,
            } => write!(f, "radio provider returned status {status}"),
        }
    }
}
impl std::error::Error for PreparationError {}
type Result<T> = std::result::Result<T, PreparationError>;
const SETTINGS_BYTE_LIMIT: usize = 1_048_576;

fn settings_bytes(value: &serde_json::Value) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(value).map_err(|_| PreparationError::Limit)?;
    if bytes.len() > SETTINGS_BYTE_LIMIT {
        return Err(PreparationError::Limit);
    }
    Ok(bytes)
}

#[repr(C)]
struct Header {
    size: u32,
    version: u32,
    name: *const c_char,
}
/// Load a known getter from a retained, trusted library. Check common prefix before table access.
unsafe fn named<T>(library: &Library, getter: &[u8], name: &[u8]) -> Result<NonNull<T>> {
    // SAFETY: the caller supplies the known getter and C table from the matching SDK.
    let pointer = unsafe {
        library
            .get::<unsafe extern "C" fn() -> *mut T>(getter)
            .map_err(|_| PreparationError::Unavailable)?()
    };
    let pointer = NonNull::new(pointer).ok_or(PreparationError::Incompatible)?;
    // SAFETY: the trusted getter returns the common descriptor prefix.
    unsafe { validate_descriptor(pointer, name) }?;
    Ok(pointer)
}

/// Check the declared extent and identity before borrowing a complete SDK table.
unsafe fn validate_descriptor<T>(pointer: NonNull<T>, name: &[u8]) -> Result<()> {
    if !pointer.as_ptr().is_aligned() {
        return Err(PreparationError::Incompatible);
    }
    let head = pointer.cast::<Header>().as_ptr();
    // SAFETY: all provider descriptors expose size as the first uint32_t. Other fields
    // are inspected only once that size covers the entire expected descriptor.
    if unsafe { ptr::addr_of!((*head).size).read_unaligned() } < size_of::<T>() as u32 {
        return Err(PreparationError::Incompatible);
    }
    // SAFETY: these fields are part of the admitted immutable prefix.
    let (version, identity) = unsafe {
        (
            ptr::addr_of!((*head).version).read_unaligned(),
            ptr::addr_of!((*head).name).read_unaligned(),
        )
    };
    if version != 1 || identity.is_null() || unsafe { CStr::from_ptr(identity) }.to_bytes() != name
    {
        return Err(PreparationError::Incompatible);
    }
    Ok(())
}
pub(super) fn succeeded(status: i32) -> Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(PreparationError::Rejected {
            status,
            field: None,
        })
    }
}
fn equivalent(status: i32, flag: u32) -> Result<bool> {
    succeeded(status)?;
    match flag {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(PreparationError::Incompatible),
    }
}
fn owned<T>(status: i32, pointer: *mut T, field: Option<String>) -> Result<NonNull<T>> {
    if status != 0 {
        return Err(PreparationError::Rejected { status, field });
    }
    NonNull::new(pointer).ok_or(PreparationError::Incompatible)
}
unsafe extern "C" fn diagnostic(context: *mut c_void, bytes: *const u8, count: u32) {
    if context.is_null() || bytes.is_null() || count == 0 || count > 96 {
        return;
    }
    // SAFETY: preparation lends one static ASCII field and our Option<String> for this call.
    let s = unsafe { std::slice::from_raw_parts(bytes, count as usize) };
    if s.iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
    {
        let field = s.iter().copied().map(char::from).collect();
        unsafe { *context.cast::<Option<String>>() = Some(field) }
    }
}
struct Product {
    product: NonNull<abi::UrpAstDescriptor>,
    resolved: ResolvedApi,
    station: NonNull<abi::UrpPreparationDescriptor>,
    link: NonNull<abi::UrpLinkPreparationDescriptor>,
    _library: Library,
    #[cfg(test)]
    _fixture_descriptor: Option<Box<abi::UrpAstDescriptor>>,
    #[cfg(test)]
    _fixture_roles: Option<Box<abi::UrpLinkPreparationDescriptor>>,
}
// SAFETY: all three admitted tables are immutable for the full lifetime of the retained DSO.
// Mutable native objects are accessed through their individually owned, serialized handles.
unsafe impl Send for Product {}
unsafe impl Sync for Product {}
impl Product {
    fn ordinary(&self) -> &abi::UrpAstDescriptor {
        // SAFETY: the complete immutable descriptor and its DSO outlive this borrow.
        unsafe { self.product.as_ref() }
    }
    fn roles(&self) -> &abi::UrpLinkPreparationDescriptor {
        // SAFETY: the complete immutable descriptor and its DSO outlive this borrow.
        unsafe { self.link.as_ref() }
    }
    fn stations(&self) -> &abi::UrpPreparationDescriptor {
        // SAFETY: the complete immutable descriptor and its DSO outlive this borrow.
        unsafe { self.station.as_ref() }
    }
    fn same(&self, other: &Self) -> Result<()> {
        if self.product == other.product {
            Ok(())
        } else {
            Err(PreparationError::DifferentProvider)
        }
    }
}
fn validate_required_operations(
    o: &abi::UrpAstDescriptor,
    l: &abi::UrpLinkPreparationDescriptor,
    s: &abi::UrpPreparationDescriptor,
) -> Result<()> {
    if [
        o.link_process.is_none(),
        o.link_destroy.is_none(),
        o.link_observe.is_none(),
        o.native_destroy.is_none(),
        o.native_begin_update.is_none(),
        o.native_accept_update.is_none(),
        o.native_finish_update.is_none(),
        o.native_destroy_update.is_none(),
        l.prepare.is_none(),
        l.equal.is_none(),
        l.link_prepare.is_none(),
        l.destroy.is_none(),
        s.prepare.is_none(),
        s.equal.is_none(),
        s.create.is_none(),
        s.prepare_update.is_none(),
        s.link_prepare.is_none(),
    ]
    .contains(&true)
    {
        return Err(PreparationError::Incompatible);
    }
    Ok(())
}

/// Control-thread owner of validated product, station-preparation and peer-role capabilities.
#[derive(Clone)]
pub struct RadioPreparationApi {
    product: Arc<Product>,
}
impl RadioPreparationApi {
    /// Load the fixed release SONAME and validate every operation before preparing any object.
    pub fn open() -> Result<Self> {
        // SAFETY: this is the trusted native release SONAME in the normal product loader path.
        unsafe { Self::open_library(OsStr::new("libusbradioplus_product.so.1")) }
    }
    /// Load a selected release from a trusted installation or fixture directory.
    ///
    /// # Safety
    /// The path must identify a trusted product DSO exposing the published C SDK.
    pub unsafe fn open_at(path: &Path) -> Result<Self> {
        // SAFETY: the caller guarantees the library and native API contracts.
        unsafe { Self::open_library(path.as_os_str()) }
    }
    unsafe fn open_library(path: &OsStr) -> Result<Self> {
        // SAFETY: all three immutable getters are loaded from the very same trusted DSO.
        let library = unsafe { Library::new(path) }.map_err(|_| PreparationError::Unavailable)?;
        let (product, station, link) = unsafe {
            (
                named(
                    &library,
                    b"usbradioplus_product_descriptor_v1\0",
                    b"usbradioplus.product1",
                )?,
                named(
                    &library,
                    b"usbradioplus_physical_preparation_descriptor\0",
                    b"usbradioplus.physical-preparation1",
                )?,
                named(
                    &library,
                    b"usbradioplus_link_preparation_descriptor\0",
                    b"usbradioplus.link-preparation1",
                )?,
            )
        };
        // SAFETY: named admitted the immutable descriptor from the retained library.
        let resolved = unsafe { ResolvedApi::from_descriptor(product.as_ptr()) }
            .map_err(|_| PreparationError::Incompatible)?;
        let p = Product {
            product,
            resolved,
            station,
            link,
            _library: library,
            #[cfg(test)]
            _fixture_descriptor: None,
            #[cfg(test)]
            _fixture_roles: None,
        };
        validate_required_operations(p.ordinary(), p.roles(), p.stations())?;
        Ok(Self {
            product: Arc::new(p),
        })
    }
}

/// Build the ordinary typed graph with a retained SDK descriptor containing test callbacks.
///
/// # Safety
/// The substituted callbacks and factory must follow the selected operation's
/// exact ABI and transfer a unique context whose lifetime extends through destroy.
#[cfg(test)]
pub(crate) unsafe fn fixture_native_peer(
    rate: u32,
    configure: impl FnOnce(&mut abi::UrpAstDescriptor),
    prepare: impl FnOnce(*const c_void, *mut *mut c_void) -> i32,
) -> Result<PreparedPeer> {
    let api =
        unsafe { RadioPreparationApi::fixture_descriptors(|ordinary, _| configure(ordinary)) }?;
    PreparedPeer::create(api.product, rate, prepare)
}

#[cfg(test)]
impl RadioPreparationApi {
    /// Keep the descriptor copies and their original DSO alive for all resulting roles and peers.
    ///
    /// # Safety
    /// Replacements must implement the selected SDK operations and handle lifetimes.
    pub(crate) unsafe fn fixture_descriptors(
        configure: impl FnOnce(&mut abi::UrpAstDescriptor, &mut abi::UrpLinkPreparationDescriptor),
    ) -> Result<Self> {
        let mut api = Self::open()?;
        let product = Arc::get_mut(&mut api.product).expect("new provider has one owner");
        let mut ordinary = Box::new(*product.ordinary());
        let mut roles = Box::new(*product.roles());
        configure(&mut ordinary, &mut roles);
        validate_required_operations(&ordinary, &roles, product.stations())?;
        // SAFETY: the fixture owns this complete SDK table and its callbacks.
        product.resolved = unsafe { ResolvedApi::from_descriptor(ordinary.as_ref()) }
            .map_err(|_| PreparationError::Incompatible)?;
        product.product = NonNull::from(ordinary.as_mut());
        product.link = NonNull::from(roles.as_mut());
        product._fixture_descriptor = Some(ordinary);
        product._fixture_roles = Some(roles);
        Ok(api)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_settings_limit_counts_the_encoded_json_bytes() {
        // Quotes, object punctuation and escaped text all occupy space in the SDK request.
        let empty = serde_json::json!({"device": ""});
        let overhead = settings_bytes(&empty).unwrap().len();
        let mut text = "x".repeat(SETTINGS_BYTE_LIMIT - overhead - 2);
        text.push('\n');
        let mut settings = serde_json::json!({"device": text});
        assert_eq!(
            settings_bytes(&settings).unwrap().len(),
            SETTINGS_BYTE_LIMIT
        );
        text.push('x');
        settings["device"] = serde_json::json!(text);
        assert_eq!(settings_bytes(&settings), Err(PreparationError::Limit));
    }

    #[test]
    fn preparation_requires_native_operations_but_allows_optional_callbacks_to_be_absent() {
        // SAFETY: the copies retain the released SDK and only omit callbacks.
        let required = unsafe {
            RadioPreparationApi::fixture_descriptors(|ordinary, _| {
                ordinary.link_observe = None;
            })
        };
        assert!(matches!(required, Err(PreparationError::Incompatible)));

        // SAFETY: optional float processing and the owned observer can both be absent.
        let optional = unsafe {
            RadioPreparationApi::fixture_descriptors(|ordinary, _| {
                ordinary.link_process_f32 = None;
                ordinary.link_observer_create = None;
            })
        }
        .unwrap();
        assert!(optional.product.ordinary().link_process_f32.is_none());
        assert!(optional.product.ordinary().link_observer_create.is_none());
    }

    #[test]
    fn preparation_rejects_incompatible_native_descriptor_metadata() {
        let api = RadioPreparationApi::open().unwrap();
        let mut released = *api.product.ordinary();
        let expected = b"usbradioplus.product1";
        let offset = ptr::from_mut(&mut released).cast::<u8>().wrapping_add(1);
        let misaligned = NonNull::new(offset.cast::<abi::UrpAstDescriptor>()).unwrap();
        // SAFETY: the pointer is backed by this live table. Alignment must be checked before access.
        assert_eq!(
            unsafe { validate_descriptor(misaligned, expected) },
            Err(PreparationError::Incompatible)
        );
        let earlier_size = std::mem::offset_of!(abi::UrpAstDescriptor, link_observer_create) as u32;
        for (size, version, name) in [
            (earlier_size, released.abi_version, released.capability_name),
            (
                released.struct_size,
                released.abi_version + 1,
                released.capability_name,
            ),
            (released.struct_size, released.abi_version, ptr::null()),
            (
                released.struct_size,
                released.abi_version,
                c"usbradioplus.physical-preparation1".as_ptr(),
            ),
        ] {
            let mut table = abi::UrpAstDescriptor {
                struct_size: size,
                abi_version: version,
                capability_name: name,
                ..released
            };
            // SAFETY: the complete typed copy and both capability strings remain live.
            let result = unsafe { validate_descriptor(NonNull::from(&mut table), expected) };
            assert_eq!(result, Err(PreparationError::Incompatible));
        }
    }

    #[test]
    fn peer_preparation_refuses_unavailable_ffmpeg_descriptor() {
        use std::{env, fs, process::Command};

        const SELECTOR: &str =
            "configuration_radio::tests::peer_preparation_refuses_unavailable_ffmpeg_descriptor";
        const REFUSAL: &str = "RPTADV_TEST_PEER_FFMPEG_DESCRIPTOR_REFUSAL";
        if env::var_os(REFUSAL).is_some() {
            let api = RadioPreparationApi::open().unwrap();
            let role = api.prepare_link(None).unwrap();
            assert!(matches!(
                role.prepare_peer(8_000, 160),
                Err(PreparationError::Incompatible)
            ));
            assert!(role.equivalent(&api.prepare_link(None).unwrap()).unwrap());
            return;
        }

        let directory = env::temp_dir().join(format!(
            "rpt-peer-ffmpeg-refusal-{}",
            rptadv_peer_support::working_files::transaction::new_identity().unwrap()
        ));
        fs::create_dir(&directory).unwrap();
        let source = directory.join("ffmpeg.c");
        let provider = directory.join("librptadv_ffmpeg_adapter.so.1");
        fs::write(
            &source,
            "void *rptadv_ffmpeg_adapter_descriptor(void) { return 0; }\n",
        )
        .unwrap();
        let compile = Command::new("cc")
            .args(["-shared", "-fPIC"])
            .arg(&source)
            .arg("-o")
            .arg(&provider)
            .output()
            .unwrap();
        assert!(
            compile.status.success(),
            "{}",
            String::from_utf8_lossy(&compile.stderr)
        );

        // Select the disposable descriptor before loading the released radio role.
        let prior = env::var_os("LD_LIBRARY_PATH").unwrap_or_default();
        let paths = env::join_paths(
            std::iter::once(directory.clone())
                .chain(env::split_paths(&prior).filter(|path| !path.as_os_str().is_empty())),
        )
        .unwrap();
        let child = Command::new(env::current_exe().unwrap())
            .args(["--exact", SELECTOR])
            .env("LD_LIBRARY_PATH", paths)
            .env(REFUSAL, "1")
            .output()
            .unwrap();
        fs::remove_dir_all(directory).unwrap();
        let output = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && output.contains("1 passed; 0 failed"),
            "{output}\n{}",
            String::from_utf8_lossy(&child.stderr)
        );
    }

    #[test]
    fn native_equivalence_accepts_only_the_published_boolean_values() {
        assert_eq!(equivalent(0, 0), Ok(false));
        assert_eq!(equivalent(0, 1), Ok(true));
        assert_eq!(equivalent(0, 2), Err(PreparationError::Incompatible));
        assert_eq!(
            equivalent(-2, 1),
            Err(PreparationError::Rejected {
                status: -2,
                field: None
            })
        );
    }

    #[test]
    fn provider_diagnostics_keep_only_static_field_tokens() {
        let mut reported: Option<String> = None;
        let context = ptr::from_mut(&mut reported).cast();
        let field = b"rx_2";

        // All nonnull pointers use live storage for the full supplied extent.
        unsafe {
            diagnostic(ptr::null_mut(), field.as_ptr(), field.len() as u32);
            diagnostic(context, ptr::null(), 4);
            diagnostic(context, field.as_ptr(), 0);
            let too_long = [b'a'; 97];
            diagnostic(context, too_long.as_ptr(), too_long.len() as u32);
            diagnostic(context, b"Input".as_ptr(), 5);
            diagnostic(context, b"rx\nnote".as_ptr(), 7);
        }
        assert_eq!(reported, None);
        let context = ptr::from_mut(&mut reported).cast();
        unsafe { diagnostic(context, field.as_ptr(), field.len() as u32) };
        assert_eq!(reported.as_deref(), Some("rx_2"));
    }

    #[test]
    fn preparation_errors_report_actionable_diagnostics() {
        for (error, message) in [
            (
                PreparationError::Unavailable,
                "radio preparation provider unavailable",
            ),
            (
                PreparationError::Incompatible,
                "incompatible radio preparation provider",
            ),
            (
                PreparationError::DifferentProvider,
                "radio owners belong to different providers",
            ),
            (
                PreparationError::Unsupported("ptt_source"),
                "radio capability unavailable for ptt_source",
            ),
            (
                PreparationError::DifferentPort,
                "radio candidate belongs to another port",
            ),
            (
                PreparationError::UpdateInProgress,
                "radio update already pending",
            ),
            (PreparationError::NoUpdate, "no radio update pending"),
            (PreparationError::Limit, "radio preparation bound exceeded"),
            (
                PreparationError::Rejected {
                    status: -1,
                    field: Some("rx_2".into()),
                },
                "radio provider rejected rx_2 (-1)",
            ),
            (
                PreparationError::Rejected {
                    status: -2,
                    field: None,
                },
                "radio provider returned status -2",
            ),
        ] {
            assert_eq!(error.to_string(), message);
        }
    }
}
