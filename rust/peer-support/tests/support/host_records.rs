//! Shared negative record-prefix and span tests for native host dispatch.
use super::{host_abi as abi, *};

/// Reject foreign record prefixes and invalid spans before reading their payloads.
pub(super) unsafe fn rejected_records(context: *mut c_void, handle: *mut c_void) {
    for field in 0..=3 {
        let mut info: abi::rptadv_peer_info_v1 = unsafe { std::mem::zeroed() };
        info.struct_size = size_of::<abi::rptadv_peer_info_v1>() as u32;
        info.abi_version = 1;
        let mut output = ptr::from_mut(&mut info);
        let mut peer = handle;
        match field {
            0 => peer = ptr::null_mut(),
            1 => output = ptr::null_mut(),
            2 => info.struct_size = 0,
            _ => info.abi_version = 0,
        }
        assert_eq!(unsafe { peer_info(context, peer, output) }, -1);
    }
    for field in 0..=6 {
        let mut result: abi::rptadv_codec_encode_result_v1 = unsafe { std::mem::zeroed() };
        result.struct_size = size_of::<abi::rptadv_codec_encode_result_v1>() as u32;
        let pcm = [0.25, -0.25];
        let mut packet = [0; 4];
        let (mut peer, mut samples, mut count, mut bytes, mut capacity, mut output) = (
            handle,
            pcm.as_ptr(),
            pcm.len(),
            packet.as_mut_ptr(),
            packet.len(),
            ptr::from_mut(&mut result),
        );
        match field {
            0 => peer = ptr::null_mut(),
            1 => output = ptr::null_mut(),
            2 => result.struct_size = 0,
            3 => count = isize::MAX as usize / size_of::<f32>() + 1,
            4 => capacity = isize::MAX as usize + 1,
            5 => samples = ptr::null(),
            _ => bytes = ptr::null_mut(),
        }
        assert_eq!(
            unsafe {
                peer_prepare_audio(context, peer, samples, count, bytes, capacity, 7, output)
            },
            -1
        );
    }
    for field in 0..=3 {
        let mut output: abi::rptadv_peer_observation_v1 = unsafe { std::mem::zeroed() };
        output.struct_size = size_of::<abi::rptadv_peer_observation_v1>() as u32;
        output.abi_version = 1;
        let mut out = ptr::from_mut(&mut output);
        let mut peer = handle;
        match field {
            0 => peer = ptr::null_mut(),
            1 => out = ptr::null_mut(),
            2 => output.struct_size = 0,
            _ => output.abi_version = 0,
        }
        assert_eq!(unsafe { peer_observe(context, peer, out) }, -1);
    }
    for field in 0..=5 {
        let mut output: abi::rptadv_peer_source_result_v1 = unsafe { std::mem::zeroed() };
        output.struct_size = size_of::<abi::rptadv_peer_source_result_v1>() as u32;
        output.abi_version = 1;
        let mut sink = abi::rptadv_peer_source_sink_v1 {
            struct_size: std::mem::offset_of!(abi::rptadv_peer_source_sink_v1, host_clock_epoch)
                as u32,
            abi_version: 1,
            context: ptr::null_mut(),
            audio: None,
            gap: None,
            host_clock_epoch: 0,
            reference_now_ns: 0,
            audio_timed: None,
            source_discontinuity: None,
            digit: None,
            source_adaptation: None,
        };
        let (mut peer, mut out) = (handle, ptr::from_mut(&mut output));
        match field {
            0 => peer = ptr::null_mut(),
            1 => out = ptr::null_mut(),
            2 => output.struct_size = 0,
            3 => output.abi_version = 0,
            4 => sink.struct_size = 0,
            _ => sink.abi_version = 0,
        }
        assert_eq!(
            unsafe { peer_read_source(context, peer, 0, &sink, None, ptr::null_mut(), out) },
            -1
        );
    }
    unsafe {
        assert_eq!(
            peer_step_attach(context, handle, None, ptr::null_mut(), ptr::null_mut()),
            -1
        );
        let mut token = ptr::null_mut();
        assert_eq!(
            peer_step_attach(context, ptr::null_mut(), None, ptr::null_mut(), &mut token),
            -1
        );
        assert_eq!(
            peer_step_attach(context, handle, None, ptr::null_mut(), &mut token),
            -1
        );
        peer_step_stop(context, ptr::null_mut());
        peer_step_wake(context, ptr::null_mut());
        peer_step_detach(context, ptr::null_mut());
        assert_eq!(peer_reset_encoder(context, ptr::null_mut()), -1);
        assert_eq!(peer_elapsed_ms(context, ptr::null_mut()), 0);
        assert_eq!(peer_set_deadline(context, ptr::null_mut(), 0), -1);
        assert_eq!(
            peer_send_prepared(context, ptr::null_mut(), ptr::null(), 0, 160, 4567),
            -1
        );
        assert_eq!(
            peer_send_prepared(context, handle, ptr::null(), 1, 160, 4567),
            -1
        );
        assert_eq!(
            peer_send_prepared(
                context,
                handle,
                ptr::null(),
                isize::MAX as usize + 1,
                160,
                4567
            ),
            -1
        );
        let empty = abi::rptadv_peer_bytes_v1 {
            data: ptr::null(),
            length: 0,
        };
        assert_eq!(
            peer_send_human_text(context, ptr::null_mut(), empty, empty),
            -1
        );
    }
}
