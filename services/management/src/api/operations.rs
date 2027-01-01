//! Conditional edits, occurrence claims and restart-safe job identities.
use super::*;
use crate::{destination, system};

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Draft {
    #[serde(default)]
    submitted: bool,
    action: Option<Action>,
}

fn host_zone() -> Option<String> {
    let link = std::fs::canonicalize("/etc/localtime").ok()?;
    Some(
        link.strip_prefix("/usr/share/zoneinfo")
            .ok()?
            .to_str()?
            .to_owned(),
    )
}

fn occurrence(policy: &Policy, now: i64) -> Result<Option<schedule::Occurrences>> {
    if !policy.enabled && policy.at.is_empty() {
        return Ok(None);
    }
    schedule::evaluate(&policy.at, host_zone().as_deref(), now).map(Some)
}

impl Entry {
    pub(super) fn automatic(&self) -> bool {
        matches!(self.task, Some(Task::Scheduled | Task::Switch(_)))
            || (self.actor.is_nil()
                && matches!(self.task, Some(Task::Manual(Action::RefreshPackages {}))))
    }
}

impl Task {
    fn package_job(&self) -> bool {
        matches!(
            self,
            Task::Manual(
                Action::UpgradePackage { .. }
                    | Action::UpgradeAllPackages {}
                    | Action::RollbackPackage { .. }
                    | Action::RefreshPackages {}
            )
        )
    }
}

impl Ledger {
    /// Reuse the durable worker queue, leaving interactive jobs and backups first.
    pub(crate) fn refresh_if_due(&mut self, now: i64) {
        if self.last_package_refresh == 0 {
            self.last_package_refresh = now;
        }
        if now.saturating_sub(self.last_package_refresh) >= 900
            && !self.entries.iter().any(Entry::active)
        {
            let mut row = self.fresh(Uuid::new_v4(), Uuid::nil());
            row.task = Some(Task::Manual(Action::RefreshPackages {}));
            row.configuration = json!({"submitted":true,"action":{"action":"refresh_packages"}});
            row.receipt = json!({"state":"queued"});
            self.last_package_refresh = now;
            self.append_automatic(row);
        }
    }

    fn room(&self, submitting: bool) -> Result<()> {
        if (submitting && self.entries.iter().any(Entry::active))
            || self
                .entries
                .iter()
                .filter(|row| row.boot == self.boot && !row.automatic())
                .count()
                >= LIMIT
        {
            return Err("busy");
        }
        Ok(())
    }

    // Server-generated IDs can expire without allowing a repeated client submission.
    fn append_automatic(&mut self, row: Entry) {
        let mut automatic = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.automatic());
        if let Some((first, _)) = automatic.next()
            && automatic.count() >= LIMIT - 1
        {
            self.entries.remove(first);
        }
        self.entries.push(row);
    }

    fn fresh(&self, request: Uuid, actor: Uuid) -> Entry {
        Entry {
            boot: self.boot,
            request,
            actor,
            id: Uuid::new_v4(),
            identity: None,
            configuration: json!({}),
            task: None,
            receipt: json!({"state":"draft"}),
            submitted_from: None,
        }
    }

    pub(super) fn operation(
        &mut self,
        req: &Request,
        identity: &Identity,
        actor: Uuid,
    ) -> Result<Reply> {
        let mut parts = req.path.split('/').skip(1);
        let mut part = || {
            parts
                .next()
                .and_then(|s| s.parse::<Uuid>().ok())
                .ok_or("missing")
        };
        let (boot, request) = (part()?, part()?);
        let index = self
            .entries
            .iter()
            .position(|row| row.boot == boot && row.request == request);
        let previous = index.map(|i| &self.entries[i]);
        if boot != self.boot && previous.is_none() {
            return Err("expired");
        }
        if req.method == "GET" {
            return previous.map(Entry::reply).ok_or("missing");
        }
        let (projection, created) = if let Some(row) = previous {
            if row.actor != actor {
                return Err("forbidden");
            }
            let same_creation = req.create
                && req.method == "PUT"
                && req.body == json!({"configuration":row.configuration});
            if same_creation
                || row.submitted_from.as_ref().is_some_and(|(tag, input)| {
                    req.etag.as_ref() == Some(tag) && req.body == *input
                })
            {
                return Ok(row.reply());
            }
            if req.create {
                return Err("stale");
            }
            if row.task.is_some() {
                return Err("frozen");
            }
            (req.edit(&row.reply())?, false)
        } else {
            if req.method != "PUT" {
                return Err("missing");
            }
            if !req.create {
                return Err("precondition_required");
            }
            (req.project(&Value::Null)?, true)
        };
        let draft: Draft = serde_json::from_value(projection.clone()).map_err(|_| "invalid")?;
        if let Some(
            Action::UpgradePackage {
                package_id,
                candidate_version,
            }
            | Action::RollbackPackage {
                package_id,
                candidate_version,
            },
        ) = &draft.action
        {
            system::validate(package_id, candidate_version)?;
        }
        if let Some(Action::Service { unit, operation }) = &draft.action {
            system::services::validate(unit, operation)?;
        }
        if let Some(Action::ConfigureClock {
            timezone,
            pool,
            ntp,
            local_time,
        }) = &draft.action
        {
            system::validate_clock(timezone, pool, *ntp, local_time.as_deref())?;
        }
        if created {
            self.room(false)?;
        }
        let task = if draft.submitted {
            let task = Task::Manual(draft.action.ok_or("invalid")?);
            if self
                .entries
                .iter()
                .filter(|entry| entry.active())
                .any(|entry| {
                    !task.package_job() || !entry.task.as_ref().is_some_and(Task::package_job)
                })
            {
                return Err("busy");
            }
            Some(task)
        } else {
            None
        };
        let mut row = self.fresh(request, actor);
        row.configuration = projection;
        if let Some(task) = task {
            row.task = Some(task);
            row.identity = Some(identity.clone());
            row.receipt = json!({"state":"queued"});
            row.submitted_from = req.etag.clone().map(|tag| (tag, req.body.clone()));
        }
        let mut reply = row.reply();
        reply.status = if draft.submitted {
            202
        } else if created {
            201
        } else {
            200
        };
        // A newly submitted operation can have been a draft for months.
        // Its receipt belongs at the time of submission, not draft creation.
        if let Some(i) = index {
            self.entries.remove(i);
        }
        self.entries.push(row);
        Ok(reply)
    }

    fn schedule_reply(&self, now: i64) -> Result<Reply> {
        let state = occurrence(&self.policy, now)?;
        let latest = self
            .entries
            .iter()
            .rev()
            .find(|e| matches!(e.task, Some(Task::Scheduled)));
        Ok(Reply::hal(
            "backup-schedule/",
            json!({"configuration":self.policy,
            "status":{"generation":self.generation,"timezone":state.as_ref().map(|s|&s.zone),
                "next_occurrence":state.and_then(|s|s.next).filter(|_|self.policy.enabled)},
            "_links":{"rpt:latest":latest.map(Entry::link)}}),
        ))
    }
    pub(super) fn edit_schedule(&mut self, req: &Request, now: i64) -> Result<Reply> {
        let reply = self.schedule_reply(now)?;
        if req.method == "GET" {
            return Ok(reply);
        }
        let policy: Policy =
            serde_json::from_value(req.edit(&reply)?).map_err(|_| "invalid_schedule")?;
        occurrence(&policy, now)?;
        self.policy = policy;
        self.generation = Uuid::new_v4();
        self.schedule_reply(now)
    }
    /// Called by the systemd timer. Commit this transaction before dispatch.
    pub fn tick(&mut self, now: i64) -> Result<()> {
        if !self.policy.enabled {
            return Ok(());
        }
        if let Some(instant) = occurrence(&self.policy, now)?.and_then(|state| state.due) {
            if self
                .claim
                .is_some_and(|(g, t)| g == self.generation && t >= instant)
            {
                return Ok(());
            }
            self.room(true)?;
            let mut row = self.fresh(Uuid::new_v4(), Uuid::nil());
            row.configuration = json!({"submitted":true,"action":{"action":"create_backup"}});
            row.task = Some(Task::Scheduled);
            row.receipt =
                json!({"state":"queued","occurrence":instant,"generation":self.generation});
            self.claim = Some((self.generation, instant));
            self.append_automatic(row);
        }
        Ok(())
    }

    fn selected(&self, mut current: Value) -> Reply {
        if let Some(entry) = self
            .entries
            .iter()
            .rev()
            .find(|r| matches!(r.task, Some(Task::Switch(_))))
        {
            current["_links"]["rpt:switch"] = entry.link();
            current["status"]["switch"] = entry.receipt.clone();
            if entry.active() {
                current["status"]["pending"] = json!(true);
                current["status"]["requested_destination_id"] =
                    json!(destination::id(&entry.configuration).ok());
                current["configuration"] = entry.configuration.clone();
            }
        }
        Reply::hal("backup-destination/", current)
    }

    pub(super) fn destination(
        &mut self,
        req: &Request,
        identity: &Identity,
        actor: Uuid,
        current: Value,
    ) -> Result<Reply> {
        let before = self.selected(current.clone());
        if req.method == "GET" {
            return Ok(before);
        }
        if current["status"]["pending"] == true {
            return Err("busy");
        }
        self.room(true)?;
        let config = req.edit(&before)?;
        destination::validate(&config)?;
        if config.get("profile").is_some()
            && !current["status"]["profiles"]
                .as_array()
                .is_some_and(|profiles| {
                    profiles
                        .iter()
                        .any(|p| p["profile"] == config["profile"] && p["kind"] == config["kind"])
                })
        {
            return Err("invalid_destination");
        }
        let mut row = self.fresh(Uuid::new_v4(), actor);
        row.identity = Some(identity.clone());
        row.configuration = config.clone();
        row.task = Some(Task::Switch(config));
        row.receipt = json!({"state":"queued"});
        self.append_automatic(row);
        let mut reply = self.selected(current);
        reply.status = 202;
        Ok(reply)
    }

    /// A lost socket reply can repeat only the same durable worker ID.
    pub fn dispatch(&mut self, host: &impl Services) -> Result<()> {
        let Some(row) = self.entries.iter_mut().find(|e| e.active()) else {
            return Ok(());
        };
        let call = if row.receipt["state"] == "queued" {
            if let Some(identity) = &row.identity {
                match host.authorize(identity) {
                    Ok(id) if id == row.actor => (),
                    Err("unavailable") => return Err("unavailable"),
                    _ => {
                        row.receipt = json!({"state":"failed","error":"forbidden"});
                        row.identity = None;
                        return Ok(());
                    }
                }
            }
            Call::Run {
                id: row.id,
                task: row.task.clone().ok_or("storage")?,
            }
        } else {
            Call::Receipt { id: row.id }
        };
        row.receipt = host.query(call)?;
        row.identity = None;
        Ok(())
    }
}
