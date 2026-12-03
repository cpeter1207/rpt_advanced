use super::*;
use crate::voice_storage::{decode_clip, publish_recording};

pub(super) struct Edit {
    pub owner: Id,
    pub scope: Scope,
    pub member: Option<Id>,
    pub minutes: u32,
    pub data: Vec<u8>,
}

pub(super) struct Publisher {
    pub writer: std::sync::Weak<SyncSender<WriteRequest>>,
    pub busy: Arc<std::sync::atomic::AtomicBool>,
}

impl Publisher {
    pub(super) fn submit(&self, edit: Edit) -> Result<Id, Fault> {
        let writer = self.writer.upgrade().ok_or(Fault::Unavailable)?;
        self.busy
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .map_err(|_| Fault::Conflict)?;
        let (reply, receive) = mpsc::sync_channel(1);
        if writer
            .try_send(WriteRequest::RecordedAnnouncement(edit, reply))
            .is_err()
        {
            self.busy.store(false, std::sync::atomic::Ordering::Release);
            return Err(Fault::Unavailable);
        }
        // Only the private voice and management workers wait here, never the controller owner.
        receive.recv().map_err(|_| Fault::DurabilityUnknown)?
    }
}

impl<R: Runtime> Backend<R> {
    pub(super) fn record_announcement(&self, edit: Edit) -> Result<Id, Fault> {
        if edit.minutes == 0 {
            return Err(Fault::Invalid);
        }
        let port = match edit.scope {
            Scope::Site(_) => None,
            Scope::Port(id) => Some(id),
        };
        let access = self.access.as_ref().ok_or(Fault::Forbidden)?;
        let require_grant = || -> Result<(), Fault> {
            access
                .account_authority(edit.owner)?
                .permits(access::Permission::AnnouncementManagement, port)
                .then_some(())
                .ok_or(Fault::Forbidden)
        };
        require_grant()?;
        if edit.data.is_empty() && edit.member.is_none() {
            return Err(Fault::Invalid);
        }
        if !edit.data.is_empty() {
            let audio = decode_clip(&edit.data, 48_000 * 120).map_err(|_| Fault::Invalid)?;
            if audio.samples.is_empty() {
                return Err(Fault::Invalid);
            }
        }
        let progress = self.save_progress.track();
        let guard = self.store.files.try_edit().map_err(lock_error)?;
        self.admit_writer(&guard, None)?;
        let tx = Transaction::new(&guard, self.store.limits).with_write_key(&self.key);
        let selected = tx.inspect()?;
        let registry = selected.desired.manifest().registry();
        if registry.binding(edit.scope, Kind::Metadata).is_none() {
            return Err(Fault::Missing);
        }
        let mut graph = Graph::selected(&selected.desired);
        let binding = if let Some(member) = edit.member {
            registry
                .by_id(member)
                .filter(|binding| binding.kind == Kind::Announcement && binding.scope == edit.scope)
                .ok_or(Fault::Missing)?
        } else {
            let selected: BTreeSet<_> = registry
                .members()
                .iter()
                .filter_map(|(binding, key)| {
                    (binding.kind == Kind::Announcement && binding.scope == edit.scope)
                        .then_some(key.as_str())
                })
                .collect();
            let prefix = "recorded-announcement";
            let name = std::iter::once(prefix.to_owned())
                .chain((2..=selected.len() + 1).map(|index| format!("{prefix}-{index}")))
                .find(|name| !selected.contains(name.as_str()))
                .ok_or(Fault::Conflict)?;
            graph.create(
                edit.scope,
                Kind::Announcement,
                Some(rpt_advanced_core::config::resources::PortKey::new(name)),
            )?
        };
        let mut fields = selected
            .desired
            .verified_objects()
            .find(|(id, _)| *id == binding.id)
            .map(|(_, bytes)| rptadv_json::decode_value(bytes).map_err(|_| Fault::Storage))
            .transpose()?
            .and_then(|mut envelope| {
                envelope
                    .get_mut("configuration")
                    .and_then(Value::as_object_mut)
                    .map(std::mem::take)
            })
            .unwrap_or_default();

        let recording = if edit.data.is_empty() {
            None
        } else {
            let path = self
                .store
                .voice_root()
                .join(format!("announcement-{}.opus", fresh()?));
            let file = path.to_str().ok_or(Fault::Invalid)?;
            for field in [
                "file_contents",
                "content",
                "locales",
                "speech",
                "morse",
                "tone",
            ] {
                fields.remove(field);
            }
            fields.insert("file".into(), json!(file));
            Some(path)
        };
        fields.insert(
            "timing".into(),
            json!({"interval_ms": u64::from(edit.minutes) * 60_000}),
        );
        graph.replace(binding, fields)?;
        let revision = fresh()?;
        let manifest = graph.manifest(revision)?;
        // The configuration never references a half-written or overwritten recording.
        if let Some(path) = &recording {
            publish_recording(&self.store.voice_root(), path, &edit.data)
                .map_err(|_| Fault::Storage)?;
        }
        let zone = crate::schedule_zone::capture();
        let prepared = self.publish_graph(
            (&tx, &selected),
            (&graph, &manifest),
            &[],
            &progress,
            zone.as_deref(),
            || require_grant().map_err(|_| TransactionError::Conflict),
        );
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(fault) => {
                if !matches!(fault, Fault::Storage | Fault::DurabilityUnknown)
                    && let Some(recording) = recording
                {
                    let _ = std::fs::remove_file(recording);
                }
                return Err(fault);
            }
        };
        drop(guard);
        drop(progress);
        let revision = revision.to_string();
        let outcome = self.adopt(&revision, prepared);
        self.finish_adoption(&revision, outcome)?;
        if outcome != Activation::Confirmed {
            return Err(Fault::Unavailable);
        }
        Ok(binding.id)
    }
}
