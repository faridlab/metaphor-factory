use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    ChangeSets, Facts, Repository, State,
    definition::{self, Check},
};
use crate::{
    gate_diagnostics::{Output, Redactor},
    gates, git,
    prompts::digest,
    provider::Invocation,
    run::RunId,
    safety, supervisor,
    workflow::weekly::release,
    worktree::Worktree,
};

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Inputs {
    definition: String,
    consumer: Facts,
    producers: Vec<Facts>,
    name: String,
    programs: [String; 2],
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Evidence {
    id: i64,
    inputs: Inputs,
    log_digest: String,
}

impl Evidence {
    pub(super) fn description(&self) -> String {
        format!("{}: {}", self.inputs.consumer.project, self.inputs.name)
    }
}

fn program(part: &Repository, facts: &Facts, args: &[String]) -> Result<String> {
    let name = args.first().context("empty command")?;
    let Some(script) = name.strip_prefix("./") else {
        return release::executable(Path::new(name));
    };
    ensure!(
        !script.contains(':') && !crate::secret_scan::sensitive_path(Path::new(script)),
        "unsafe script"
    );
    let head = facts.revision.as_str();
    let entry = git::text(&part.root, &["ls-tree", head, "--", script])?;
    ensure!(
        entry.starts_with("100755 blob "),
        "missing committed executable {name}"
    );
    let spec = format!("{head}:{script}");
    let size = git::text(&part.root, &["cat-file", "-s", &spec])?;
    ensure!(
        size.trim().parse::<u64>()? <= 16 * 1024 * 1024,
        "check script too large"
    );
    Ok(digest(&git::output(
        &part.root,
        &["cat-file", "blob", &spec],
    )?))
}

impl Inputs {
    fn new(state: &State, reviews: &[Facts], part: &Repository, check: &Check) -> Result<Self> {
        let consumer = reviews
            .iter()
            .find(|f| f.project == part.project)
            .context("missing consumer")?;
        let producers = reviews
            .iter()
            .filter(|f| part.producers.contains(&f.project))
            .cloned()
            .collect();
        Ok(Self {
            definition: state.plan.definition.clone(),
            consumer: consumer.clone(),
            producers,
            name: check.name.clone(),
            programs: [
                program(part, consumer, &check.command)?,
                program(part, consumer, &check.proof)?,
            ],
        })
    }
}

impl ChangeSets<'_> {
    fn log(&self, id: i64) -> Result<PathBuf> {
        Ok(self
            .store
            .state_dir()?
            .join(format!("change-set-check-{id}.log")))
    }

    pub(super) fn latest(&self, name: &str, part: &Repository, check: &Check) -> Result<Value> {
        let saved: Option<String> = self.store.connection.query_row(
            "SELECT json_object('id',id,'inputs',json(inputs),'outcome',outcome,
                'exit_code',exit_code,'changed',json(changed),'log_digest',log_digest,
                'started_at',started_at,'finished_at',finished_at)
             FROM change_set_checks WHERE name=?1 AND project=?2 AND label=?3 ORDER BY id DESC LIMIT 1",
             params![name, part.project, check.name],
             |row| row.get(0),
        ).optional()?;
        let mut value = saved
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_else(|| json!({"outcome":"pending"}));
        value["name"] = json!(check.name);
        value["project"] = json!(part.project);
        Ok(value)
    }

    fn passed(
        &self,
        name: &str,
        part: &Repository,
        check: &Check,
        inputs: &Inputs,
    ) -> Result<Option<Evidence>> {
        let last = self.latest(name, part, check)?;
        if last["outcome"] != "passed"
            || last["finished_at"].is_null()
            || last["exit_code"] != 0
            || last["inputs"] != serde_json::to_value(inputs)?
        {
            return Ok(None);
        }
        let evidence: Evidence = serde_json::from_value(last)?;
        let path = self.log(evidence.id)?;
        if !path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= 8 * 1024 * 1024)
            || !fs::read(path).is_ok_and(|bytes| digest(&bytes) == evidence.log_digest)
        {
            return Ok(None);
        }
        Ok(Some(evidence))
    }

    pub(super) fn evidence(&self, state: &State, reviews: &[Facts]) -> Result<Vec<Evidence>> {
        let mut rows = Vec::new();
        for part in &state.plan.parts {
            for check in &part.checks {
                let inputs = Inputs::new(state, reviews, part, check)
                    .with_context(|| format!("{}: {}", part.project, check.name))?;
                rows.push(
                    self.passed(&state.plan.name, part, check, &inputs)?
                        .with_context(|| {
                            format!("{}: {} needs a current pass", part.project, check.name)
                        })?,
                );
            }
        }
        Ok(rows)
    }

    /// # Errors
    /// Stops at the first failed check or unreviewed part.
    pub fn test(&self, name: &str, again: bool) -> Result<()> {
        let _lock = self.lock(name)?;
        let _scope = safety::for_store(self.store)?;
        safety::check()?;
        let state = self.load(name)?;
        let reviews = state.reviews()?;
        for part in &state.plan.parts {
            for check in &part.checks {
                let inputs = Inputs::new(&state, &reviews, part, check)
                    .with_context(|| format!("{}: {}", part.project, check.name))?;
                if !again && self.passed(name, part, check, &inputs)?.is_some() {
                    continue;
                }
                self.run_check(&state, part, check, &inputs)
                    .with_context(|| format!("{}: check {} failed", part.project, check.name))?;
            }
        }
        Ok(())
    }

    fn run_check(
        &self,
        state: &State,
        part: &Repository,
        check: &Check,
        inputs: &Inputs,
    ) -> Result<()> {
        let db = &self.store.connection;
        let id: i64 = db.query_row(
            "INSERT INTO change_set_checks(name,project,label,inputs)
             VALUES(?1,?2,?3,?4) RETURNING id",
            params![
                state.plan.name,
                part.project,
                check.name,
                serde_json::to_string(inputs)?
            ],
            |r| r.get(0),
        )?;
        let mut result = Run::default();
        let outcome = self.execute(state, part, check, inputs, &mut result);
        if let Err(error) = &outcome {
            writeln!(result.log, "{error:#}")?;
        }
        let mut text = Redactor::for_process().text(&String::from_utf8_lossy(&result.log));
        if text.len() > 8 * 1024 * 1024 {
            text.truncate(text.floor_char_boundary(8 * 1024 * 1024));
        }
        let mut file = fs::File::create_new(self.log(id)?)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        let status = if outcome.is_ok() { "passed" } else { "failed" };
        db.execute(
            "UPDATE change_set_checks SET outcome=?2,exit_code=?3,changed=?4,
             log_digest=?5,finished_at=unixepoch() WHERE id=?1",
            params![
                id,
                status,
                result.exit_code,
                serde_json::to_string(&result.changed)?,
                digest(text.as_bytes())
            ],
        )?;
        outcome
    }

    fn execute(
        &self,
        state: &State,
        part: &Repository,
        check: &Check,
        inputs: &Inputs,
        result: &mut Run,
    ) -> Result<()> {
        let state_dir = self.store.state_dir()?;
        safety::check()?;
        self.limits.check_disk(state_dir)?;
        let scratch = tempfile::tempdir_in(state_dir)?;
        let root = scratch.path().canonicalize()?;
        for name in ["home", "target", "tmp"] {
            fs::create_dir(root.join(name))?;
        }
        let mut copies = BTreeMap::new();
        let mut paths = BTreeMap::new();
        for facts in inputs.producers.iter().chain([&inputs.consumer]) {
            let source = state
                .plan
                .parts
                .iter()
                .find(|p| p.project == facts.project)
                .context("missing producer")?;
            let folder = tempfile::tempdir_in(&root)?;
            let copy = Worktree::private_copy(&source.root, &facts.revision, folder.path(), None)?;
            gates::verify_revision(copy.path(), &facts.revision)?;
            let policy = definition::policy(&source.policy, self.workflows)?;
            ensure!(
                policy
                    .integration()
                    .is_some_and(|(_, hash)| hash == facts.policy),
                "{} policy changed",
                facts.project
            );
            policy.check_private_copy(&copy)?;
            if facts.project != part.project {
                paths.insert(
                    facts.project.clone(),
                    copy.path()
                        .canonicalize()?
                        .into_os_string()
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("invalid copy path"))?,
                );
            }
            copies.insert(facts.project.as_str(), (copy, folder));
        }
        let consumer = copies[part.project.as_str()].0.path();
        let deadline = Instant::now() + Duration::from_secs(u64::from(check.seconds));
        let cancel = AtomicBool::new(false);
        let _watch = supervisor::watch_run(self.store, RunId::new(inputs.consumer.run)?, &cancel)?;
        let mut output = Vec::new();
        let execution = (|| -> Result<()> {
            for (args, hash) in [&check.command, &check.proof]
                .into_iter()
                .zip(&inputs.programs)
            {
                safety::check()?;
                self.limits.check_disk(state_dir)?;
                let command = command(&root, consumer, &paths, args, hash)?;
                output = result.invoke(command, deadline, &cancel)?;
            }
            Ok(())
        })();
        result.inspect(
            &part.project,
            &copies[part.project.as_str()].0,
            &part.project,
        )?;
        for (name, (copy, _)) in &copies {
            if *name != part.project {
                result.inspect(name, copy, &part.project)?;
            }
        }
        execution?;
        ensure!(Instant::now() <= deadline, "change set check timed out");
        self.limits.check_disk(state_dir)?;
        safety::check()?;
        for edge in &part.edges {
            let name = &edge.to;
            ensure!(
                shows(&String::from_utf8_lossy(&output), &paths[name]),
                "the check did not show that it used {name} from this change set; it may have tested the released version"
            );
        }
        Ok(())
    }
}

fn shows(output: &str, path: &str) -> bool {
    output.match_indices(path).any(|(offset, _)| {
        let tail = &output[offset + path.len()..];
        tail.chars().next().is_none_or(|c| {
            c.is_whitespace() || matches!(c, '/' | '"' | '\'' | ',' | ']' | '}' | ')' | ':')
        })
    })
}

fn command(
    root: &Path,
    consumer: &Path,
    paths: &BTreeMap<String, String>,
    args: &[String],
    hash: &str,
) -> Result<Command> {
    let (name, arguments) = args.split_first().context("empty command")?;
    let executable = if let Some(script) = name.strip_prefix("./") {
        let file = consumer.join(script);
        ensure!(
            file.canonicalize()? == file
                && file.symlink_metadata()?.is_file()
                && digest(&fs::read(&file)?) == hash,
            "check script changed"
        );
        file
    } else {
        let path = PathBuf::from(name);
        ensure!(
            release::executable(&path)? == hash,
            "check executable changed"
        );
        path
    };
    let mut cmd = Command::new(executable);
    for arg in arguments {
        let mut value = arg.clone();
        for (name, path) in paths {
            value = value.replace(&format!("{{producer:{name}}}"), path);
        }
        cmd.arg(value);
    }
    cmd.current_dir(consumer)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root.join("home"))
        .env("TMPDIR", root.join("tmp"))
        .env("CARGO_TARGET_DIR", root.join("target"))
        .env("CARGO_NET_OFFLINE", "true")
        .env("npm_config_offline", "true")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("CHANGE_SET_PRODUCERS", serde_json::to_string(paths)?);
    Ok(cmd)
}

#[derive(Default)]
struct Run {
    exit_code: Option<i32>,
    log: Vec<u8>,
    changed: Vec<String>,
}

impl Run {
    fn inspect(&mut self, name: &str, copy: &Worktree, consumer: &str) -> Result<()> {
        let head = git::text(copy.path(), &["rev-parse", "HEAD"])?;
        ensure!(
            head.trim() == copy.base().as_str(),
            "{name} copy changed revision"
        );
        let mut changed = git::output(
            copy.path(),
            &[
                "diff",
                "--name-only",
                "--no-renames",
                "-z",
                copy.base().as_str(),
                "--",
            ],
        )?;
        // Include changes staged in the index even if the program restored
        // the working file to its committed contents.
        changed.extend(git::output(
            copy.path(),
            &[
                "diff",
                "--cached",
                "--name-only",
                "--no-renames",
                "-z",
                copy.base().as_str(),
                "--",
            ],
        )?);
        if name == consumer {
            self.changed = changed
                .split(|b| *b == 0)
                .filter(|s| !s.is_empty())
                .map(|s| String::from_utf8_lossy(s).into_owned())
                .collect();
            self.changed.sort();
            self.changed.dedup();
        } else {
            ensure!(changed.is_empty(), "producer {name} has tracked changes");
        }
        Ok(())
    }

    fn invoke(
        &mut self,
        command: Command,
        deadline: Instant,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>> {
        let mut stdout = Output::private();
        let mut stderr = Output::private();
        self.exit_code = None;
        let status = supervisor::capture_gate(
            Invocation {
                command,
                stdin: Vec::new(),
            },
            deadline.saturating_duration_since(Instant::now()),
            cancel,
            &Redactor::for_process(),
            &mut stdout,
            &mut stderr,
        );
        for stream in [&stdout, &stderr] {
            self.log.extend_from_slice(stream.complete());
            self.log.push(b'\n');
        }
        let status = status?;
        self.exit_code = status.code();
        ensure!(status.success(), "check program failed: {status}");
        Ok(stdout.complete().to_vec())
    }
}

#[cfg(test)]
#[test]
fn proof_requires_a_path_boundary() {
    assert!(shows(r#"{"path":"/copy/manifest"}"#, "/copy"));
    assert!(shows("/copy", "/copy"));
    assert!(!shows("/copy-old", "/copy"));
}
