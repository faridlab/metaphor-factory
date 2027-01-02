use super::{
    Context, Controls, Fix, Path, PathBuf, Result, Settings, Store, Value, deploy, digest, ensure,
    fs, git, guard, history, json, params, release, safety,
};
use crate::{dit::Tracker, extensions, prompts, run::TaskRef};
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;

struct Incident {
    target: String,
    tracker: String,
    marker: String,
    ticket: String,
    details: Value,
}

impl Incident {
    fn open(store: &Store, id: i64) -> Result<Self> {
        let mut stmt=store.connection.prepare("SELECT target,tracker,marker,json_extract(work,'$.ticket'),details,closed_at,json_extract(details,'$.recovered_at') FROM incidents WHERE id=?1")?;
        let mut rows = stmt.query([id])?;
        let row = rows.next()?.context("unknown incident")?;
        ensure!(
            row.get::<_, Option<i64>>(5)?.is_none() && row.get::<_, Option<i64>>(6)?.is_none(),
            "the incident must be open"
        );
        Ok(Self {
            target: row.get(0)?,
            tracker: row.get(1)?,
            marker: row.get(2)?,
            ticket: row
                .get::<_, Option<String>>(3)?
                .context("wait for the watcher to open a ticket")?,
            details: serde_json::from_str(&row.get::<_, String>(4)?)?,
        })
    }

    fn available(&self, store: &Store, id: i64, issue: Option<u32>) -> Result<()> {
        let db = &store.connection;
        let active: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM hotfixes WHERE (incident=?1 OR target=?2)
             AND cancelled IS NULL AND completed IS NULL)",
            (id, &self.target),
            |r| r.get(0),
        )?;
        ensure!(
            !active,
            "a hotfix is already active for this incident or target"
        );
        let spent: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM hotfixes h JOIN hotfix_grants g ON g.run=h.run
             WHERE h.incident=?1 AND g.spent IS NOT NULL AND g.statement IS NOT NULL)",
            [id],
            |r| r.get(0),
        )?;
        ensure!(
            !spent,
            "a hotfix already reached production or deployment was interrupted. Inspect deploy show"
        );
        let unfinished: bool = db.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM runs r LEFT JOIN run_coordination c ON c.run_id=r.id
                  LEFT JOIN queue_entries q ON q.run_id=r.id
                  WHERE r.tracker=?1 AND (r.issue=?2 OR (?2 IS NULL AND
                  (c.issue_id=?3 OR q.issue_id=?3 OR (c.issue_id IS NULL AND q.issue_id IS NULL)))) AND {})",
                crate::queue::unfinished(crate::store::SCHEMA_VERSION)
            ),
            (&self.tracker, issue, &self.ticket),
            |r| r.get(0),
        )?;
        ensure!(!unfinished, "the ticket has an unfinished run");
        Ok(())
    }

    fn task(&self, store: &Store, facts: &Value) -> Result<(PathBuf, String)> {
        let dir = store.state_dir()?.join("hotfix");
        ensure!(
            extensions::outside_git(store.state_dir()?),
            "private state must be outside Git"
        );
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&dir)?;
        ensure!(dir.symlink_metadata()?.is_dir(), "unsafe hotfix directory");
        let mut data = facts.clone();
        data["measurements"] = measurements(&self.details);
        let text = prompts::Catalogue::default()
            .render(prompts::HOTFIX, &[("facts", &data.to_string())])?;
        let hash = digest(text.as_bytes());
        let path = dir.join(format!("{hash}.txt"));
        let mut file = tempfile::NamedTempFile::new_in(&dir)?;
        file.write_all(text.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(&path)?;
        fs::File::open(&dir)?.sync_all()?;
        Ok((path, hash))
    }
}

pub(super) fn measurements(details: &Value) -> Value {
    let signals:Vec<_>=details["signals"].as_object().into_iter().flatten().take(64).map(|(name,s)|{
        let name:String=name.chars().take(96).map(|c|if c.is_ascii_alphanumeric() || "-_:.".contains(c){c}else{'_'}).collect();
        json!({"signal":name,"first":s["first"].as_i64(),"last":s["last"].as_i64(),"count":s["count"].as_u64(),
            "exit":s["value"]["exit"].as_i64(),"rate":s["value"]["rate"].as_f64(),"maximum":s["value"]["maximum"].as_f64(),"peak":s["peak"].as_f64()})
    }).collect();
    json!({"started_at":details["started_at"].as_i64(),"opened_at":details["opened_at"].as_i64(),"signals":signals})
}

pub(super) fn base(
    store: &Store,
    repo: &str,
    source: &Path,
    release: &release::Settings,
    running: &str,
    proof: (&str, &str),
) -> Result<String> {
    let (record, approval) =
        release::approved::evidence(&store.state_dir()?.join("releases").join(repo), proof.0)
            .context(
                "release-missing. The matching approved Factory release record is unavailable.",
            )?;
    ensure!(
        record["version"] == running && digest(&serde_json::to_vec(&approval)?) == proof.1,
        "release-missing. The release approval or version differs."
    );
    let commit = record["commit"]
        .as_str()
        .context("commit-missing. The release has no commit.")?;
    let id = super::Revision::try_from(commit.to_owned())
        .context("commit-missing. The release has no full commit ID.")?;
    ensure!(
        git::text(source, &["for-each-ref", "--count=1", "refs/replace"])?.is_empty(),
        "commit-missing. Replace refs are not permitted."
    );
    ensure!(
        git::text(source, &["cat-file", "-t", id.as_str()]).is_ok_and(|t| t.trim() == "commit"),
        "commit-missing. The checkout lacks the deployed commit."
    );
    let tag = release.tag_pattern.replace("{version}", running);
    ensure!(
        record["tag"] == tag
            && git::text(
                source,
                &[
                    "rev-parse",
                    "--verify",
                    &format!("refs/tags/{tag}^{{commit}}")
                ]
            )
            .is_ok_and(|s| s.trim() == commit),
        "tag-differs. The release tag must name the deployed commit."
    );
    Ok(commit.to_owned())
}

impl<'a> Controls<'a> {
    /// # Errors
    /// Refuses missing settings, an unsafe policy or a different release checkout.
    pub fn validate(&self, target: &str, source: &Path) -> Result<&'a Settings> {
        let (cfg, _, release) = self.config(target)?;
        ensure!(
            self.parent.join(release.checkout()).canonicalize()? == source.canonicalize()?,
            "hotfix.project must use the release checkout"
        );
        ensure!(
            extensions::operator_file(&cfg.policy),
            "hotfix.policy must be an operator file"
        );
        guard::Rules::read(
            &serde_json::from_slice(&fs::read(&cfg.policy)?)?,
            release.branch(),
        )?;
        guard::Version::new(release)?;
        Ok(cfg)
    }

    fn config(
        &self,
        name: &str,
    ) -> Result<(&'a Settings, &'a deploy::Target, &'a release::Settings)> {
        let cfg = self
            .watch
            .and_then(|w| w.hotfix(name))
            .context("configure hotfix for this watch target first")?;
        let target = self
            .deployments
            .get(name)
            .context("unknown deployment target")?;
        let release = self
            .releases
            .get(&target.repository)
            .context("missing releases configuration")?;
        Ok((cfg, target, release))
    }

    /// # Errors
    /// Refuses stale incident, deployment or tracker evidence. The callback prepares an ordinary queue request.
    pub fn start(
        &self,
        store: &Store,
        id: i64,
        prepare: impl FnOnce(&Settings, &Path, &str, &Path, &TaskRef) -> Result<(String, String)>,
    ) -> Result<Value> {
        safety::check()?;
        let incident = Incident::open(store, id)?;
        let name = &incident.target;
        let (cfg, target, release) = self.config(name)?;
        let repo = &target.repository;
        let source = self.parent.join(release.checkout()).canonicalize()?;
        self.validate(name, &source)?;
        let lock =
            deploy::recovery::Locked::open(store, name, target).map_err(anyhow::Error::msg)?;
        let (running, release_id, approval) = lock.hotfix_base()?;
        let base = base(
            store,
            repo,
            &source,
            release,
            &running,
            (&release_id, &approval),
        )?;
        let [major, minor, patch] = release::semver(&running)?;
        let patch = format!(
            "{major}.{minor}.{}",
            patch.checked_add(1).context("patch version overflow")?
        );
        let policy = fs::read(&cfg.policy)?;
        let rules = guard::Rules::read(&serde_json::from_slice(&policy)?, release.branch())?;
        let pins = super::Pins {
            version: guard::Version::new(release)?,
            branch: release.branch().into(),
            policy: cfg.policy.clone(),
            confirm: cfg.confirm_seconds,
            approval: cfg.approval_seconds,
        };
        let _intake = store.lock_intake()?;
        let tracker = Tracker::Registered(&incident.tracker);
        let ticket = &incident.ticket;
        let issue = tracker.issue_context(ticket)?;
        let task = TaskRef::new(
            incident.tracker.clone(),
            issue.number.context("ticket number missing")?,
        )?;
        ensure!(
            issue.id == *ticket && matches!(issue.status.as_str(), "backlog" | "todo"),
            "incident ticket unavailable"
        );
        incident.available(store, id, Some(task.issue().get()))?;
        let facts = json!({"target":name,"running":running,"base":base,"next_patch":patch,"version_file":pins.version.file,"lines":rules.lines,"files":rules.files});
        let (task_file, hash) = incident.task(store, &facts)?;
        let (request, identity) = prepare(cfg, &source, &base, &task_file, &task)?;
        ensure!(
            identity == *ticket && fs::read(&cfg.policy)? == policy,
            "ticket or policy changed"
        );
        let _lease = tracker.lock_mutation()?;
        let shown = String::from_utf8(tracker.invoke(None, "issue", &["show", ticket])?)?;
        ensure!(
            shown.lines().any(|line| line == incident.marker),
            "incident ticket marker missing"
        );
        safety::check()?;
        tracker.invoke(None, "issue", &["set", ticket, "status=todo"])?;
        let tx = history::immediate(&store.connection)?;
        let current = Incident::open(store, id)?;
        ensure!(
            current.ticket == *ticket && current.target == *name,
            "incident changed"
        );
        incident.available(store, id, Some(task.issue().get()))?;
        let run = store.register(task)?.id;
        store.bind_issue(run, ticket)?;
        tx.execute(
            "INSERT INTO queue_entries(run_id,issue_id,request) VALUES(?1,?2,?3)",
            params![run.get(), ticket, request],
        )?;
        let checkout = source.to_str().context("invalid checkout path")?;
        tx.execute(
            "INSERT INTO hotfixes(run,incident,target,repository,source,base,running,patch,policy,task,settings)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![run.get(),id,name,repo,checkout,base,running,patch,digest(&policy),hash,serde_json::to_string(&pins)?],
        )?;
        Fix::load(&tx, run.get())?.record(&tx, "hotfix-start", false, facts)?;
        tx.execute("INSERT INTO hotfix_events(run,stage,reason) VALUES(?1,'queued','Waiting for the queue worker.')",[run.get()])?;
        tx.commit()?;
        Ok(
            json!({"hotfix":id,"run":run,"base":base,"version":running,"next_patch":patch,"next":"queue work"}),
        )
    }
}

pub(crate) fn can_start(store: &Store, id: i64) -> bool {
    let Ok(incident) = Incident::open(store, id) else {
        return false;
    };
    // The tracker resolves the ticket number at start. Unbound live runs
    // on that tracker can be the same ticket, so withhold the option.
    incident.available(store, id, None).is_ok()
}
