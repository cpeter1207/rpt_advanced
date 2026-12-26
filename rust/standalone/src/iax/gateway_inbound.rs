//! Station-side negotiation for one remotely admitted grouped AllStarLink leg.

use super::{gateway_outbound::Media, gateway_text};
use gateway_pcm::{PcmGrant, Pump, Sdk};
use rptadv_peer_support::allstarlink::group::{InboundOffer, Listener};
use std::{io, os::fd::AsFd};
use uuid::Uuid;

/// All handles belong to the same successful, authenticated attachment.
pub(crate) struct Prepared {
    pub(crate) media: Media,
    pub(crate) pump: Pump,
    pub(crate) text: gateway_text::Transport,
    pub(crate) grant: serde_json::Value,
    pub(crate) endpoint: Uuid,
    pub(crate) sequence: u64,
}

pub(crate) async fn attach(
    sdk: &Sdk,
    offer: InboundOffer,
    current: impl FnMut() -> bool,
) -> io::Result<(Listener, Option<Prepared>)> {
    let (listener, approved) = offer
        .approve(
            current,
            || sdk.now_ns(),
            |parent, lease| {
                let pcm = sdk.offer(
                    parent.as_fd(),
                    &PcmGrant {
                        station: *lease.station.as_bytes(),
                        worker: *lease.worker.as_bytes(),
                        endpoint: *lease.endpoint.as_bytes(),
                        generation: lease.generation.get(),
                        downlink: 0,
                        uplink: 0,
                        expires: u64::MAX,
                        rate: lease.rate,
                    },
                )?;
                Ok((pcm, gateway_text::offer(parent)?))
            },
        )
        .await?;
    let Some(approved) = approved else {
        return Ok((listener, None));
    };
    let (offer, child) = approved.handle;
    let (mut pump, audio) = offer.confirm()?;
    let events = pump.open_events()?;
    let scheduled = pump.open_scheduled_send()?;
    let (text_owner, text) = gateway_text::Transport::attached_radio(child);
    let media = Media {
        audio,
        events,
        scheduled,
        text,
        codec: approved.codec,
        rate: approved.rate,
        origin_ns: approved.origin_ns,
        endpoint: approved.endpoint,
    };
    Ok((
        listener,
        Some(Prepared {
            media,
            pump,
            text: text_owner,
            grant: approved.control_grant,
            endpoint: approved.endpoint,
            sequence: approved.generation.get(),
        }),
    ))
}
