//! Stage and validate before downtime. Persist the exact helper identity before
//! stopping. A boot-time replay never requires network or the original mount.
use super::*;

#[derive(Serialize, Deserialize)]
struct Intent {
    request_id: Uuid,
    backup_id: Uuid,
    destination_id: Uuid,
    store: Store,
    selected: Uuid,
    rollback: Option<Uuid>,
    rolling_back: bool,
    before: String,
    working: String,
    revision: Option<Uuid>,
}

fn text(value: &Value, field: &str) -> Result<String> {
    value[field].as_str().map(String::from).ok_or(RECOVERY)
}

impl Stage {
    fn id(&self) -> Result<Uuid> {
        self.path()
            .file_name()
            .and_then(|s| s.to_str()?.parse().ok())
            .ok_or(STORAGE)
    }
}

impl Intent {
    fn report(&self) -> Value {
        let mut value = json!({
            "request_id":self.request_id,"backup_id":self.backup_id,"destination_id":self.destination_id,
            "revision":self.revision,"rolled_back":self.rolling_back
        });
        if self.rolling_back {
            value["error"] = json!("activation_failed");
        }
        value
    }
}

impl Host<'_> {
    fn journal(&self) -> PathBuf {
        self.state.join("restore.json")
    }

    fn pending(&self) -> Result<Option<Intent>> {
        let path = self.journal();
        if !storage(path.try_exists())? {
            return Ok(None);
        }
        let intent: Intent = serde_json::from_value(crate::load(&path)?).map_err(|_| RECOVERY)?;
        require(intent.store == self.store()?, RECOVERY)?;
        Ok(Some(intent))
    }

    fn retire(&self, intent: &Intent) -> Result<()> {
        storage(fs::remove_file(self.journal()))?;
        storage(storage(File::open(self.state))?.sync_all())?;
        for id in [Some(intent.selected), intent.rollback]
            .into_iter()
            .flatten()
        {
            drop(Stage(Some(self.stages.join(id.to_string()))));
        }
        Ok(())
    }

    fn inspect(&self, store: &Store) -> Result<Value> {
        let info = self.helper(store, "inspect", &store.store_path, &[])?;
        require(
            matches!(
                info["maintenance"]["status"].as_str(),
                Some("none" | "completed")
            ),
            RECOVERY,
        )?;
        Ok(info)
    }

    pub(super) fn restore(
        &self,
        request_id: Uuid,
        backup_id: Uuid,
        destination_id: Uuid,
    ) -> Result<Value> {
        require(self.pending()?.is_none(), RECOVERY)?;
        let store = self.store()?;
        let key = self.key()?;
        let lease = (self.mount)()?;
        require(lease.id() == destination_id, "wrong_destination")?;
        let (record, archive) = fetch(&lease, backup_id, &key)?;
        let owner = storage(fs::metadata(&store.store_path))?.uid();
        let mut source = Stage::create(self.stages, rustix::process::geteuid().as_raw())?;
        let captured = bundle::unpack(&archive, source.path(), store.store_uuid, owner)?;
        let verified = self.helper(
            &store,
            "verify-restore",
            source.path(),
            &[&store.write_key_id],
        )?;
        require(
            verified == captured
                && verified["desired_revision"] == record.binding.revision.to_string(),
            DAMAGED,
        )?;

        let info = self.inspect(&store)?;
        let mut prior = None;
        let (before, working) = if info["status"] == "unselected" {
            ("none".into(), "empty".into())
        } else {
            let rollback = Stage::create(self.stages, owner)?;
            let previous = self.capture(&store, rollback.path())?;
            require(
                previous["state_sha256"] == info["state_sha256"],
                "store_changed",
            )?;
            prior = Some(rollback);
            (text(&info, "state_sha256")?, text(&info, "working_sha256")?)
        };
        let mut intent = Intent {
            request_id,
            backup_id,
            destination_id,
            store,
            selected: source.id()?,
            rollback: prior.as_ref().map(Stage::id).transpose()?,
            rolling_back: false,
            before,
            working,
            revision: None,
        };

        // A directory sync error after rename is ambiguous. Keep both trees
        // even on that failure until the persisted journal can be inspected.
        source.retain();
        if let Some(stage) = prior.as_mut() {
            stage.retain();
        }
        crate::save(&self.journal(), &json!(intent))?;
        (self.stop)()?;
        if let Err(error) = self.offline(&mut intent) {
            // A changed destination before reservation is not a failed
            // activation. Resume the old unit only with proof of no write.
            let current = self.inspect(&intent.store).map_err(|_| RECOVERY)?;
            require(current["state_sha256"] == intent.before, RECOVERY)?;
            let original = text(&current, "desired_revision")?
                .parse()
                .map_err(|_| RECOVERY)?;
            (self.start)(original)?;
            self.retire(&intent)?;
            return Err(error);
        }
        self.activate(intent)
    }

    /// The Product descriptor owns both exact reservation retry and writer
    /// admission. A pre-publication replay must retain the identical locator.
    fn offline(&self, intent: &mut Intent) -> Result<()> {
        if intent.revision.is_none() {
            let source = if intent.rolling_back {
                intent.rollback.ok_or(RECOVERY)?
            } else {
                intent.selected
            };
            let path = self.stages.join(source.to_string());
            let restored = self.helper(
                &intent.store,
                "restore",
                &intent.store.store_path,
                &[
                    path.to_str().ok_or(STORAGE)?,
                    &intent.store.write_key_id,
                    &intent.before,
                    &intent.working,
                ],
            )?;
            intent.revision = Some(text(&restored, "revision")?.parse().map_err(|_| RECOVERY)?);
            crate::save(&self.journal(), &json!(intent))?;
        }
        Ok(())
    }

    pub(super) fn recover(&self) -> Result<Value> {
        let Some(mut pending) = self.pending()? else {
            return Ok(Value::Null);
        };
        self.offline(&mut pending)?;
        Ok(pending.report())
    }

    pub(super) fn finish(&self) -> Result<Value> {
        let Some(intent) = self.pending()? else {
            return Ok(Value::Null);
        };
        self.activate(intent)
    }

    fn activate(&self, mut intent: Intent) -> Result<Value> {
        let revision = intent.revision.ok_or(RECOVERY)?;
        if (self.start)(revision).is_err() {
            // Do not roll back over a different operation or attempt a second rollback.
            require(
                !intent.rolling_back && intent.rollback.is_some(),
                "activation_failed",
            )?;
            let current = self.inspect(&intent.store)?;
            require(
                current["desired_revision"] == revision.to_string(),
                RECOVERY,
            )?;
            intent.before = text(&current, "state_sha256")?;
            intent.working = text(&current, "working_sha256")?;
            intent.rolling_back = true;
            intent.revision = None;
            crate::save(&self.journal(), &json!(intent))?;
            (self.stop)()?;
            self.offline(&mut intent)?;
            (self.start)(intent.revision.ok_or(RECOVERY)?)?;
        }
        let result = intent.report();
        crate::save(&self.state.join("restore-result.json"), &result)?;
        self.retire(&intent)?;
        Ok(result)
    }
}
