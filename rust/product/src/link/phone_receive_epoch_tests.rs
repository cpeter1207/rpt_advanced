//! Receive epoch fencing when a provider clock legitimately repeats its observation.
use super::{Radio, cadence_tests::redirected_route};
use crate::{fixture::station::LOCAL, services::phone_media::Input};
use rpt_advanced_core::{
    command_language::prepare_runtime_action,
    link::{PeerIdentity, PeerSignals, PhoneAccountId, PhoneCallId, PhoneSource, ProtocolId},
};
use serde_json::json;
use std::sync::Arc;

#[test]
fn retained_phone_pcm_cannot_rekey_after_mute_and_reopen_on_one_clock_tick() {
    crate::host::tests::with_ingress_mute(|_, host, port, clock, _| {
        let source = PhoneSource::new(
            PhoneAccountId::new("fixture").unwrap(),
            1,
            PhoneCallId::new([3; 16]).unwrap(),
            1,
            1,
        )
        .unwrap();
        let identity =
            PeerIdentity::parse(ProtocolId::Phone, &source.call_id().to_string()).unwrap();
        let activity = Arc::new(PeerSignals::for_outgoing_phone(source));
        let reply = activity.reply_target();
        host.runtime
            .node(LOCAL)
            .unwrap()
            .links()
            .attach_ingress(identity, reply.clone())
            .unwrap();
        let (mut radio, mut reader) = redirected_route(&activity);
        radio.activate();

        let offer = |radio: &mut Radio, start, pcm: &[f32], at| {
            let receipt = radio.begin(at);
            radio.input(
                Input::Audio {
                    start,
                    pcm,
                    born_ns: Some(at),
                    concealed: false,
                },
                at,
                receipt,
            )
        };
        let first = 1_000_000_000;
        for packet in 0..15 {
            let at = first + packet * 20_000_000;
            assert_eq!(offer(&mut radio, packet * 160, &[0.0; 160], at), Ok(160));
        }

        let at = first + 300_000_000;
        let pending = [-0.625; 160];
        let offered_epoch = activity.receive_epoch();
        assert_eq!(offer(&mut radio, 2400, &pending, at), Ok(0));
        let toggle =
            prepare_runtime_action(&json!({"action":"rx_mute_toggle","target":"peers"})).unwrap();
        for muted in [true, false] {
            host.runtime
                .management_action(port, "operator", &toggle, clock)
                .unwrap();
            assert_eq!(activity.rx_muted(), muted);
        }
        let reopened = activity.receive_epoch();
        assert_ne!(reopened, offered_epoch);
        assert_eq!(reader.render(&mut [0.0; 4096]), Ok(0));
        assert!(reader.observe().unwrap().available_samples < 2400);

        // A nondecreasing clock may repeat. The retained packet's original
        // birth equals the new floor, so the saved receipt must still deny it.
        assert_eq!(offer(&mut radio, 2400, &pending, at), Ok(160));
        assert_eq!(radio.take_meter_credit(), Some((1, offered_epoch)));
        assert_eq!(radio.deadline(at), None);
        assert!(!radio.incoming.signals().output_radio_keyed(reopened));

        let fresh = at + 20_000_000;
        assert_eq!(offer(&mut radio, 2560, &[0.25; 160], fresh), Ok(160));
        assert_eq!(radio.take_meter_credit(), Some((1, reopened)));
        assert!(radio.incoming.signals().output_radio_keyed(reopened));
        reply.retire();
    });
}
