//! Stable, value-free descriptions for HAL responses and OpenAPI.
use http::StatusCode;
/// Value-free coordinator failure; caller-supplied JSON never enters errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// No current resource at this path.
    Missing,
    /// Malformed request or routing parameters.
    Malformed,
    /// Required strong resource precondition absent.
    PreconditionRequired,
    /// Validator does not match the selected representation.
    PreconditionFailed,
    /// Unsupported method for this profile.
    Method,
    /// Representation media type is unsuitable.
    Media,
    /// Client does not accept the response representation.
    Accept,
    /// An operation belongs to an earlier service boot.
    Gone,
    /// The authenticated caller lacks the source required for this effect.
    Forbidden,
    /// No current key authorizes this machine request.
    Unauthorized,
    /// Body exceeds staging limits.
    TooLarge,
    /// Invalid authoring projection.
    Invalid,
    /// Existing member, ownership, or pending transition conflicts.
    Conflict,
    /// A Linux username already exists.
    AccountExists,
    /// Deleting the account would leave the site without an account.
    LastAccount,
    /// The selected private key or runtime/domain owner is unavailable.
    Unavailable,
    /// Durable voicemail capacity has been reached.
    MailboxFull,
    /// The durable store could not be verified.
    Storage,
    /// The commit point's durability could not be verified.
    DurabilityUnknown,
}
impl Fault {
    /// The HTTP status and public error code for this failure.
    pub fn wire(self) -> (StatusCode, &'static str) {
        use Fault::*;
        match self {
            Gone => (StatusCode::GONE, "expired_boot"),
            Forbidden => (StatusCode::FORBIDDEN, "forbidden"),
            Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized"),
            Missing => (StatusCode::NOT_FOUND, "not_found"),
            Malformed => (StatusCode::BAD_REQUEST, "malformed"),
            PreconditionRequired => (StatusCode::PRECONDITION_REQUIRED, "precondition_required"),
            PreconditionFailed => (StatusCode::PRECONDITION_FAILED, "precondition_failed"),
            Method => (StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed"),
            Media => (StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_media_type"),
            Accept => (StatusCode::NOT_ACCEPTABLE, "not_acceptable"),
            TooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "too_large"),
            Invalid => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_resource"),
            Conflict => (StatusCode::CONFLICT, "conflict"),
            AccountExists => (StatusCode::CONFLICT, "account_exists"),
            LastAccount => (StatusCode::CONFLICT, "last_account"),
            MailboxFull => (StatusCode::INSUFFICIENT_STORAGE, "mailbox_full"),
            Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
            Storage => (StatusCode::SERVICE_UNAVAILABLE, "storage_fault"),
            DurabilityUnknown => (StatusCode::SERVICE_UNAVAILABLE, "durability_unknown"),
        }
    }
}
