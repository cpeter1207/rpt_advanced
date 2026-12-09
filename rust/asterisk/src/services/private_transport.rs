//! Concrete host context and unique peer ownership for the shared private transports.
use super::*;
use rptadv_private_phone_host::{
    calls::PrivateCall,
    frontend::{self, Frontend},
    selection::{NativePaths, PhoneHost},
};
struct Adapter;
unsafe impl Frontend for Adapter {
    unsafe fn host<'a>(ctx: *mut c_void) -> Option<&'a PhoneHost> {
        unsafe { ctx.cast::<HostContext>().as_ref() }?
            .phone
            .as_ref()
    }
    unsafe fn call<'a>(peer: *mut c_void) -> Option<&'a PrivateCall> {
        if let HostPeer::Phone(call) = unsafe { peer.cast::<PeerHandle>().as_ref() }? {
            Some(call)
        } else {
            None
        }
    }
    fn wrap(call: PrivateCall) -> *mut c_void {
        Box::into_raw(Box::new(PeerHandle::Phone(call))).cast()
    }
    unsafe fn discard(peer: *mut c_void) {
        unsafe { drop(Box::from_raw(peer.cast::<PeerHandle>())) };
    }
}
static OPERATIONS: rptadv_private_phone_host::abi::rptadv_phone_provider_v2 =
    frontend::operations::<Adapter>();
impl HostServicesOwner {
    pub(crate) fn install_private(&mut self, product: &ffi::rptadv_product_descriptor_v1) {
        let (Some(authorize), Some(incoming)) = (product.authorize_incoming, product.incoming)
        else {
            return;
        };
        let directory = std::path::Path::new(env!("RPT_ADVANCED_LIBDIR"));
        let paths = NativePaths {
            sip: directory.join("librptadv_sip_adapter.so.2"),
            jitter: directory.join("librptadv_jitter_adapter.so.1"),
            iax: "librptadviax2.so.2".into(),
            g711: "librptadv_codec_g711.so.1".into(),
        };
        let deliver = Arc::new(move |call| {
            frontend::incoming::<Adapter>(
                call,
                |req, raw| unsafe { authorize(req.cast(), raw) },
                |req, raw| unsafe { incoming(req.cast(), raw) },
            )
        });
        self.context.phone = Some(PhoneHost::new(paths, deliver));
        self.descriptor.phone_provider = std::ptr::from_ref(&OPERATIONS).cast();
    }
    pub(crate) fn private_stopped(&self) -> bool {
        self.context
            .phone
            .as_ref()
            .is_none_or(|host| host.stop_within(std::time::Duration::from_secs(2)) == Ok(true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installing_phone_requires_both_product_callbacks() {
        // SAFETY: the unfilled ABI callbacks and fields are nullable pointers and scalars.
        let product: ffi::rptadv_product_descriptor_v1 = unsafe { std::mem::zeroed() };
        let mut host = HostServicesOwner::new();
        host.install_private(&product);
        assert!(host.descriptor().phone_provider.is_null());
        assert!(host.private_stopped());
    }

    #[test]
    fn private_transport_refuses_an_ordinary_iax_channel() {
        crate::fixture::reset();
        let peer = PeerIo::dial(c"radio@host/200", c"100", 8, || true).unwrap();
        let raw = into_raw(peer, "1000", "2000");
        // SAFETY: raw owns a live IAX member of the common frontend enum.
        assert!(unsafe { Adapter::call(raw) }.is_none());
        unsafe { peer_destroy(ptr::null_mut(), raw) };
        crate::fixture::host(|state| state.clean());
    }
}
