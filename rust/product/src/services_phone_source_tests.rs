//! Private source callbacks report prefix credit and stop dispatching after a rejected event.
use crate::{
    Error, abi, link::session::tests::private_phone_peer_on, services::phone_media::Input,
};
use std::{ffi::c_void, mem::size_of, ptr};

type SourceSink = abi::rptadv_peer_source_sink_v1;

fn read_with<F: FnMut(&SourceSink)>(
    mut provider: F,
    mut dispatch: impl FnMut(Input<'_>) -> usize,
) -> Result<bool, Error> {
    unsafe extern "C" fn read<F: FnMut(&SourceSink)>(
        context: *mut c_void,
        _: *mut c_void,
        _: u32,
        sink: *const SourceSink,
        _: abi::rptadv_peer_source_text_v1,
        _: *mut c_void,
        result: *mut abi::rptadv_peer_source_result_v1,
    ) -> i32 {
        // The peer calls this reader synchronously, with its current source sink.
        unsafe {
            (*context.cast::<F>())(&*sink);
            (*result).state = 3;
        }
        0
    }

    let (mut peer, _) = private_phone_peer_on("1000");
    peer.services.0.context = ptr::from_mut(&mut provider).cast();
    peer.services.0.peer_read_source = Some(read::<F>);
    peer.read_private(&mut dispatch)
}

#[test]
fn private_read_preserves_adaptation_order_and_returns_prefix_credit() {
    let mut replies = Vec::new();
    let mut delivered = Vec::new();
    let result = read_with(
        |sink| {
            let pcm = [0.25, -0.5];
            unsafe {
                replies.push(sink.source_adaptation.unwrap()(sink.context, 41, 3));
                replies.push(sink.gap.unwrap()(sink.context, 44, 1) as i32);
                let audio = sink.audio_timed.unwrap();
                let accepted = audio(sink.context, 45, pcm.as_ptr(), pcm.len(), 1, ptr::null());
                replies.push(accepted as i32);
                if accepted == 1 {
                    replies
                        .push(audio(sink.context, 46, pcm[1..].as_ptr(), 1, 1, ptr::null()) as i32);
                }
                replies.push(sink.digit.unwrap()(sink.context, u32::from('#')));
            }
        },
        |input| {
            delivered.push(match input {
                Input::Adaptation {
                    start: 41,
                    count: 3,
                } => "adaptation",
                Input::Gap {
                    start: 44,
                    count: 1,
                } => "gap",
                Input::Audio {
                    start: 45,
                    pcm: [0.25, -0.5],
                    born_ns: None,
                    concealed: true,
                } => "concealed audio",
                Input::Audio {
                    start: 46,
                    pcm: [-0.5],
                    born_ns: None,
                    concealed: true,
                } => "suffix",
                Input::Digit('#') => "digit",
                _ => "unexpected input",
            });
            1
        },
    );
    assert_eq!(result, Ok(true));
    assert_eq!(
        delivered,
        ["adaptation", "gap", "concealed audio", "suffix", "digit"]
    );
    assert_eq!(replies, [0, 1, 1, 1, 0]);
}

#[test]
fn private_read_rejects_unusable_birth_and_withholds_the_following_digit() {
    let size = size_of::<abi::rptadv_source_birth_v1>() as u32;
    for (extent, version, wrong_epoch, future) in [
        (size - 1, 1, false, false),
        (size, 2, false, false),
        (size, 1, true, false),
        (size, 1, false, true),
    ] {
        let mut replies = (usize::MAX, -1);
        let mut delivered = 0;
        let result = read_with(
            |sink| {
                let birth = abi::rptadv_source_birth_v1 {
                    struct_size: extent,
                    abi_version: version,
                    host_clock_epoch: sink.host_clock_epoch + u64::from(wrong_epoch),
                    born_ns: sink.reference_now_ns + u64::from(future),
                };
                let pcm = [0.25];
                unsafe {
                    replies.0 = sink.audio_timed.unwrap()(
                        sink.context,
                        0,
                        pcm.as_ptr(),
                        pcm.len(),
                        0,
                        &birth,
                    );
                    replies.1 = sink.digit.unwrap()(sink.context, u32::from('1'));
                }
            },
            |_| {
                delivered += 1;
                1
            },
        );
        assert_eq!(result, Err(Error::InvalidFrame));
        assert_eq!((replies, delivered), ((0, 1), 0));
    }
}

#[test]
fn private_read_rejects_invalid_adaptation_and_excess_dispatch_credit() {
    for (start, frames, expected_dispatches, expected_reply) in
        [(42, 0, 0, -1), (u64::MAX, 1, 0, -1), (42, 1, 1, 1)]
    {
        let mut replies = (0, 0);
        let mut delivered = 0;
        let result = read_with(
            |sink| unsafe {
                replies.0 = sink.source_adaptation.unwrap()(sink.context, start, frames);
                replies.1 = sink.gap.unwrap()(sink.context, 44, 1);
            },
            |_| {
                delivered += 1;
                2
            },
        );
        assert_eq!(result, Err(Error::InvalidFrame));
        assert_eq!(
            (replies, delivered),
            ((expected_reply, 0), expected_dispatches)
        );
    }
}
