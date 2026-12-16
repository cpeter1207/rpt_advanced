//! A reversible, credential-free extension to the existing listener role.
//! The frame carries only each numeric binding and its resolved audio policy.
use super::{
    Authority, EXCHANGE, ErrorKind, LIMIT, Listener, Session, Uuid, Value, io, json, timeout,
};
use std::{collections::BTreeMap, num::NonZeroU64, sync::Arc};

/// The station keeps the exact table used to authorize each new call.
pub struct ListenerAccount {
    /// One exact controller authority, including the registered generation.
    pub authority: Authority,
    /// Minimum, initial and maximum in milliseconds.
    pub jitter_ms: [u32; 3],
    /// Per-remote codec orders, with the empty key as default.
    pub codecs: BTreeMap<String, Arc<[String]>>,
}

/// A complete bounded selection ready for one grouped transaction.
pub struct Selection {
    ticket: NonZeroU64,
    basis: Option<NonZeroU64>,
    rows: BTreeMap<Uuid, ListenerAccount>,
    body: Value,
}

impl Selection {
    /// Prepare and bound the full wire frame before touching the live worker.
    pub fn new(
        ticket: NonZeroU64,
        basis: Option<NonZeroU64>,
        accounts: impl IntoIterator<Item = ListenerAccount>,
    ) -> io::Result<Self> {
        let mut rows = BTreeMap::new();
        let mut external = serde_json::Map::new();
        for row in accounts {
            let a = row.authority;
            let key = Uuid::from_bytes(a.station);
            let policy = row
                .codecs
                .iter()
                .map(|(key, order)| (key, json!(&**order)))
                .collect::<BTreeMap<_, _>>();
            let record = json!({"node":a.wire,"port":a.port,"account_id":Uuid::from_bytes(a.account),
                "generation":a.generation,"jitter_ms":row.jitter_ms,"codecs":policy});
            external.insert(key.to_string(), record);
            if rows.insert(key, row).is_some() {
                return Err(ErrorKind::InvalidInput.into());
            }
        }
        let body = json!({"ticket":ticket,"phase":"apply","basis":basis.map_or(0,NonZeroU64::get),"rows":external});
        // All four UUIDs have a fixed canonical width.
        let nil = Uuid::nil();
        let grant = json!({"station":nil,"worker":nil,"request_id":nil,"listener_id":nil});
        let mut buffer = [0u8; LIMIT as usize];
        serde_json::to_writer(
            &mut buffer[..],
            &json!({"grant":grant,"op":{"transition":body}}),
        )
        .map_err(|_| ErrorKind::InvalidInput)?;
        Ok(Self {
            ticket,
            basis,
            rows,
            body,
        })
    }
}

#[derive(Default)]
pub(super) struct Table {
    active: Option<Selection>,
    pending: Option<Selection>,
}

impl Table {
    pub(super) fn current(&self) -> io::Result<&Selection> {
        self.active
            .as_ref()
            .filter(|_| self.pending.is_none())
            .ok_or(ErrorKind::PermissionDenied.into())
    }
}

impl Selection {
    pub(super) fn ticket(&self) -> NonZeroU64 {
        self.ticket
    }

    pub(super) fn resolve(
        &self,
        identity: &Value,
        remote: &str,
    ) -> io::Result<(&ListenerAccount, Vec<String>)> {
        let id: Uuid = serde_json::from_value(identity["port_id"].clone())
            .map_err(|_| ErrorKind::InvalidData)?;
        let row = self.rows.get(&id).ok_or(ErrorKind::InvalidData)?;
        let codecs = row
            .codecs
            .get(remote)
            .or_else(|| row.codecs.get(""))
            .ok_or(ErrorKind::PermissionDenied)?;
        Ok((row, codecs.to_vec()))
    }
}

impl Session {
    async fn transition(&mut self, body: &Value, success: &str) -> io::Result<bool> {
        let grant = &self.grant;
        let response = timeout(EXCHANGE, async {
            self.channel
                .send(&json!({"grant":grant,"op":{"transition":body}}))
                .await?;
            self.channel.receive().await
        })
        .await??;
        let expected = json!({"grant":grant,"state":success,"ticket":body["ticket"]});
        if response == expected {
            return Ok(true);
        }
        if response == json!({"grant":grant,"state":"refused","ticket":body["ticket"]}) {
            return Ok(false);
        }
        Err(ErrorKind::InvalidData.into())
    }
}

impl Listener {
    /// Keep the incumbent selected and retain a journal even on explicit
    /// refusal. Only an exact reverse may recover from a partial bind.
    pub async fn apply(mut self, update: Selection) -> io::Result<(Self, bool)> {
        let session = &mut self.active.session;
        let table = session.table.as_ref().ok_or(ErrorKind::InvalidInput)?;
        if table.pending.is_some() || update.basis != table.active.as_ref().map(Selection::ticket) {
            return Err(ErrorKind::InvalidInput.into());
        }
        let applied = session.transition(&update.body, "applied").await?;
        session.table.as_mut().unwrap().pending = Some(update);
        Ok((self, applied))
    }

    async fn step(mut self, ticket: NonZeroU64, phase: &str, success: &str) -> io::Result<Self> {
        let session = &mut self.active.session;
        let table = session.table.as_ref().ok_or(ErrorKind::InvalidInput)?;
        table
            .pending
            .as_ref()
            .filter(|selection| selection.ticket == ticket)
            .ok_or(ErrorKind::InvalidInput)?;
        let body = json!({"ticket":ticket,"phase":phase});
        if !session.transition(&body, success).await? {
            return Err(ErrorKind::Other.into());
        }
        Ok(self)
    }

    /// Confirm candidate publication while continuing to fence admission.
    pub async fn publish(self, ticket: NonZeroU64) -> io::Result<Self> {
        self.step(ticket, "publish", "published").await
    }

    /// Release the original listener membership once Product commits.
    pub async fn finish(self, ticket: NonZeroU64) -> io::Result<Self> {
        let mut listener = self.step(ticket, "finish", "finished").await?;
        let table = listener.active.session.table.as_mut().unwrap();
        table.active = table.pending.take();
        Ok(listener)
    }

    /// Restore the incumbent before releasing the station fence.
    pub async fn reverse(self, ticket: NonZeroU64) -> io::Result<Self> {
        let mut listener = self.step(ticket, "reverse", "reversed").await?;
        listener.active.session.table.as_mut().unwrap().pending = None;
        Ok(listener)
    }
}
