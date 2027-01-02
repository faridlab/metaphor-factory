//! Process ownership stays with the CLI. HTTP can only read Factory records.
use std::io::{self, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Result, bail, ensure};
use metaphor_factory::{
    commands::quote,
    service::{self, Lease, Record, System},
};
use serde_json::{Value, json};

use crate::{Config, console, write_json};

const PORT: u16 = 7420;
const INSTANCE: &str = "METAPHOR_FACTORY_SERVICE_INSTANCE";
const POLL: Duration = Duration::from_millis(40);

#[derive(clap::Subcommand)]
pub(super) enum Action {
    /// Start the service or get a new link to the running one.
    Start {
        /// Defaults to 7420 for a new service. Zero lets the system choose.
        #[arg(long)]
        port: Option<u16>,
    },
    /// Run in the foreground for a user start manager.
    Run {
        #[arg(long, default_value_t = PORT)]
        port: u16,
    },
    /// Request a clean stop and wait for it.
    Stop,
    /// Check the service and whether it needs a restart.
    Status,
    /// Replace the unused sign-in link. Valid for ten minutes.
    Link,
    /// Print a user start file and instructions without installing it.
    File {
        #[arg(long, value_parser = ["launchd","systemd"])]
        system: Option<String>,
        #[arg(long, default_value_t = PORT)]
        port: u16,
    },
}

pub(super) fn run(
    action: &Action,
    config: &Config,
    path: &Path,
    mut out: impl Write,
) -> Result<()> {
    let state = config.state_dir();
    let path = &std::path::absolute(path)?;
    let value = match *action {
        Action::Run { port } => {
            let instance = std::env::var(INSTANCE).map_or_else(|_| service::secret(), Ok)?;
            if let Some(lease) = Lease::claim(state, instance)? {
                return console::serve_service(config, path, port, &lease, &mut out);
            }
            json!({"running":true,"already_running":true})
        }
        Action::Start { port } => start(state, path, port)?,
        Action::Status => {
            if let Some(record) = discover(state, Instant::now())? {
                let mut value = json!({"running":true,"port":record.port,"version":record.version,
                    "started_at":record.started_at});
                restart(&mut value, &record, path);
                value
            } else {
                json!({"running":false})
            }
        }
        Action::Link => {
            let record = discover(state, Instant::now())?.ok_or_else(|| {
                anyhow::anyhow!(
                    "Service is not running. Run {}.",
                    console::command(path, "service start")
                )
            })?;
            json!({"link":link(state,&record)?})
        }
        Action::Stop => {
            stop(state)?;
            json!({"running":false})
        }
        Action::File { ref system, port } => {
            let system = match system.as_deref() {
                Some("launchd") => System::Launchd,
                None if cfg!(target_os = "macos") => System::Launchd,
                _ => System::Systemd,
            };
            let text = service::start_file(system, &std::env::current_exe()?, path, state, port)?;
            out.write_all(text.as_bytes())?;
            return instructions(system, path, state);
        }
    };
    write_json(out, &value)
}

fn restart(value: &mut Value, record: &Record, path: &Path) {
    let needed = record.restart_needed();
    value["restart_needed"] = json!(needed);
    value["next_step"] = if needed {
        json!([
            console::command(path, "service stop"),
            console::command(path, &format!("service start --port {}", record.port))
        ])
    } else {
        Value::Null
    };
}

fn link(state: &Path, record: &Record) -> Result<String> {
    Ok(format!(
        "http://127.0.0.1:{}{}/app/?token={}",
        record.port,
        record.prefix,
        record.token(state)?
    ))
}

fn discover(state: &Path, start: Instant) -> Result<Option<Record>> {
    while service::running(state)? {
        if let Some(record) = Record::current(state)? {
            return Ok(Some(record));
        }
        ensure!(
            start.elapsed() < Duration::from_secs(10),
            "Service holds the lease without a record. Check service.log."
        );
        std::thread::sleep(POLL);
    }
    Ok(None)
}

fn stop(state: &Path) -> Result<()> {
    let Some(record) = discover(state, Instant::now())? else {
        return Ok(());
    };
    record.stop(state)?;
    let start = Instant::now();
    while service::running(state)? {
        if Record::current(state)?.is_some_and(|other| other.instance != record.instance) {
            bail!("A new service started. Check service status.");
        }
        ensure!(
            start.elapsed() < Duration::from_secs(20),
            "Service has not stopped. Check service status and service.log."
        );
        std::thread::sleep(POLL);
    }
    Ok(())
}

fn start(state: &Path, path: &Path, port: Option<u16>) -> Result<Value> {
    let (record, already) = if let Some(record) = discover(state, Instant::now())? {
        (record, true)
    } else {
        spawn(state, path, port.unwrap_or(PORT))?
    };
    ensure!(
        !already || port.is_none_or(|p| p == 0 || p == record.port),
        "Service already runs on port {}. Stop it before changing --port.",
        record.port
    );
    let mut value = json!({"running":true,"already_running":already,
        "link":link(state,&record)?,"version":record.version});
    if record.restart_needed() {
        restart(&mut value, &record, path);
    }
    Ok(value)
}

fn spawn(state: &Path, path: &Path, port: u16) -> Result<(Record, bool)> {
    let instance = service::secret()?;
    let log = service::log(state)?;
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--config")
        .arg(path)
        .args(["service", "run", "--port", &port.to_string()])
        .env(INSTANCE, &instance)
        .current_dir("/")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log.reopen()?)
        .spawn()?;
    let result = ready(&mut child, state, &instance);
    // A simultaneous start that lost the lease must not replace the winner's log.
    if matches!(result, Ok((_, true))) {
        return result;
    }
    let saved = log.persist(state.join("service.log"));
    if result.is_err() || saved.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let file = saved?;
    result.map_err(|error| anyhow::anyhow!("{error} {}", service::last_lines(&file)))
}

fn ready(child: &mut Child, state: &Path, instance: &str) -> Result<(Record, bool)> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            if status.success()
                && let Some(record) = discover(state, start)?
            {
                return Ok((record, true));
            }
            bail!("Service exited before it was ready ({status}).");
        }
        if let Some(record) = Record::current(state)?
            && record.instance == instance
        {
            return Ok((record, false));
        }
        ensure!(
            start.elapsed() < Duration::from_secs(10),
            "Service was not ready after 10 seconds. Check service.log."
        );
        std::thread::sleep(POLL);
    }
}

fn instructions(system: System, path: &Path, state: &Path) -> Result<()> {
    let status = console::command(path, "service status");
    let mut err = io::stderr().lock();
    match system {
        System::Launchd => writeln!(
            err,
            r#"1. Save as ~/Library/LaunchAgents/metaphor-factory.plist. Prepare the log folder with mkdir -p -m 700 {}
2. Load with launchctl bootstrap "gui/$(id -u)" ~/Library/LaunchAgents/metaphor-factory.plist
3. Check with {status}
4. Remove with launchctl bootout "gui/$(id -u)/metaphor-factory" and delete the plist."#,
            quote(&state.to_string_lossy())
        )?,
        System::Systemd => writeln!(
            err,
            "1. Save as ~/.config/systemd/user/metaphor-factory.service
2. Load with systemctl --user daemon-reload && systemctl --user enable --now metaphor-factory.service
3. Check with {status}
4. Run systemctl --user disable --now metaphor-factory.service, delete the file and run systemctl --user daemon-reload."
        )?,
    }
    writeln!(
        err,
        "5. Keep the program path valid after upgrades. A second configuration needs another label, state folder and port."
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn losing_child_waits_for_publication() -> Result<()> {
        let state = tempfile::tempdir()?;
        let lease = Lease::claim(state.path(), service::secret()?)?.unwrap();
        let mut child = Command::new("true").spawn()?;
        child.wait()?;
        std::thread::scope(|scope| -> Result<()> {
            let publish = scope.spawn(|| {
                std::thread::sleep(POLL * 2);
                lease.publish(PORT, format!("/console-{}", service::secret()?))
            });
            let (record, already) = ready(&mut child, state.path(), "loser")?;
            assert!(already);
            assert_eq!(record.instance, publish.join().unwrap()?.instance);
            Ok(())
        })
    }
}
