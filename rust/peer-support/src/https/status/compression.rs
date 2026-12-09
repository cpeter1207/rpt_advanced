//! RFC 7692 compression of server data frames on the read-only status stream.

use flate2::{Compress, Compression, FlushCompress};
use hyper::HeaderMap;
use hyper::header;
use tokio_tungstenite::tungstenite::{
    Message,
    protocol::frame::{
        Frame, FrameHeader,
        coding::{Data, OpCode},
    },
};

use super::tokens;

const NO_TAKEOVER: &str = "permessage-deflate; server_no_context_takeover";
const MAX_WINDOW: &str =
    "permessage-deflate; server_no_context_takeover; server_max_window_bits=15";
const TAIL: [u8; 4] = [0, 0, 255, 255];

pub(super) fn offer(headers: &HeaderMap) -> Option<&'static str> {
    tokens(headers, header::SEC_WEBSOCKET_EXTENSIONS).find_map(|offer| {
        let mut parts = offer.split(';').map(str::trim);
        if parts.next()? != "permessage-deflate" {
            return None;
        }
        let mut seen = 0u8;
        for part in parts {
            let (name, value) = part.split_once('=').map_or((part, None), |(name, value)| {
                (name.trim(), Some(value.trim()))
            });
            let bit = match (
                name,
                value.map(|value| {
                    value
                        .strip_prefix('"')
                        .and_then(|v| v.strip_suffix('"'))
                        .unwrap_or(value)
                }),
            ) {
                ("server_no_context_takeover", None) => 1,
                ("client_no_context_takeover", None) => 2,
                ("server_max_window_bits", Some("15")) => 4,
                (
                    "client_max_window_bits",
                    None | Some("8" | "9" | "10" | "11" | "12" | "13" | "14" | "15"),
                ) => 8,
                _ => return None,
            };
            if seen & bit != 0 {
                return None;
            }
            seen |= bit;
        }
        Some(if seen & 4 == 0 {
            NO_TAKEOVER
        } else {
            MAX_WINDOW
        })
    })
}

pub(super) struct Encoder(Compress);

impl Encoder {
    pub(super) fn new() -> Self {
        Self(Compress::new(Compression::fast(), false))
    }

    pub(super) fn encode(&mut self, message: Message) -> Message {
        // Incoming application data is forbidden. Control frames never use compression.
        let Message::Text(text) = &message else {
            return message;
        };
        let input = text.as_bytes();
        let Some(output) = self.compress(input, input.len()) else {
            return message;
        };
        Message::Frame(Frame::from_payload(
            FrameHeader {
                is_final: true,
                rsv1: true,
                opcode: OpCode::Data(Data::Text),
                ..FrameHeader::default()
            },
            output.into(),
        ))
    }

    fn compress(&mut self, input: &[u8], capacity: usize) -> Option<Vec<u8>> {
        let mut output = Vec::with_capacity(capacity);
        self.0.reset();
        self.0
            .compress_vec(input, &mut output, FlushCompress::Sync)
            .ok()?;
        if self.0.total_in() != input.len() as u64 || !output.ends_with(&TAIL) {
            return None;
        }
        output.truncate(output.len() - TAIL.len());
        Some(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insufficient_output_space_never_emits_a_partial_frame() {
        let input = "status update ".repeat(1024);
        let mut encoder = Encoder::new();
        assert!(encoder.compress(input.as_bytes(), 0).is_none());
        assert!(encoder.compress(input.as_bytes(), input.len()).is_some());
    }
}
