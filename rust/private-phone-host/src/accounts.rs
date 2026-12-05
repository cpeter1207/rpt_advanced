use crate::phone::PreparedAccount;
use std::{net::SocketAddr, sync::Arc};
/// A real resolved numeric route for an exact immutable private transport row.
pub struct Route {
    pub(crate) account: Arc<PreparedAccount>,
    pub(crate) remote: SocketAddr,
}
impl Route {
    /// Reject malformed/unusable results before materializing a native account.
    pub fn new(account: Arc<PreparedAccount>, remote: SocketAddr) -> Option<Self> {
        account
            .accepts_remote(remote)
            .then_some(Self { account, remote })
    }
    pub(crate) fn generation(&self) -> u64 {
        self.account.generation()
    }
    pub(crate) fn remote(&self) -> SocketAddr {
        self.remote
    }
}
