//! One bounded incoming listen turn on the authenticated group grant.
use super::*;
use std::{net::IpAddr, time::Duration};

const LISTEN_EXCHANGE: Duration = Duration::from_secs(4);

/// Identity observed by the worker and tied to a committed host selection.
/// This is not an admission decision; only Product can authorize the source.
pub struct InboundCaller {
    /// Exact local account and selection generation.
    pub authority: Authority,
    /// Numeric node label received from the caller.
    pub remote: String,
    /// Actual source address observed by the worker.
    pub source: IpAddr,
}

/// Outcome of one turn, with the exclusive control owner consumed on errors.
pub enum InboundTurn {
    /// No incoming call was offered during the bounded turn.
    Idle(Listener),
    /// Exact offer waiting for the station, never an attached or keyed endpoint.
    Offered(InboundOffer),
}

/// An authorization question that retains the single ordered listener owner.
pub struct InboundOffer {
    listener: Listener,
    endpoint: Uuid,
    setup_expires: NonZeroU64,
    caller: InboundCaller,
    question: Value,
    refused: Value,
}

impl Listener {
    /// Request at most one incoming call for the currently committed accounts.
    /// The absolute monotonic deadline is the one approved by the station.
    /// A failed or cancelled turn retires the control owner.
    pub async fn poll_inbound(mut self, expires: NonZeroU64) -> io::Result<InboundTurn> {
        let ticket = self.selected().ok_or(ErrorKind::NotConnected)?.ticket();
        let sequence = self
            .call_sequence
            .checked_add(1)
            .ok_or(ErrorKind::InvalidInput)?;
        self.call_sequence = sequence;
        let endpoint = Uuid::new_v4();
        let grant = &self.worker.grant;
        let request = json!({"grant":grant,"op":{"listen":{"endpoint":endpoint,
            "sequence":sequence,"expires":expires,"ticket":ticket,"lease":"shared","events":"asl-v2","text":"asl-radio-ingress-v1"}}});
        let refused = json!({"grant":grant,"endpoint":endpoint,"sequence":sequence,
            "ticket":ticket,"lease":"shared","state":"refused"});
        let mut question = refused.clone();
        question["state"] = json!("listening");
        let offer = timeout(LISTEN_EXCHANGE, async {
            self.worker.channel.send(&request).await?;
            let ready = self.worker.channel.receive().await?;
            if ready == refused {
                return Ok::<_, io::Error>(None);
            }
            if ready != question {
                return Err(ErrorKind::InvalidData.into());
            }
            let offer = self.worker.channel.receive().await?;
            Ok((offer != refused).then_some(offer))
        })
        .await??;
        let Some(offer) = offer else {
            return Ok(InboundTurn::Idle(self));
        };
        let station = offer["port_id"]
            .as_str()
            .and_then(|value| value.parse::<Uuid>().ok())
            .ok_or(ErrorKind::InvalidData)?;
        let authority = self
            .selected()
            .and_then(|selection| selection.account(&station))
            .ok_or(ErrorKind::PermissionDenied)?
            .authority;
        let remote = offer["remote"]
            .as_str()
            .filter(|name| {
                (1..=63).contains(&name.len()) && name.bytes().all(|c| c.is_ascii_digit())
            })
            .ok_or(ErrorKind::InvalidData)?;
        let source = offer["source"]
            .as_str()
            .and_then(|value| value.parse::<IpAddr>().ok())
            .ok_or(ErrorKind::InvalidData)?;
        question["state"] = json!("authorize");
        question["port_id"] = json!(station);
        question["remote"] = json!(remote);
        question["source"] = json!(source);
        if offer != question {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok(InboundTurn::Offered(InboundOffer {
            listener: self,
            endpoint,
            setup_expires: expires,
            caller: InboundCaller {
                authority,
                remote: remote.into(),
                source,
            },
            question,
            refused,
        }))
    }
}

impl InboundOffer {
    /// The current exact port/remote/source tuple for station policy.
    pub fn caller(&self) -> &InboundCaller {
        &self.caller
    }

    /// Refuse this offer without establishing an audio route or mutating membership.
    pub async fn deny(mut self) -> io::Result<Listener> {
        self.question["state"] = json!("deny");
        let channel = &mut self.listener.worker.channel;
        timeout(EXCHANGE, async {
            channel.send(&self.question).await?;
            if channel.receive().await? != self.refused {
                return Err(ErrorKind::InvalidData.into());
            }
            Ok::<_, io::Error>(())
        })
        .await??;
        Ok(self.listener)
    }
}

struct Answered {
    codec: String,
    rate: u32,
    origin_ns: u64,
    attached: Value,
}

fn answered_receipt(
    refused: &Value,
    port_id: Uuid,
    response: &Value,
    codecs: &[String],
    now: u64,
) -> io::Result<Answered> {
    let codec = response["codec"]
        .as_str()
        .filter(|codec| codecs.iter().any(|allowed| allowed == *codec))
        .ok_or(ErrorKind::InvalidData)?;
    let rate = response["rate"]
        .as_u64()
        .filter(|rate| (8000..=48000).contains(rate))
        .ok_or(ErrorKind::InvalidData)? as u32;
    let origin_ns = response["origin_ns"]
        .as_u64()
        .filter(|origin| *origin <= now)
        .ok_or(ErrorKind::InvalidData)?;
    let mut exact = refused.clone();
    exact["state"] = json!("answered");
    exact["port_id"] = json!(port_id);
    exact["codec"] = json!(codec);
    exact["rate"] = json!(rate);
    exact["origin_ns"] = json!(origin_ns);
    exact["events"] = json!("asl-v2");
    exact["text"] = json!("asl-radio-ingress-v1");
    if exact != *response {
        return Err(ErrorKind::InvalidData.into());
    }
    exact["state"] = json!("attached");
    Ok(Answered {
        codec: codec.to_owned(),
        rate,
        origin_ns,
        attached: exact,
    })
}

/// Exact negotiated media endpoint, before its fd is confirmed.
pub struct StationMediaOffer {
    /// Controller identity in the grant.
    pub station: Uuid,
    /// Worker identity verified against the transport peer.
    pub worker: Uuid,
    /// Unique endpoint in this call turn.
    pub endpoint: Uuid,
    /// Nonrepeating generation owned by this call.
    pub generation: NonZeroU64,
    /// Confirmed native sample rate.
    pub rate: u32,
}

/// An exact approved connection and its shared SDK handle.
pub struct ApprovedMedia<P> {
    /// Exact grant and lease identity for the isolated child transport.
    pub control_grant: Value,
    /// Unique endpoint in the confirmed call.
    pub endpoint: Uuid,
    /// Nonrepeating generation of this confirmed call.
    pub generation: NonZeroU64,
    /// Pending shared SDK offer to confirm before handing off to Product.
    pub handle: P,
    /// Codec named in the exact selected account policy.
    pub codec: String,
    /// Native PCM frames per second.
    pub rate: u32,
    /// Monotonic clock origin reported by the worker.
    pub origin_ns: u64,
}

impl InboundOffer {
    /// Allow this exact offer while the existing Product proof remains current.
    /// The shared SDK supplies the descriptor and retains its opaque ownership.
    /// An uncertain receipt retires the listener and drops any pending offer.
    pub async fn approve<P>(
        mut self,
        mut current: impl FnMut() -> bool,
        clock: impl Fn() -> u64,
        begin_media: impl FnOnce(&UnixStream, StationMediaOffer) -> io::Result<P>,
    ) -> io::Result<(Listener, Option<ApprovedMedia<P>>)> {
        let expires = self.setup_expires.get();
        let mut live = || current() && clock() < expires;
        if !live() {
            return self.deny().await.map(|listener| (listener, None));
        }
        let port = Uuid::from_bytes(self.caller.authority.station);
        let row = self
            .listener
            .selected()
            .and_then(|selection| selection.account(&port))
            .filter(|row| row.authority == self.caller.authority)
            .ok_or(ErrorKind::PermissionDenied)?;
        let codecs = row
            .codecs
            .get(&self.caller.remote)
            .or_else(|| row.codecs.get(""))
            .ok_or(ErrorKind::PermissionDenied)?
            .clone();
        self.question["state"] = json!("allow");
        let station = self.listener.worker.grant["station"]
            .as_str()
            .and_then(|value| value.parse::<Uuid>().ok())
            .ok_or(ErrorKind::InvalidData)?;
        let worker = self.listener.incarnation();
        let generation =
            NonZeroU64::new(self.listener.call_sequence).ok_or(ErrorKind::InvalidData)?;
        let control_grant = self.listener.worker.grant.clone();
        let channel = &mut self.listener.worker.channel;
        let accepted = timeout(LISTEN_EXCHANGE, async {
            channel.send(&self.question).await?;
            let response = channel.receive().await?;
            if response == self.refused {
                return Ok::<_, io::Error>(None);
            }
            let answer = answered_receipt(&self.refused, port, &response, &codecs, clock())?;
            if !live() {
                return Err(ErrorKind::PermissionDenied.into());
            }
            let handle = begin_media(
                channel.as_ref(),
                StationMediaOffer {
                    station,
                    worker,
                    endpoint: self.endpoint,
                    generation,
                    rate: answer.rate,
                },
            )?;
            let receipt = channel.receive().await?;
            if receipt == self.refused {
                return Ok(None);
            }
            if receipt != answer.attached {
                return Err(ErrorKind::InvalidData.into());
            }
            if !live() {
                return Err(ErrorKind::PermissionDenied.into());
            }
            Ok(Some(ApprovedMedia {
                control_grant,
                endpoint: self.endpoint,
                generation,
                handle,
                codec: answer.codec,
                rate: answer.rate,
                origin_ns: answer.origin_ns,
            }))
        })
        .await??;
        Ok((self.listener, accepted))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_peer_answer_preserves_confirmed_codec_rate_clock_and_exact_receipt() {
        let port_id = Uuid::from_bytes([4; 16]);
        let rejected = json!({"state":"refused","grant":{"worker":"here"},"sequence":2});
        let mut response = rejected.clone();
        response["state"] = json!("answered");
        response["port_id"] = json!(port_id);
        response["codec"] = json!("ulaw");
        response["rate"] = json!(8000);
        response["origin_ns"] = json!(74);
        response["events"] = json!("asl-v2");
        response["text"] = json!("asl-radio-ingress-v1");
        let codecs = [String::from("ulaw")];
        let got = answered_receipt(&rejected, port_id, &response, &codecs, 100).unwrap();
        assert_eq!(
            (got.codec.as_str(), got.rate, got.origin_ns),
            ("ulaw", 8000, 74)
        );
        assert_eq!(got.attached["state"], "attached");
        assert_eq!(got.attached["port_id"], json!(port_id));
        assert_eq!(got.attached["text"], "asl-radio-ingress-v1");

        let mut no_text = response.clone();
        no_text.as_object_mut().unwrap().remove("text");
        assert!(answered_receipt(&rejected, port_id, &no_text, &codecs, 100).is_err());

        for (key, invalid) in [
            ("origin_ns", json!(101)),
            ("codec", json!("alaw")),
            ("rate", json!(7999)),
            ("sequence", json!(3)),
            ("port_id", json!(Uuid::from_bytes([5; 16]))),
            ("events", json!("asl-v1")),
            ("text", json!("asl-v2")),
        ] {
            let mut candidate = response.clone();
            candidate[key] = invalid;
            assert!(answered_receipt(&rejected, port_id, &candidate, &codecs, 100).is_err());
        }
    }
}
