//! Parse one authored pattern before resolving its text and structural references.

use super::provider::{self, Handle, api, check, ffi::rptadv_catalog_text, view};
use std::{ffi::c_void, ptr, sync::Arc};
/// A member ID or variable alias accepted by the modular Fluent contract.
pub fn identifier(id: &str) -> bool {
    id.len() <= 63
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// A syntax, identifier or configuration-boundary error; supplied text stays private.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatternError {
    /// The supplied value cannot be parsed as exactly one native Fluent pattern.
    Syntax,
    /// Text has a NUL or exceeds its authoring size limit.
    InvalidText,
    /// Invalid name for a structural message or flat source binding.
    Identifier,
}

/// One native text expression, never reparsed after its arguments are substituted.

#[derive(Clone)]
pub struct NativePattern(pub(super) Arc<Handle>);

impl std::fmt::Debug for NativePattern {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NativePattern")
    }
}

impl PartialEq for NativePattern {
    fn eq(&self, other: &Self) -> bool {
        let table = api().expect("live pattern").projection;
        // SAFETY: both handles belong to this provider and remain borrowed throughout.
        unsafe { table.pattern_eq.unwrap()(self.0.ptr(), other.0.ptr()) != 0 }
    }
}

/// One top-level composition part, recognized before any Fluent formatting occurs.
#[derive(Clone, Debug, PartialEq)]
pub enum CompositionPart {
    /// A native text fragment evaluated by Fluent with the attempt's argument map.
    Text(NativePattern),
    /// The complete typed media/text definition under this exact registered message name.
    Named(String),
}

impl NativePattern {
    /// Parse exactly one expression without expanding its arguments.
    pub fn parse(source: &str) -> Result<Self, PatternError> {
        if source.contains('\0') || source.chars().count() > 65_536 {
            return Err(PatternError::InvalidText);
        }
        let table = api().map_err(|_| PatternError::Syntax)?.projection;
        // SAFETY: source and the exclusive result slot cover this synchronous call.
        let handle = Handle::acquire(table.release_pattern.unwrap(), |out| unsafe {
            table.parse.unwrap()(view(source), out)
        })
        .map_err(|_| PatternError::Syntax)?;
        Ok(Self(Arc::new(handle)))
    }

    /// Resolve structural references before any data is substituted. A borrowed
    /// inline part must be cloned before the provider's visitor returns.
    pub fn composition(self) -> Result<Vec<CompositionPart>, PatternError> {
        type Parts = Vec<Result<CompositionPart, PatternError>>;
        unsafe extern "C" fn collect(
            context: *mut c_void,
            name: rptadv_catalog_text,
            pattern: *const c_void,
        ) {
            // SAFETY: only this visitor accesses the host-owned output during parts.
            let parts = unsafe { &mut *context.cast::<Parts>() };
            parts.push(if pattern.is_null() {
                Ok(CompositionPart::Named(unsafe { provider::copy(name) }))
            } else {
                let table = api().expect("live pattern").projection;
                // SAFETY: pattern is a live borrowed part from this provider.
                Handle::acquire(table.release_pattern.unwrap(), |slot| unsafe {
                    table.clone_pattern.unwrap()(pattern, slot)
                })
                .map(|handle| CompositionPart::Text(NativePattern(Arc::new(handle))))
                .map_err(|_| PatternError::Syntax)
            });
        }
        let mut parts = Parts::new();
        let table = api().expect("live pattern").projection;
        // SAFETY: self and the exclusive collector remain live for all visits.
        check(unsafe {
            table.parts.unwrap()(
                self.0.ptr(),
                Some(collect),
                ptr::from_mut(&mut parts).cast(),
            )
        })
        .map_err(|_| PatternError::Identifier)?;
        parts.into_iter().collect()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn top_level_parts_keep_every_nested_native_expression_as_text() {
        let parts=NativePattern::parse("{ siren } { $count ->\n [one] { label.tts }\n *[other] { NUMBER($count) }\n} { sign_off }").unwrap().composition().unwrap();
        assert_eq!(parts.len(), 3);
        assert!(matches!(&parts[0],CompositionPart::Named(id) if id=="siren"));
        assert!(matches!(&parts[2],CompositionPart::Named(id) if id=="sign_off"));

        let CompositionPart::Text(pattern) = &parts[1] else {
            panic!()
        };
        assert_eq!(pattern.clone(), *pattern);
        assert_eq!(format!("{pattern:?}"), "NativePattern");
        assert_ne!(*pattern, NativePattern::parse("other").unwrap());
        assert!(NativePattern::parse("x\n.other = injected").is_err());
        assert!(NativePattern::parse("\0").is_err());
        let invalid = format!("{{ {} }}", "x".repeat(64));
        assert_eq!(
            NativePattern::parse(&invalid).unwrap().composition(),
            Err(PatternError::Identifier)
        );
    }

    #[test]
    fn literal_size_uses_unicode_characters() {
        let limit = "é".repeat(65_536);
        assert!(NativePattern::parse(&limit).is_ok());
        assert!(matches!(
            NativePattern::parse(&(limit + "é")),
            Err(PatternError::InvalidText)
        ));
    }
}
