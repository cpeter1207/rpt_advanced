use super::*;
use std::cell::Cell;

#[tokio::test]
async fn linked_text_withdrawal_stops_an_unresponsive_read_before_repolling() {
    let withdrawn = Cell::new(false);
    let pending = poll_fn(|_| {
        assert!(!withdrawn.replace(true), "repoll after retirement");
        Poll::<io::Result<usize>>::Pending
    });
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        checked(pending, &|| withdrawn.get()),
    )
    .await
    .unwrap();
    assert_eq!(result, Err(MediaError::Cancelled));

    withdrawn.set(false);
    let completing = async {
        withdrawn.set(true);
        Ok(441)
    };
    assert_eq!(
        checked(completing, &|| withdrawn.get()).await,
        Err(MediaError::Cancelled)
    );
}

#[tokio::test]
async fn linked_text_transport_preserves_first_failure_and_successful_completion() {
    for (kind, expected) in [
        (io::ErrorKind::Other, MediaError::ProcessFailed),
        (io::ErrorKind::InvalidData, MediaError::InvalidOutput),
        (io::ErrorKind::BrokenPipe, MediaError::Io),
    ] {
        assert_eq!(
            checked::<usize>(async { Err(kind.into()) }, &|| false).await,
            Err(expected)
        );
    }
    assert_eq!(checked(async { Ok(441) }, &|| false).await, Ok(441));
}

#[test]
fn linked_text_reader_preserves_prefix_rate_and_terminal_failure() {
    use crate::media::tests::{Scratch, WAVE};
    use rpt_advanced_core::media::UploadedSound;
    use rptadv_media_ipc::{Channel, Identity, Input, PcmWriter, admit, prepare_stream};
    use tokio::{net::UnixListener, time::timeout};

    // A sealed file uses the same bounded PCM framing. Exercise the consumer
    // without issuing a speech request outside the checked service pair.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let uid = rptadv_station_ipc::service_uid();
    let clip = UploadedSound::from_base64(WAVE).unwrap();
    let budget = Duration::from_secs(3);
    for completed in [true, false] {
        let dir = Scratch::private();
        let path = dir.0.join("pcm");
        let id = Identity::new();
        let stream = runtime.block_on(async {
            let listener = UnixListener::bind(&path).unwrap();
            let worker = async {
                let (socket, _) = listener.accept().await.unwrap();
                let mut channel = Channel::negotiate(socket, uid).await.unwrap();
                let (grant, source) = admit(&mut channel, Uuid::new_v4()).await.unwrap();
                assert!(matches!(source, Input::File(_, true)));
                assert_eq!((grant.station, grant.catalog), (id.station, id.catalog));
                let mut writer = PcmWriter::start(&mut channel, grant, 8_000).await.unwrap();
                writer.write(&[0.125, -0.25]).await.unwrap();
                writer.finish(completed).await.unwrap();
            };
            let input = Input::file(clip.bytes(), true).unwrap();
            let open = prepare_stream(&path, uid, id, input, budget);
            let (served, reply) = tokio::join!(timeout(budget, worker), open);
            served.unwrap();
            reply.unwrap()
        });
        let mut reader = Reader(&runtime, stream);
        let mut samples = [0.0; PCM_CHUNK];
        assert_eq!(reader.rate(), 8_000);
        assert_eq!(reader.read(&mut samples, &|| false), Ok(2));
        assert_eq!(samples[..2], [0.125, -0.25]);
        let end = reader.read(&mut samples, &|| false);
        if completed {
            assert_eq!(end, Ok(0));
        } else {
            assert_eq!(end, Err(MediaError::ProcessFailed));
        }
    }
}
