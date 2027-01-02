use super::{
    Book, Draft, PathBuf, Result, Revision, Store, Value, digest, ensure, head, identity, json,
    params, screen,
};
use clap::{Args, Subcommand, ValueEnum};
use serde::Serialize;

#[derive(Args)]
pub struct Command {
    /// Local checkout whose records to manage.
    #[arg(long, default_value = ".")]
    root: PathBuf,
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Read a private solution from a JSON file. Defaults to HEAD.
    Add {
        file: PathBuf,
        #[arg(long, conflicts_with = "from_run")]
        commit: Option<String>,
        /// Use the tested commit of an approved run in this checkout.
        #[arg(long)]
        from_run: Option<i64>,
    },
    /// Show active solutions visible to this checkout.
    List,
    /// Show a visible record. Only its owner can see its audience or withdrawal.
    Show { id: i64 },
    /// Preview a change of audience. Repeat with the returned digest to apply.
    Share {
        id: i64,
        #[arg(long)]
        level: Level,
        #[arg(long)]
        to: Vec<PathBuf>,
        #[arg(long)]
        confirm: Option<String>,
    },
    /// Permanently stop offering a solution.
    Withdraw { id: i64 },
    /// Show runs and attempts that received this solution.
    Uses { id: i64 },
}

#[derive(Clone, Copy, ValueEnum, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Level {
    Project,
    Named,
    Own,
}

#[derive(Serialize)]
pub(super) struct Usage {
    pub(super) run: i64,
    attempt: i64,
    pub(super) digest: String,
}

impl Command {
    #[must_use]
    pub fn history_action(&self) -> Option<&'static str> {
        match self.action {
            Action::Share {
                confirm: Some(_), ..
            } => Some("solution-share"),
            Action::Withdraw { .. } => Some("solution-withdraw"),
            _ => None,
        }
    }

    /// Execute an operator command against the local database.
    ///
    /// # Errors
    /// Rejects invalid inputs, missing permissions and stale confirmations.
    pub fn run(
        &self,
        store: &Store,
        settings: Option<&crate::presence::Settings>,
    ) -> Result<Value> {
        let book = Book::open(store, &self.root)?;
        match &self.action {
            Action::Add {
                file,
                commit,
                from_run,
            } => {
                let draft = serde_json::from_slice(&crate::agent::read(file)?)
                    .map_err(|_| anyhow::anyhow!("invalid solution JSON"))?;
                let id = book.add(&draft, commit.as_deref(), *from_run, settings)?;
                Ok(json!({"id":id,"level":"project"}))
            }
            Action::List => {
                let mut visible = Vec::new();
                for row in book.query(None)? {
                    if let Ok(record) = book.describe(&row) {
                        visible.push(record);
                    }
                }
                Ok(serde_json::to_value(visible)?)
            }
            Action::Show { id } => {
                if let Some(row) = book.query(Some(*id))?.first()
                    && row.project != book.project
                {
                    return Ok(json!({"record":book.describe(row)?}));
                }
                let row = book.owned(*id)?;
                Ok(json!({"record":book.describe(&row)?, "level":row.level,
                    "recipients":serde_json::from_str::<Value>(&row.recipients)?, "source_run":row.run}))
            }
            Action::Share {
                id,
                level,
                to,
                confirm,
            } => book.share(*id, *level, to, confirm.as_deref()),
            Action::Withdraw { id } => {
                book.withdraw(*id)?;
                Ok(json!({"id":id,"state":"withdrawn"}))
            }
            Action::Uses { id } => Ok(serde_json::to_value(book.uses(*id)?)?),
        }
    }
}

impl Book<'_> {
    pub(super) fn add(
        &self,
        draft: &Draft,
        commit: Option<&str>,
        run: Option<i64>,
        settings: Option<&crate::presence::Settings>,
    ) -> Result<i64> {
        let body = serde_json::to_string(draft)?;
        ensure!(
            body.len() <= 4096
                && !draft.problem.trim().is_empty()
                && !draft.solution.trim().is_empty()
                && !draft.applies.trim().is_empty(),
            "invalid solution fields or more than 4096 bytes"
        );
        for (index, file) in draft.files.iter().enumerate() {
            ensure!(
                !file.trim().is_empty()
                    && !crate::secret_scan::sensitive_path(std::path::Path::new(file)),
                "unsafe path in file {}",
                index + 1
            );
        }
        for (field, text) in [
            ("problem", &draft.problem),
            ("solution", &draft.solution),
            ("applies", &draft.applies),
        ] {
            super::screening::secrets(field, text)?;
        }
        let revision = if let Some(id) = run {
            let tested: String = self.db.query_row(
                "SELECT a.revision FROM approvals a
                 JOIN reviews v ON v.run_id=a.run_id AND v.attempt_id=a.attempt_id AND v.revision=a.revision
                 JOIN attempt_usage u ON u.attempt_id=a.attempt_id
                 WHERE a.run_id=?1 AND u.project=?2
                   AND a.attempt_id=(SELECT max(id) FROM attempts WHERE run_id=?1)",
                params![id, self.project],
                |row| row.get(0),
            )?;
            self.store
                .check_presence(crate::run::RunId::new(id)?, &tested, settings)?;
            Revision::try_from(tested)?
        } else if let Some(hash) = commit {
            Revision::try_from(hash.to_owned())?
        } else {
            head(&self.root)?
        };
        Ok(self.db.query_row(
            "INSERT INTO solutions(project,revision,source_run,draft) VALUES(?1,?2,?3,?4) RETURNING id",
            params![self.project,revision.as_str(),run,body], |row|row.get(0))?)
    }

    pub(super) fn share(
        &self,
        id: i64,
        level: Level,
        to: &[PathBuf],
        confirm: Option<&str>,
    ) -> Result<Value> {
        let row = self.owned(id)?;
        ensure!(!row.withdrawn, "solution withdrawn");
        ensure!(
            matches!(level, Level::Named) != to.is_empty(),
            "only named sharing requires --to"
        );
        let record = self.describe(&row)?;
        if !matches!(level, Level::Project) {
            ensure!(
                self.members.contains_key(&self.project),
                "source outside sharing group"
            );
            screen("source", &record.source, &self.words)?;
            record.draft.check(&self.words)?;
        }
        if matches!(level, Level::Own) {
            for key in self.members.keys() {
                crate::spaces::memory(self.store, &self.project, key)?;
            }
        }
        let mut targets = Vec::new();
        for root in to {
            let folder = root.canonicalize()?;
            crate::spaces::check_root(&crate::spaces::registrations(Some(self.store))?, &folder)?;
            let key = identity(self.db, &folder)?;
            crate::spaces::memory(self.store, &self.project, &key)?;
            ensure!(
                key != self.project && self.members.contains_key(&key),
                "recipient outside sharing group"
            );
            targets.push(key);
        }
        targets.sort();
        targets.dedup();
        let audience = serde_json::to_string(&targets)?;
        let mut review = json!({"record":record, "level":level, "recipients": targets});
        if matches!(level, Level::Named) {
            review["labels"] = json!(
                targets
                    .iter()
                    .map(|key| &self.members[key].label)
                    .collect::<Vec<_>>()
            );
        }
        let token = digest(&serde_json::to_vec(&(&review, &self.project))?);
        let Some(provided) = confirm else {
            self.db.execute(
                "UPDATE solutions SET preview=?1 WHERE id=?2 AND project=?3 AND withdrawn=0",
                params![token, id, self.project],
            )?;
            review["confirm"] = token.into();
            return Ok(review);
        };
        let tx = crate::history::immediate(self.db)?;
        ensure!(
            provided == token
                && self.db.execute(
                    "UPDATE solutions SET level=?1,recipients=?2,preview=NULL
             WHERE id=?3 AND project=?4 AND withdrawn=0 AND preview=?5",
                    params![review["level"].as_str(), audience, id, self.project, token]
                )? == 1,
            crate::history::Refused::Confirmation("preview the exact record and audience again")
        );
        crate::history::solution(
            &tx,
            id,
            "solution-share",
            json!({"level":level,"recipients":targets,"digest":token}),
        )?;
        tx.commit()?;
        Ok(json!({"id":id,"level":level,"recipients":targets}))
    }

    pub(super) fn withdraw(&self, id: i64) -> Result<()> {
        let tx = crate::history::immediate(self.db)?;
        if self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM solutions WHERE id=? AND project=? AND withdrawn=1)",
            params![id, self.project],
            |row| row.get::<_, bool>(0),
        )? {
            return Ok(());
        }
        ensure!(
            self.db.execute(
                "UPDATE solutions SET withdrawn=1,preview=NULL WHERE id=?1 AND project=?2",
                params![id, self.project]
            )? == 1,
            "solution unavailable"
        );
        crate::history::solution(
            &tx,
            id,
            "solution-withdraw",
            json!({"project":self.project}),
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn uses(&self, id: i64) -> Result<Vec<Usage>> {
        self.owned(id)?;
        let mut stmt = self.db.prepare(
            "SELECT a.run_id,a.id,u.digest FROM solution_uses u JOIN attempts a ON a.id=u.attempt_id
             WHERE u.solution_id=?1 ORDER BY a.id")?;
        let rows = stmt.query_map([id], |row| {
            Ok(Usage {
                run: row.get(0)?,
                attempt: row.get(1)?,
                digest: row.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}
