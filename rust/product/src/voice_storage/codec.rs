//! Storage-only Opus policy and the single-stream RFC 7845 file layout.

use super::Error;
use libloading::Library;
use rpt_advanced_core::{audio::PeakGuard, media::Cancellation};
use std::{
    ffi::c_void,
    ptr::{NonNull, null_mut},
    sync::OnceLock,
};

const CLOCK: usize = 48_000;
const CLOCK_FRAME: usize = CLOCK / 50; // 20 ms
const TARGET_BITRATE: i32 = 32_000;
const MAX_BITRATE: usize = 64_000;
const MAX_PACKET: usize = MAX_BITRATE / (8 * 50);
const FRAMES_PER_PAGE: usize = 10;
pub(super) const MAX_SECONDS: usize = 120;
const VENDOR: &[u8] = b"rpt-advanced";
const APPLICATION_AUDIO: i32 = 2049;
const SET_BITRATE: i32 = 4002;
const SET_VBR: i32 = 4006;
const SET_VBR_CONSTRAINT: i32 = 4020;
const GET_LOOKAHEAD: i32 = 4027;

type CreateEncoder = unsafe extern "C" fn(i32, i32, i32, *mut i32) -> *mut c_void;
type CreateDecoder = unsafe extern "C" fn(i32, i32, *mut i32) -> *mut c_void;
type Destroy = unsafe extern "C" fn(*mut c_void);
type EncoderCtl = unsafe extern "C" fn(*mut c_void, i32, ...) -> i32;
type Encode = unsafe extern "C" fn(*mut c_void, *const f32, i32, *mut u8, i32) -> i32;
type Decode = unsafe extern "C" fn(*mut c_void, *const u8, i32, *mut f32, i32, i32) -> i32;

struct Api {
    _library: Library,
    create_encoder: CreateEncoder,
    create_decoder: CreateDecoder,
    destroy_encoder: Destroy,
    destroy_decoder: Destroy,
    encoder_ctl: EncoderCtl,
    encode: Encode,
    decode: Decode,
}

impl Api {
    fn load() -> Result<&'static Self, Error> {
        // The released live-codec ABI does not expose storage encoder controls.
        // Bind the same versioned system libopus ABI without changing live encoders.
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(|| {
            // SAFETY: libopus.so.0 provides these stable C signatures. The loaded
            // library remains alive with its copied function pointers for process lifetime.
            unsafe {
                let library = Library::new("libopus.so.0").ok()?;
                Some(Self {
                    create_encoder: *library.get(b"opus_encoder_create\0").ok()?,
                    create_decoder: *library.get(b"opus_decoder_create\0").ok()?,
                    destroy_encoder: *library.get(b"opus_encoder_destroy\0").ok()?,
                    destroy_decoder: *library.get(b"opus_decoder_destroy\0").ok()?,
                    encoder_ctl: *library.get(b"opus_encoder_ctl\0").ok()?,
                    encode: *library.get(b"opus_encode_float\0").ok()?,
                    decode: *library.get(b"opus_decode_float\0").ok()?,
                    _library: library,
                })
            }
        })
        .as_ref()
        .ok_or(Error::Unavailable)
    }
}

struct Instance {
    handle: NonNull<c_void>,
    destroy: Destroy,
}

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: the instance uniquely owns this live libopus context.
        unsafe { (self.destroy)(self.handle.as_ptr()) };
    }
}

/// Decoded storage audio with pre-skip and tail removed.
pub struct Decoded {
    // Only cache fixtures decode at a variable rate. Voicemail is always 48 kHz.
    #[cfg(test)]
    pub rate: u32,
    /// Normalized mono PCM ready for the audio owner.
    pub samples: Vec<f32>,
}

/// Encode a complete recording as standard mono capped-VBR Ogg Opus.
pub fn encode_clip(rate: u32, samples: &[f32]) -> Result<Vec<u8>, Error> {
    encode(rate, samples, None)
}

/// Persist an opaque record binding alongside the codec headers.
#[cfg(test)]
pub(crate) fn encode_cache(rate: u32, samples: &[f32], key: &[u8; 32]) -> Result<Vec<u8>, Error> {
    encode(rate, samples, Some(key))
}

fn encode(rate: u32, samples: &[f32], key: Option<&[u8; 32]>) -> Result<Vec<u8>, Error> {
    super::duration(rate, samples, MAX_SECONDS as u32)?;
    if samples
        .iter()
        .any(|sample| !sample.is_finite() || sample.abs() > 1.0)
    {
        return Err(Error::Invalid);
    }
    // Opus can accept these rates directly. Others use the controller's existing
    // finite resampler, including its delay trim and normalized output policy.
    let converted;
    let (encode_rate, samples) = if matches!(rate, 8_000 | 12_000 | 16_000 | 24_000 | 48_000) {
        (rate, samples)
    } else {
        converted = crate::media::native(rate, samples, &Cancellation::default())
            .map_err(|_| Error::Invalid)?;
        (converted.sample_rate_hz(), converted.samples())
    };
    let frame_len = encode_rate as usize / 50;
    let scale = CLOCK / encode_rate as usize;
    let api = Api::load()?;
    // SAFETY: rate and channel count are valid. Libopus accepts a null status pointer
    // and reports constructor failures through the returned pointer.
    let pointer =
        unsafe { (api.create_encoder)(encode_rate as i32, 1, APPLICATION_AUDIO, null_mut()) };
    let encoder = Instance {
        handle: NonNull::new(pointer).ok_or(Error::Unavailable)?,
        destroy: api.destroy_encoder,
    };
    let handle = encoder.handle.as_ptr();
    let mut delay: i32 = 0;
    // SAFETY: these stable requests take the indicated C int or a writable C int pointer.
    if unsafe {
        (api.encoder_ctl)(handle, SET_BITRATE, TARGET_BITRATE) != 0
            || (api.encoder_ctl)(handle, SET_VBR, 1i32) != 0
            || (api.encoder_ctl)(handle, SET_VBR_CONSTRAINT, 1i32) != 0
            || (api.encoder_ctl)(handle, GET_LOOKAHEAD, &mut delay as *mut i32) != 0
    } {
        return Err(Error::Unavailable);
    }
    let delay = usize::try_from(delay).map_err(|_| Error::Invalid)?;
    let pre_skip = u16::try_from(delay * scale).map_err(|_| Error::Invalid)?;
    let end = (samples.len() + delay) * scale;
    let serial = u32::from_le_bytes(super::next_id()?.uuid().as_bytes()[..4].try_into().unwrap());
    let mut output = Vec::new();
    let mut head = b"OpusHead\x01\x01".to_vec(); // version 1, mono
    head.extend_from_slice(&pre_skip.to_le_bytes());
    head.extend_from_slice(&rate.to_le_bytes());
    head.extend_from_slice(&[0, 0, 0]); // zero output gain, channel mapping 0
    append_page(&mut output, serial, 0, 2, 0, &[head]);
    append_page(&mut output, serial, 1, 0, 0, &[tags(key)]);

    let frames = (samples.len() + delay).div_ceil(frame_len);
    let mut packets = Vec::with_capacity(FRAMES_PER_PAGE);
    let mut pad = [0.0f32; CLOCK_FRAME];
    let mut sequence = 2;
    for i in 0..frames {
        let offset = i * frame_len;
        let available = samples.len().saturating_sub(offset).min(frame_len);
        let frame = if available == frame_len {
            &samples[offset..offset + frame_len]
        } else {
            pad[..frame_len].fill(0.0);
            if available != 0 {
                pad[..available].copy_from_slice(&samples[offset..offset + available]);
            }
            &pad[..frame_len]
        };
        // SAFETY: frame_len is exactly one frame, and packet is MAX_PACKET writable bytes.
        let mut packet = vec![0u8; MAX_PACKET];
        let size = unsafe {
            (api.encode)(
                handle,
                frame.as_ptr(),
                frame_len as i32,
                packet.as_mut_ptr(),
                MAX_PACKET as i32,
            )
        };
        if !(1..=MAX_PACKET as i32).contains(&size) {
            return Err(Error::Invalid);
        }
        packet.truncate(size as usize);
        packets.push(packet);
        let last = i + 1 == frames;
        if packets.len() == FRAMES_PER_PAGE || last {
            let granule = if last { end } else { (i + 1) * CLOCK_FRAME };
            append_page(
                &mut output,
                serial,
                sequence,
                if last { 4 } else { 0 },
                granule,
                &packets,
            );
            packets.clear();
            sequence += 1;
        }
    }
    Ok(output)
}

/// Decode a controller-format recording and bound its decoded frame count before playout.
pub fn decode_clip(data: &[u8], max_frames: usize) -> Result<Decoded, Error> {
    decode(data, max_frames, None)
}

/// Decode a persisted cache entry only if its opaque key matches the expected file.
#[cfg(test)]
pub(crate) fn decode_cache(
    data: &[u8],
    max_frames: usize,
    key: &[u8; 32],
) -> Result<Decoded, Error> {
    decode(data, max_frames, Some(key))
}

fn decode(data: &[u8], max_frames: usize, key: Option<&[u8; 32]>) -> Result<Decoded, Error> {
    let mut offset = 0;
    let head = Page::read(data, &mut offset)?;
    let serial = head.serial;
    if head.sequence != 0
        || head.flags != 2
        || head.granule != 0
        || head.sizes.len() != 1
        || head.body.len() != 19
        || &head.body[..10] != b"OpusHead\x01\x01"
        || head.body[16..19] != [0, 0, 0]
    {
        return Err(Error::Invalid);
    }
    let skip = u16::from_le_bytes(head.body[10..12].try_into().unwrap()) as usize;
    let original_rate = u32::from_le_bytes(head.body[12..16].try_into().unwrap());
    // Keep cache clips at their usual engine rate to preserve the memory budget.
    // Voicemail callers always get the 48 kHz controller rate.
    let rate =
        if key.is_some() && matches!(original_rate, 8_000 | 12_000 | 16_000 | 24_000 | 48_000) {
            original_rate
        } else {
            CLOCK as u32
        };
    let scale = CLOCK / rate as usize;
    let frame_len = CLOCK_FRAME / scale;
    let comments = Page::read(data, &mut offset)?;
    if comments.serial != serial
        || comments.sequence != 1
        || comments.flags != 0
        || comments.granule != 0
        || comments.sizes.len() != 1
        || comments.body != tags(key)
    {
        return Err(Error::Invalid);
    }
    let api = Api::load()?;
    // SAFETY: rate is a native libopus rate and the optional status pointer is unused.
    let pointer = unsafe { (api.create_decoder)(rate as i32, 1, null_mut()) };
    let decoder = Instance {
        handle: NonNull::new(pointer).ok_or(Error::Unavailable)?,
        destroy: api.destroy_decoder,
    };
    let max_frames = max_frames.min(CLOCK * MAX_SECONDS);
    let mut decoded = Vec::new();
    let mut frame = [0.0f32; CLOCK_FRAME];
    let mut position = 0usize;
    let mut sequence = 2;
    let mut peak = PeakGuard::new(rate);
    while offset < data.len() {
        let page = Page::read(data, &mut offset)?;
        let end = page.flags == 4;
        if page.serial != serial
            || page.sequence != sequence
            || (page.flags != 0 && !end)
            || page.sizes.is_empty()
            || page.sizes.len() > FRAMES_PER_PAGE
            || (offset == data.len()) != end
            || page.granule <= position
            || page.granule % scale != 0
            || skip % scale != 0
            || page.granule > max_frames.saturating_add(skip)
        {
            return Err(Error::Invalid);
        }
        let decoded_end = position + page.sizes.len() * CLOCK_FRAME;
        if (end && page.granule <= decoded_end - CLOCK_FRAME)
            || page.granule > decoded_end
            || (!end && page.granule != decoded_end)
        {
            return Err(Error::Invalid);
        }
        let mut packet_offset = 0;
        for &size in page.sizes {
            let size = usize::from(size);
            if size == 0 || size > MAX_PACKET {
                return Err(Error::Invalid);
            }
            // SAFETY: the page lacing table bounds the packet and frame has CLOCK_FRAME writable mono samples.
            let size_decoded = unsafe {
                (api.decode)(
                    decoder.handle.as_ptr(),
                    page.body[packet_offset..].as_ptr(),
                    size as i32,
                    frame.as_mut_ptr(),
                    frame_len as i32,
                    0,
                )
            };
            if size_decoded != frame_len as i32
                || frame[..frame_len].iter().any(|sample| !sample.is_finite())
            {
                return Err(Error::Invalid);
            }
            let start = skip.saturating_sub(position).min(CLOCK_FRAME) / scale;
            let stop = (page.granule - position).min(CLOCK_FRAME) / scale;
            if start < stop {
                let block = &mut frame[start..stop];
                peak.apply(block);
                decoded.extend_from_slice(block);
            }
            packet_offset += size;
            position += CLOCK_FRAME;
        }
        sequence += 1;
        if end {
            if decoded.is_empty() {
                return Err(Error::Invalid);
            }
            return Ok(Decoded {
                #[cfg(test)]
                rate,
                samples: decoded,
            });
        }
    }
    Err(Error::Invalid)
}

fn tags(key: Option<&[u8; 32]>) -> Vec<u8> {
    let mut tags = b"OpusTags".to_vec();
    tags.extend_from_slice(&(VENDOR.len() as u32).to_le_bytes());
    tags.extend_from_slice(VENDOR);
    tags.extend_from_slice(&u32::from(key.is_some()).to_le_bytes());
    if let Some(key) = key {
        use std::fmt::Write;
        let mut binding = String::from("RPTADV_CACHE_KEY=");
        for byte in key {
            write!(binding, "{byte:02x}").expect("writing to String cannot fail");
        }
        tags.extend_from_slice(&(binding.len() as u32).to_le_bytes());
        tags.extend_from_slice(binding.as_bytes());
    }
    tags
}

fn append_page(
    output: &mut Vec<u8>,
    serial: u32,
    sequence: u32,
    flags: u8,
    granule: usize,
    packets: &[Vec<u8>],
) {
    let start = output.len();
    output.extend_from_slice(b"OggS\x00");
    output.push(flags);
    output.extend_from_slice(&(granule as u64).to_le_bytes());
    output.extend_from_slice(&serial.to_le_bytes());
    output.extend_from_slice(&sequence.to_le_bytes());
    output.extend_from_slice(&0u32.to_le_bytes());
    output.push(packets.len() as u8);
    for packet in packets {
        debug_assert!(packet.len() < 255);
        output.push(packet.len() as u8);
    }
    packets
        .iter()
        .for_each(|packet| output.extend_from_slice(packet));
    let checksum = crc(&output[start..]);
    output[start + 22..start + 26].copy_from_slice(&checksum.to_le_bytes());
}

const fn crc_table() -> [u32; 256] {
    let mut result = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut entry = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            entry = (entry << 1)
                ^ if entry & 0x8000_0000 == 0 {
                    0
                } else {
                    0x04c1_1db7
                };
            bit += 1;
        }
        result[i] = entry;
        i += 1;
    }
    result
}

fn crc(data: &[u8]) -> u32 {
    const TABLE: [u32; 256] = crc_table();
    data.iter().enumerate().fold(0u32, |crc, (i, &byte)| {
        let byte = if (22..26).contains(&i) { 0 } else { byte };
        (crc << 8) ^ TABLE[usize::from((crc >> 24) as u8 ^ byte)]
    })
}

pub(super) struct Page<'a> {
    pub(super) sequence: u32,
    pub(super) sizes: &'a [u8],
    flags: u8,
    granule: usize,
    serial: u32,
    body: &'a [u8],
}

impl<'a> Page<'a> {
    pub(super) fn read(data: &'a [u8], offset: &mut usize) -> Result<Self, Error> {
        let bytes = data.get(*offset..).ok_or(Error::Invalid)?;
        let head = bytes.get(..27).ok_or(Error::Invalid)?;
        if &head[..5] != b"OggS\x00" {
            return Err(Error::Invalid);
        }
        let start = 27 + usize::from(head[26]);
        let sizes = bytes.get(27..start).ok_or(Error::Invalid)?;
        if sizes.contains(&255) {
            return Err(Error::Invalid);
        }
        let end = start + sizes.iter().map(|&size| usize::from(size)).sum::<usize>();
        let page = bytes.get(..end).ok_or(Error::Invalid)?;
        if u32::from_le_bytes(head[22..26].try_into().unwrap()) != crc(page) {
            return Err(Error::Invalid);
        }
        *offset += end;
        Ok(Self {
            sequence: u32::from_le_bytes(head[18..22].try_into().unwrap()),
            sizes,
            flags: head[5],
            granule: usize::try_from(u64::from_le_bytes(head[6..14].try_into().unwrap()))
                .map_err(|_| Error::Invalid)?,
            serial: u32::from_le_bytes(head[14..18].try_into().unwrap()),
            body: &page[start..],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_failures_do_not_publish_or_play_incomplete_audio() {
        use std::{env, fs, process::Command};

        const SELECTOR: &str = "voice_storage::codec::tests::provider_failures_do_not_publish_or_play_incomplete_audio";
        const FAULT: &str = "RPTADV_TEST_STORAGE_OPUS_FAULT";
        if let Ok(fault) = env::var(FAULT) {
            let encoded = encode_clip(CLOCK as u32, &[0.1; 600]);
            match fault.as_str() {
                "packet" => assert_eq!(encoded, Err(Error::Invalid)),
                "pcm" => assert!(matches!(
                    decode_clip(&encoded.unwrap(), CLOCK),
                    Err(Error::Invalid)
                )),
                _ => assert_eq!(encoded, Err(Error::Unavailable)),
            }
            return;
        }

        // Replace the codec only in fresh test processes, leaving the real
        // library loaded by other recording and playback tests unchanged.
        let directory = env::temp_dir().join(format!(
            "rpt-opus-fault-{}",
            super::super::next_id().unwrap()
        ));
        fs::create_dir(&directory).unwrap();
        let source = directory.join("codec.c");
        let provider = directory.join("libopus.so.0");
        fs::write(
            &source,
            r#"
#include <math.h>
#include <stdarg.h>
#include <stdlib.h>
#include <string.h>

static int fixture_encoder, fixture_decoder;

void *opus_encoder_create(int rate, int channels, int app, int *error) {
    return &fixture_encoder;
}
void *opus_decoder_create(int rate, int channels, int *error) {
    return &fixture_decoder;
}
void opus_encoder_destroy(void *encoder) {}
void opus_decoder_destroy(void *decoder) {}

int opus_encoder_ctl(void *encoder, int request, ...) {
    if (request == atoi(getenv("RPTADV_TEST_STORAGE_OPUS_FAULT"))) return -1;
    if (request == 4027) {
        va_list args;
        va_start(args, request);
        *va_arg(args, int *) = 312;
        va_end(args);
    }
    return 0;
}
int opus_encode_float(void *encoder, const float *pcm, int frames,
                      unsigned char *packet, int max_bytes) {
    if (strcmp(getenv("RPTADV_TEST_STORAGE_OPUS_FAULT"), "packet") == 0) return 0;
    packet[0] = 0xf8;
    return 1;
}
int opus_decode_float(void *decoder, const unsigned char *packet, int bytes,
                      float *pcm, int frames, int fec) {
    memset(pcm, 0, (size_t)frames * sizeof(float));
    pcm[0] = NAN;
    return frames;
}
"#,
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
        let prior = env::var_os("LD_LIBRARY_PATH").unwrap_or_default();
        let paths = env::join_paths(
            std::iter::once(directory.clone())
                .chain(env::split_paths(&prior).filter(|path| !path.as_os_str().is_empty())),
        )
        .unwrap();
        let executable = env::current_exe().unwrap();
        let receipts = ["4002", "4006", "4020", "4027", "packet", "pcm"].map(|fault| {
            let result = Command::new(&executable)
                .args(["--exact", SELECTOR])
                .env("LD_LIBRARY_PATH", &paths)
                .env(FAULT, fault)
                .output()
                .unwrap();
            (fault, result)
        });
        fs::remove_dir_all(directory).unwrap();
        for (fault, result) in receipts {
            let output = String::from_utf8_lossy(&result.stdout);
            assert!(
                result.status.success() && output.contains("1 passed; 0 failed"),
                "{fault}: {output}\n{}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
    }

    #[test]
    fn rejects_damaged_recording_pages_before_playback() {
        let original = encode_clip(CLOCK as u32, &vec![0.1; 840]).unwrap();
        let mut offset = 0;
        let mut pages = Vec::new();
        while offset < original.len() {
            let start = offset;
            Page::read(&original, &mut offset).unwrap();
            pages.push(start..offset);
        }
        let [head, comments, audio] = pages.try_into().unwrap();

        assert_eq!(decode_clip(&original, CLOCK).unwrap().samples.len(), 840);

        // Keep the checksum valid so each damaged field reaches its own check.
        let rejected = |name: &str, page: &std::ops::Range<usize>, field, bytes: &[u8]| {
            let mut damaged = original.clone();
            let start = page.start + field;
            damaged[start..start + bytes.len()].copy_from_slice(bytes);
            let checksum = crc(&damaged[page.clone()]);
            damaged[page.start + 22..page.start + 26].copy_from_slice(&checksum.to_le_bytes());
            assert!(
                matches!(decode_clip(&damaged, CLOCK), Err(Error::Invalid)),
                "{name}"
            );
        };
        for (name, page, field, value) in [
            ("capture pattern", &head, 0, b'X'),
            ("unsupported continued packet", &head, 27, 255),
            ("head sequence", &head, 18, 1),
            ("head flags", &head, 5, 0),
            ("head granule", &head, 6, 1),
            ("head version", &head, 28 + 8, 2),
            ("head gain", &head, 28 + 16, 1),
            (
                "comments serial",
                &comments,
                14,
                original[comments.start + 14] ^ 1,
            ),
            ("comments sequence", &comments, 18, 2),
            ("comments flags", &comments, 5, 2),
            ("comments granule", &comments, 6, 1),
            ("audio serial", &audio, 14, original[audio.start + 14] ^ 1),
            ("audio sequence", &audio, 18, 5),
            ("audio flags", &audio, 5, 2),
            ("missing end flag", &audio, 5, 0),
        ] {
            rejected(name, page, field, &[value]);
        }
        for (name, granule) in [
            ("no audio positions", 0u64),
            ("last frame wholly discarded", CLOCK_FRAME as u64),
            (
                "last frame extends past packet",
                (2 * CLOCK_FRAME + 1) as u64,
            ),
        ] {
            rejected(name, &audio, 6, &granule.to_le_bytes());
        }
        assert!(matches!(
            decode_clip(&original[..audio.start], CLOCK),
            Err(Error::Invalid)
        ));

        // Ogg Opus may trim only the final page. A storage recording must reject
        // an interior page that claims fewer decoded samples than its packets carry.
        let samples = vec![0.1; FRAMES_PER_PAGE * CLOCK_FRAME + 840];
        let mut recording = encode_clip(CLOCK as u32, &samples).unwrap();
        let mut offset = 0;
        for _ in 0..2 {
            Page::read(&recording, &mut offset).unwrap();
        }
        let start = offset;
        let first = Page::read(&recording, &mut offset).unwrap();
        assert_eq!(first.flags, 0);
        assert_eq!(
            decode_clip(&recording, samples.len())
                .unwrap()
                .samples
                .len(),
            samples.len()
        );
        let granule = (first.granule - 1) as u64;
        recording[start + 6..start + 14].copy_from_slice(&granule.to_le_bytes());
        let checksum = crc(&recording[start..offset]);
        recording[start + 22..start + 26].copy_from_slice(&checksum.to_le_bytes());
        assert!(matches!(
            decode_clip(&recording, samples.len()),
            Err(Error::Invalid)
        ));
    }

    #[test]
    fn storage_decoder_rejects_unsupported_packet_layouts() {
        let samples = [0.1; 840];
        let source = encode_clip(CLOCK as u32, &samples).unwrap();
        let mut offset = 0;
        let head = Page::read(&source, &mut offset).unwrap();
        let head_end = offset;
        let comments = Page::read(&source, &mut offset).unwrap();
        let comments_end = offset;
        let audio = Page::read(&source, &mut offset).unwrap();
        let audio_packet = audio.body[..usize::from(audio.sizes[0])].to_vec();

        let rejected = |name, page: &Page<'_>, start, end, packets: Vec<Vec<u8>>| {
            let mut recording = source[..start].to_vec();
            append_page(
                &mut recording,
                page.serial,
                page.sequence,
                page.flags,
                page.granule,
                &packets,
            );
            recording.extend_from_slice(&source[end..]);
            assert!(
                matches!(decode_clip(&recording, CLOCK), Err(Error::Invalid)),
                "{name}"
            );
        };

        rejected(
            "split header",
            &head,
            0,
            head_end,
            vec![head.body[..10].to_vec(), head.body[10..].to_vec()],
        );
        rejected(
            "short header",
            &head,
            0,
            head_end,
            vec![head.body[..18].to_vec()],
        );
        rejected(
            "split comment",
            &comments,
            head_end,
            comments_end,
            vec![comments.body[..8].to_vec(), comments.body[8..].to_vec()],
        );
        for (name, packets) in [
            ("empty audio page", Vec::new()),
            (
                "too many audio packets",
                vec![audio_packet.clone(); FRAMES_PER_PAGE + 1],
            ),
            ("empty audio packet", vec![Vec::new(), audio_packet.clone()]),
            (
                "audio packet above the bit-rate cap",
                vec![vec![0; MAX_PACKET + 1], audio_packet],
            ),
        ] {
            rejected(name, &audio, comments_end, offset, packets);
        }
        assert_eq!(
            decode_clip(&source, CLOCK).unwrap().samples.len(),
            samples.len()
        );
    }

    #[test]
    fn recording_playback_skips_complete_pre_roll_frames() {
        let source: [f32; 2 * CLOCK_FRAME] = std::array::from_fn(|index| {
            0.125 * (std::f32::consts::TAU * index as f32 / 96.0).sin()
        });
        let recording = encode_clip(CLOCK as u32, &source).unwrap();
        let mut offset = 0;
        let head = Page::read(&recording, &mut offset).unwrap();
        let lookahead = u16::from_le_bytes(head.body[10..12].try_into().unwrap());
        let trim = |additional: usize| {
            let mut header = head.body.to_vec();
            let skip = lookahead + u16::try_from(additional).unwrap();
            header[10..12].copy_from_slice(&skip.to_le_bytes());
            let mut trimmed = Vec::new();
            append_page(&mut trimmed, head.serial, 0, 2, 0, &[header]);
            trimmed.extend_from_slice(&recording[offset..]);
            trimmed
        };

        let playable = decode_clip(&trim(CLOCK_FRAME), CLOCK).unwrap();
        assert_eq!(playable.samples.len(), CLOCK_FRAME);
        assert!(playable.samples.iter().any(|sample| sample.abs() > 0.05));
        assert!(matches!(
            decode_clip(&trim(source.len()), CLOCK),
            Err(Error::Invalid)
        ));
    }

    #[test]
    fn stored_audio_requires_complete_twenty_millisecond_packets() {
        let samples = [0.125f32; CLOCK_FRAME / 2];
        let api = Api::load().unwrap();
        // SAFETY: the native rate and mono channel count are supported.
        let pointer =
            unsafe { (api.create_encoder)(CLOCK as i32, 1, APPLICATION_AUDIO, null_mut()) };
        let encoder = Instance {
            handle: NonNull::new(pointer).unwrap(),
            destroy: api.destroy_encoder,
        };
        let mut packet = vec![0u8; MAX_PACKET];
        let size = unsafe {
            (api.encode)(
                encoder.handle.as_ptr(),
                samples.as_ptr(),
                samples.len() as i32,
                packet.as_mut_ptr(),
                MAX_PACKET as i32,
            )
        };
        assert!((1..=MAX_PACKET as i32).contains(&size));
        packet.truncate(size as usize);

        let clip = encode_clip(CLOCK as u32, &samples).unwrap();
        let mut offset = 0;
        let head = Page::read(&clip, &mut offset).unwrap();
        Page::read(&clip, &mut offset).unwrap();
        let mut short = clip[..offset].to_vec();
        append_page(&mut short, head.serial, 2, 4, samples.len(), &[packet]);
        assert!(matches!(decode_clip(&short, CLOCK), Err(Error::Invalid)));
    }

    #[test]
    fn speech_cache_rejects_positions_between_native_samples() {
        let key = [19; 32];
        let samples = [0.1; 160];
        let source = encode_cache(16_000, &samples, &key).unwrap();
        let decoded = decode_cache(&source, CLOCK, &key).unwrap();
        assert_eq!(
            (decoded.rate, decoded.samples.len()),
            (16_000, samples.len())
        );

        let mut offset = 0;
        let head = Page::read(&source, &mut offset).unwrap();
        let head_end = offset;
        Page::read(&source, &mut offset).unwrap();
        let audio_start = offset;
        let audio = Page::read(&source, &mut offset).unwrap();
        let skip = u16::from_le_bytes(head.body[10..12].try_into().unwrap());
        let granule = audio.granule as u64;
        assert_eq!((u64::from(skip) % 3, granule % 3), (0, 0));
        let unaligned_skip = (skip + 1).to_le_bytes();
        let unaligned_granule = (granule + 1).to_le_bytes();

        for (start, end, field, value) in [
            (0, head_end, 28 + 10, unaligned_skip.as_slice()),
            (audio_start, offset, 6, unaligned_granule.as_slice()),
        ] {
            let mut recording = source.clone();
            let begin = start + field;
            recording[begin..begin + value.len()].copy_from_slice(value);
            let checksum = crc(&recording[start..end]);
            recording[start + 22..start + 26].copy_from_slice(&checksum.to_le_bytes());
            assert!(matches!(
                decode_cache(&recording, CLOCK, &key),
                Err(Error::Invalid)
            ));
        }
    }

    #[test]
    fn maximum_duration_cache_audio_fits_the_disk_read_limit() {
        // Every accepted rate represents at most MAX_SECONDS at the Ogg clock;
        // conversion to 48 kHz rounds up only to the next whole sample.
        let rate = 8_000;
        let samples: Vec<f32> = (0..rate * MAX_SECONDS)
            .map(|i| if i % 20 < 10 { 0.25 } else { -0.25 })
            .collect();
        let record = encode_cache(rate as u32, &samples, &[7; 32]).unwrap();
        let mut offset = 0;
        let head = Page::read(&record, &mut offset).unwrap();
        let tags = Page::read(&record, &mut offset).unwrap();
        assert!(head.body.starts_with(b"OpusHead"));
        assert!(tags.body.starts_with(b"OpusTags"));
        let headers = offset;

        // The pre-skip field is u16. Each capped packet uses one lacing byte;
        // the encoder packs FRAMES_PER_PAGE packets into each 27-byte Ogg header.
        let frames = (MAX_SECONDS * CLOCK + usize::from(u16::MAX)).div_ceil(CLOCK_FRAME);
        let bound = headers + frames * (MAX_PACKET + 1) + frames.div_ceil(FRAMES_PER_PAGE) * 27;
        assert!(record.len() <= bound);
        assert!(bound <= crate::media::SPEECH_CACHE_READ_LIMIT);
        let mut packets = 0;
        while offset < record.len() {
            let page = Page::read(&record, &mut offset).unwrap();
            assert!(
                page.sizes
                    .iter()
                    .all(|&size| (1..=MAX_PACKET).contains(&usize::from(size)))
            );
            if offset < record.len() {
                assert_eq!(page.sizes.len(), FRAMES_PER_PAGE);
            } else {
                assert!((1..=FRAMES_PER_PAGE).contains(&page.sizes.len()));
            }
            packets += page.sizes.len();
        }
        assert!((MAX_SECONDS * 50..=frames).contains(&packets));
    }

    #[test]
    fn generated_ogg_crc_table_matches_the_reference_checksum() {
        // Run the compile-time table generator at runtime in the optimized test.
        let generate = std::hint::black_box(crc_table as fn() -> [u32; 256]);
        let table = generate();
        let checksum = b"123456789".iter().fold(0u32, |crc, &byte| {
            (crc << 8) ^ table[usize::from((crc >> 24) as u8 ^ byte)]
        });
        assert_eq!(checksum, 0x89a1_897f);
    }
}
