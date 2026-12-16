//! Bounded HAL pagination of a single captured status view.
use super::{
    model::{Capture, Owner, RecordKey, Stamp},
    query::Selection,
};
use crate::management::{Fault, Id};
use rptadv_peer_support::https::StatusPage;
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// Includes a margin for HAL links and framing below the listener's 4 MiB budget.
pub(super) const PAGE_BYTES: usize = 4 * 1024 * 1024 - 64 * 1024;
const CAPTURE_BYTES: usize = 24 * 1024 * 1024;

pub(super) struct Pages {
    status: Vec<Value>,
    stamp: Stamp,
    active_revision: Option<String>,
    cursor: u64,
    id: Id,
    selection: Selection,
    bytes: usize,
}

impl Pages {
    pub(super) fn new(capture: Arc<Capture>, selection: Selection, id: Id) -> Result<Self, Fault> {
        Self::build(capture, selection, id, PAGE_BYTES)
    }

    fn build(
        capture: Arc<Capture>,
        selection: Selection,
        id: Id,
        page_limit: usize,
    ) -> Result<Self, Fault> {
        let mut status = Vec::new();
        let mut current = json!({});
        let mut total = 0usize;
        let mut page_size = 2usize;
        for (key, value) in capture
            .records
            .iter()
            .filter(|(record, _)| record.selected(&selection))
        {
            // Charge the full keyed path on each item, even where keys are shared on the page.
            let row_size = serialized_len(value.as_ref())
                .saturating_add(serialized_len(&key.path))
                .saturating_add(64);
            if row_size > page_limit {
                return Err(Fault::TooLarge);
            }
            if page_size.saturating_add(row_size) > page_limit {
                status.push(std::mem::replace(&mut current, json!({})));
                page_size = 2;
            }
            page_size = page_size.saturating_add(row_size);
            total = total.saturating_add(row_size);
            if total > CAPTURE_BYTES {
                return Err(Fault::TooLarge);
            }
            insert(&mut current, key, value.as_ref().clone());
        }
        status.push(current);
        Ok(Self {
            status,
            stamp: capture.stamp.clone(),
            active_revision: capture.active_revision.clone(),
            cursor: capture.cursor,
            id,
            selection,
            bytes: total,
        })
    }

    pub(super) fn selection(&self) -> &Selection {
        &self.selection
    }

    pub(super) fn len(&self) -> usize {
        self.status.len()
    }

    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }

    pub(super) fn page(&self, boot: Id, index: usize) -> Result<StatusPage, Fault> {
        let status = self.status.get(index).ok_or(Fault::Missing)?;
        Ok(StatusPage {
            selector: self.selection.selector.clone(),
            id: self.id.uuid(),
            boot: boot.uuid(),
            active_revision: self.active_revision.clone(),
            utc: self.stamp.utc.clone(),
            monotonic_ms: self.stamp.monotonic_ms,
            cursor: self.cursor,
            selection: json!(self.selection),
            index,
            complete: index + 1 == self.len(),
            status: status.clone(),
        })
    }
}

fn serialized_len<T: serde::Serialize + ?Sized>(value: &T) -> usize {
    serde_json::to_vec(value)
        .expect("serializable public observation")
        .len()
}

fn insert(document: &mut Value, key: &RecordKey, data: Value) {
    let mut object = document.as_object_mut().expect("status map");
    match key.owner {
        Owner::Site => object = map_at(object, "site"),
        Owner::Port(port) => {
            object = map_at(map_at(object, "ports"), &port.to_string());
        }
    }
    let (name, parents) = key.path.split_last().expect("observation path");
    for parent in parents {
        object = map_at(object, parent);
    }
    object.insert(name.clone(), data);
}

fn map_at<'a>(object: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    object
        .entry(key)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .expect("disjoint public record keys")
}

#[cfg(test)]
mod tests {
    use super::super::query::{Query, Topic};
    use super::*;

    #[test]
    fn snapshots_enforce_both_individual_row_and_total_capture_budgets() {
        let port = "361c602c-7664-4600-990d-6bd6cae4b32c".parse().unwrap();
        let capture = || {
            Capture::fixture(
                port,
                Stamp {
                    utc: None,
                    monotonic_ms: 0,
                },
            )
        };
        let selection = Query::parse(None, false).unwrap().selection;
        let add = |capture: &mut Capture, index: usize, value: &Arc<Value>| {
            let name = index.to_string();
            let key = RecordKey::new(
                Owner::Site,
                Some(Topic::Diagnostics),
                &["diagnostics", &name],
                "diagnostic",
                name.clone(),
                None,
            );
            capture.records.insert(key, Arc::clone(value));
        };

        let mut oversized = capture();
        add(
            &mut oversized,
            0,
            &Arc::new(json!({"text": "x".repeat(PAGE_BYTES)})),
        );
        assert!(matches!(
            Pages::new(Arc::new(oversized), selection.clone(), port),
            Err(Fault::TooLarge)
        ));

        let chunk = Arc::new(json!({"text": "x".repeat(PAGE_BYTES - 128)}));
        let mut paged = capture();
        add(&mut paged, 0, &chunk);
        assert_eq!(
            Pages::new(Arc::new(paged), selection.clone(), port)
                .unwrap()
                .len(),
            1
        );
        let mut oversized = capture();
        for index in 0..=CAPTURE_BYTES / PAGE_BYTES {
            add(&mut oversized, index, &chunk);
        }
        assert!(matches!(
            Pages::new(Arc::new(oversized), selection, port),
            Err(Fault::TooLarge)
        ));
    }
}
