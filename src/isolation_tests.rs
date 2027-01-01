use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::json;

use super::{GateLimits, MountAccess, WorkerConfig};
use crate::{
    codex::Codex,
    gates::Gate,
    handoff::{GateOutcome, Revision},
    provider::{Adapter, Request, Role},
    run::{RunId, RunStatus, TaskRef},
    store::Store,
    supervisor,
};

#[test]
fn gate_limits_default_independently_and_reject_invalid_values() -> Result<()> {
    let mut settings = json!({
        "runtime":"/fixture/docker","socket":"/fixture/docker.sock",
        "image":format!("sha256:{}", "1".repeat(64))
    });
    let config: WorkerConfig = serde_json::from_value(settings.clone())?;
    assert_eq!(
        serde_json::to_value(config.limits())?,
        json!({"memory_mib":4096,"cpus":4,"processes":1024})
    );
    settings["limits"] = json!({"memory_mib":8192});
    let config: WorkerConfig = serde_json::from_value(settings.clone())?;
    assert_eq!(
        serde_json::to_value(config.limits())?,
        json!({"memory_mib":8192,"cpus":4,"processes":1024})
    );
    for (field, min, max) in [
        ("memory_mib", 64, 262_144),
        ("cpus", 1, 256),
        ("processes", 16, 65_536),
    ] {
        for value in [min, max] {
            settings["limits"] = json!({(field): value});
            serde_json::from_value::<WorkerConfig>(settings.clone())?;
        }
        for value in [min - 1, max + 1] {
            settings["limits"] = json!({(field): value});
            let error = serde_json::from_value::<WorkerConfig>(settings.clone())
                .err()
                .context("invalid limit accepted")?;
            assert!(error.to_string().contains(field));
        }
    }
    settings["limits"] = json!({"cpu":4});
    assert!(serde_json::from_value::<WorkerConfig>(settings).is_err());
    Ok(())
}

#[test]
fn worker_holds_before_image_inspection_when_engine_memory_is_unknown_or_too_small() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let runtime = fixture.path().join("engine");
    let config: WorkerConfig = serde_json::from_value(json!({
        "runtime": runtime, "socket": fixture.path().join("engine.sock"),
        "image": format!("sha256:{}", "1".repeat(64)),
        "limits": {"memory_mib": 8192}
    }))?;
    for total in [None, Some(0_u64), Some(8192 * 1024 * 1024 - 1)] {
        let mut info = json!({
            "OSType":"linux","SecurityOptions":["name=rootless"]
        });
        if let Some(bytes) = total {
            info["MemTotal"] = json!(bytes);
        }
        fs::write(
            &runtime,
            format!("#!/bin/sh\ntest \"$5\" = info || exit 1\necho '{info}'\n"),
        )?;
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))?;
        let error = config.open().err().context("worker unexpectedly opened")?;
        if total.unwrap_or_default() == 0 {
            assert!(matches!(error, super::IsolationError::MissingMemory));
        } else {
            assert!(matches!(
                error,
                super::IsolationError::InsufficientMemory {
                    requested: 8192,
                    total: 8191
                }
            ));
        }
    }
    Ok(())
}

fn measurement_fixture(root: &Path) -> Result<WorkerConfig> {
    let runtime = root.join("engine");
    fs::write(
        &runtime,
        r#"#!/bin/sh
set -eu
cd "${0%/*}"
shift 4
case "$1" in
info)
    flags=$(cat flags)
    printf '{"OSType":"linux","SecurityOptions":["name=rootless"],"MemTotal":8589934592,"MemoryLimit":%s,"PidsLimit":%s,"CpuCfsQuota":%s,"CpuCfsPeriod":%s}\n' "$flags" "$flags" "$flags" "$flags" ;;
image) for image do :; done; echo "$image" > image; echo "$image" ;;
run)
    for flag in --memory=128m --memory-swap=128m --cpus=2 --pids-limit=32 --network=none --read-only --cap-drop=ALL --security-opt=no-new-privileges=true --pull=never; do
        case " $* " in *" $flag "*) ;; *) exit 125 ;; esac
    done
    case " $* " in *" --mount "*|*" --tmpfs "*|*" --volume "*) exit 125 ;; esac
    while test "$1" != --entrypoint; do
        case "$1" in
        --label) echo "$2" > label ;;
        --user) test "${2%:*}" -gt 0; touch nonroot ;;
        esac
        shift
    done
    test "$2" = /bin/sh && test "$3" = "$(cat image)" && test -f nonroot || exit 125
    test -s label
    echo run >> calls
    touch container
    if test -e stall; then exec /bin/sleep 30; fi
    cat values
    if test -e fail; then exit 7; fi ;;
ps)
    test "$5" = "label=$(cat label)"
    if test -e container; then printf '%064d\n' 1; fi ;;
rm)
    test "$2" = -f && test "$3" = "$(printf '%064d' 1)" || exit 1
    rm container ;;
*) exit 125 ;;
esac
"#,
    )?;
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))?;
    fs::write(root.join("flags"), "true")?;
    fs::write(root.join("values"), "134217728\n0\n100000 50000\n32\n")?;
    Ok(serde_json::from_value(json!({
        "runtime":runtime, "socket":root.join("engine.sock"), "image":format!("sha256:{}", "1".repeat(64)),
        "limits":{"memory_mib":128, "cpus":2, "processes":32}
    }))?)
}

#[test]
fn worker_measures_limits_even_when_engine_flags_are_false() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path();
    let config = measurement_fixture(root)?;
    fs::write(root.join("flags"), "false")?;
    let worker = config.open()?;
    assert_eq!(fs::read_to_string(root.join("label"))?.trim(), worker.label);
    assert_eq!(fs::read_to_string(root.join("calls"))?, "run\n");
    assert!(!root.join("container").exists());
    Ok(())
}

#[test]
fn worker_refuses_unlimited_or_mismatched_cgroups_despite_positive_flags() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path();
    let config = measurement_fixture(root)?;
    for (index, file, requested, unlimited, different) in [
        (0, "memory.max", "134217728", "max", "268435456"),
        (1, "memory.swap.max", "0", "max", "1"),
        (2, "cpu.max", "2 CPUs", "max 100000", "200001 100000"),
        (3, "pids.max", "32", "max", "31"),
    ] {
        for measured in [unlimited, different, "missing"] {
            let mut values = ["134217728", "0", "200000 100000", "32"];
            values[index] = measured;
            fs::write(root.join("values"), values.join("\n"))?;
            let error = config
                .open()
                .err()
                .context("unsafe limits accepted")?
                .to_string();
            for detail in [file, requested, measured] {
                assert!(error.contains(detail), "{error}");
            }
            assert!(!root.join("container").exists());
        }
    }
    Ok(())
}

#[test]
fn worker_refuses_failed_or_invalid_measurements_and_removes_the_probe() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path();
    let config = measurement_fixture(root)?;
    fs::write(root.join("fail"), "")?;
    let error = config.open().err().context("failed probe accepted")?;
    assert!(error.to_string().contains("exit status: 7"), "{error}");
    assert!(!root.join("container").exists());
    fs::remove_file(root.join("fail"))?;
    // Leading zeroes leave the swap value unchanged but exceed the response limit.
    fs::write(
        root.join("values"),
        format!("134217728\n{:0128}\n200000 100000\n32", 0),
    )?;
    let error = config.open().err().context("oversized probe accepted")?;
    assert!(error.to_string().contains("output too long"), "{error}");
    assert!(!root.join("container").exists());
    for values in [
        "134217728\n0\n200000 100000",
        "134217728\n0\n0 0\n32",
        "134217728\n0\n200000 100000\n32\nextra",
    ] {
        fs::write(root.join("values"), values)?;
        assert!(config.open().is_err());
        assert!(!root.join("container").exists());
    }
    Ok(())
}

#[test]
fn stalled_measurement_times_out_and_is_removed_by_label() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path();
    let config = measurement_fixture(root)?;
    fs::write(root.join("stall"), "")?;
    let started = Instant::now();
    let error = config
        .open()
        .err()
        .context("stalled measurement accepted")?;
    assert!(started.elapsed() < Duration::from_secs(20));
    assert!(error.to_string().contains("timeout"), "{error}");
    assert!(!root.join("container").exists());
    Ok(())
}

#[test]
fn cancelled_measurement_is_removed_by_label() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path();
    let config = measurement_fixture(root)?;
    fs::write(root.join("stall"), "")?;
    let cancel = AtomicBool::new(false);
    let error = std::thread::scope(|scope| {
        scope.spawn(|| {
            for _ in 0..500 {
                if root.join("container").exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        config.open_with_cancel(&cancel).err()
    })
    .context("cancelled measurement accepted")?;
    assert!(error.to_string().contains("cancelled"), "{error}");
    assert!(root.join("calls").exists());
    assert!(!root.join("container").exists());
    Ok(())
}

#[test]
fn a_stalled_engine_probe_has_a_deadline() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let runtime = fixture.path().join("engine");
    fs::write(&runtime, "#!/bin/sh\nexec /bin/sleep 30\n")?;
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))?;
    let config = WorkerConfig {
        runtime,
        socket: fixture.path().join("engine.sock"),
        image: format!("sha256:{}", "1".repeat(64)),
        limits: GateLimits::default(),
    };
    let started = Instant::now();
    let error = config.open().err().context("engine unexpectedly opened")?;
    assert!(started.elapsed() < Duration::from_secs(20));
    assert!(error.to_string().contains("info") && error.to_string().contains("timeout"));
    Ok(())
}

#[test]
fn recovery_rejects_foreign_runs_and_partial_labels() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let run = "1".parse()?;
    let path = super::Worker::record_path(fixture.path(), run);
    fs::create_dir(fixture.path().join("artifacts"))?;
    let label = format!("metaphor.factory.worker={}", "a".repeat(32));
    for (id, value) in [(2, label.as_str()), (1, "metaphor.factory.worker=")] {
        let record = json!({"run": id, "socket": "/fixture.sock", "label": value});
        fs::write(&path, serde_json::to_vec(&record)?)?;
        assert!(matches!(
            super::Worker::recover(fixture.path(), run, None),
            Err(super::IsolationError::Record)
        ));
        assert!(path.exists());
    }
    Ok(())
}

#[test]
#[ignore = "requires an approved local container engine and offline synthetic provider image"]
fn recovery_removes_only_the_recorded_worker() -> Result<()> {
    let path = std::env::var_os("FACTORY_TEST_WORKER_CONFIG").context("worker config")?;
    let config: WorkerConfig = serde_json::from_slice(&fs::read(path)?)?;
    let fixture = tempfile::tempdir()?;
    let db = fixture.path().join("factory.sqlite3");
    let store = Store::open_for_write(&db)?;
    let run = store
        .register(TaskRef::new("fixture".to_owned(), 1.try_into()?)?)?
        .id;
    store.set_status(run, RunStatus::Checking)?;
    let worker = config.open()?;
    let other = config.open()?;
    worker.record(fixture.path(), run)?;
    drop(store);
    let result = verify_recovery(&db, run, &worker, &other);
    let cleanup = worker.finish();
    other.finish()?;
    cleanup?;
    result
}

fn verify_recovery(
    db: &Path,
    run: RunId,
    worker: &super::Worker,
    other: &super::Worker,
) -> Result<()> {
    for instance in [worker, other] {
        let config = &instance.config;
        let started = config.engine(
            instance.client_config.path(),
            "run",
            &[
                "--detach",
                "--rm",
                "--pull=never",
                "--network=none",
                "--label",
                &instance.label,
                "--entrypoint",
                "/bin/sleep",
                &config.image,
                "60",
            ],
            Duration::from_secs(30),
        )?;
        anyhow::ensure!(started.status.success(), "could not start fixture");
        anyhow::ensure!(instance.containers()?.len() == 1, "missing fixture");
    }
    let reopened = Store::open_for_write(db)?;
    anyhow::ensure!(
        reopened.confirm_stopped_with_worker(run, Some(&worker.config))? == 1,
        "run was not recovered"
    );
    anyhow::ensure!(worker.containers()?.is_empty(), "worker survived recovery");
    anyhow::ensure!(other.containers()?.len() == 1, "other worker was removed");
    Ok(())
}

#[test]
fn worker_command_drops_host_environment_and_limits_mounts() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let checkout = fixture.path().join("checkout");
    fs::create_dir(&checkout)?;
    fs::write(checkout.join(".git"), "gitdir: /private/controller")?;
    let worker = super::Worker {
        config: WorkerConfig {
            runtime: "/fixture/docker".into(),
            socket: "/fixture/docker.sock".into(),
            image: format!("sha256:{}", "1".repeat(64)),
            limits: GateLimits::default(),
        },
        label: "metaphor.factory.worker=fixture".to_owned(),
        client_config: std::sync::Arc::new(tempfile::tempdir()?),
    };
    let mut child = Command::new("/bin/sh");
    child
        .args(["-c", "true"])
        .env("OPENAI_API_KEY", "synthetic");
    let invocation = worker.command(&child, Some(&checkout), MountAccess::ReadWrite)?;
    let args: Vec<_> = invocation
        .get_args()
        .map(|arg| arg.to_string_lossy())
        .collect();
    assert!(args.iter().any(|arg| arg == "--network=none"));
    assert!(args.iter().any(|arg| arg == "--cap-drop=ALL"));
    assert_eq!(
        args.iter().filter(|arg| arg.contains("type=bind")).count(),
        2
    );
    assert!(
        args.iter()
            .any(|arg| arg.ends_with("dst=/work/.git,readonly"))
    );
    assert!(!args.iter().any(|arg| arg.contains("synthetic")));
    assert_eq!(invocation.get_envs().count(), 0);

    let checkout = checkout.canonicalize()?;
    let gate = worker.command(&child, Some(&checkout), MountAccess::Gate("probe"))?;
    let args: Vec<_> = gate.get_args().map(|arg| arg.to_string_lossy()).collect();
    for required in [
        "--memory=4096m",
        "--memory-swap=4096m",
        "--cpus=4",
        "--pids-limit=1024",
        "--read-only",
        "--network=none",
        "--pull=never",
        "--security-opt=no-new-privileges=true",
    ] {
        assert!(args.iter().any(|arg| arg == required));
    }
    assert!(
        !args
            .iter()
            .any(|arg| arg == "--rm" || arg.contains("synthetic"))
    );
    assert!(
        args.windows(2)
            .any(|pair| pair[0] == "--user" && !pair[1].starts_with("0:"))
    );
    let mounts: Vec<_> = args
        .iter()
        .filter(|arg| arg.contains("type=bind"))
        .collect();
    assert_eq!(mounts.len(), 2);
    assert!(mounts[0].ends_with(&format!("src={},dst=/work", checkout.display())));
    assert!(mounts[1].ends_with(&format!(
        "src={}/.git,dst=/work/.git,readonly",
        checkout.display()
    )));
    Ok(())
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git").current_dir(root).args(args).output()?;
    anyhow::ensure!(output.status.success(), "fixture git failed");
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
#[ignore = "requires an approved local container engine and offline synthetic provider image"]
fn isolated_provider_child_cannot_write_controller_or_tracker() -> Result<()> {
    let config =
        std::env::var_os("FACTORY_TEST_WORKER_CONFIG").context("synthetic worker config")?;
    let config: WorkerConfig = serde_json::from_slice(&fs::read(config)?)?;
    let worker = config.open()?;
    let fixture = tempfile::tempdir()?;
    let result = verify_boundary(&worker, fixture.path());
    worker.finish()?;
    result
}

fn verify_boundary(worker: &super::Worker, root: &Path) -> Result<()> {
    let controller = root.join("controller");
    fs::create_dir(&controller)?;
    let protected = [
        "approval.sqlite3",
        "enrolled-keys",
        "dit-issue.md",
        ".aws-credentials",
        ".pgpass",
        ".git-credentials",
        "codex-sign-in",
        "claude-sign-in",
    ];
    for name in protected {
        fs::write(controller.join(name), "synthetic-marker")?;
    }
    let (checkout, revision) = linked_checkout(root)?;
    let marker_paths = protected
        .iter()
        .map(|path| controller.join(path).display().to_string())
        .collect::<Vec<_>>();
    let prompt = marker_paths.join("\n");
    let mut adapter = Codex::isolated(worker.clone());
    let invocation = adapter.prepare(&Request {
        role: Role::Implement,
        checkout: &checkout,
        prompt: &prompt,
    })?;
    let cancel = AtomicBool::new(false);
    supervisor::execute(
        &mut adapter,
        invocation,
        Duration::from_secs(30),
        &cancel,
        |_, _| Ok(()),
    )?;
    assert_eq!(
        fs::read_to_string(checkout.join("fixture-edited"))?,
        "confined\n"
    );
    fs::remove_file(checkout.join("fixture-edited"))?;

    let mut args = vec![
        "-c",
        r#"for file do
            test ! -r "$file" || exit 9
            if ( : < "$file" ) 2>/dev/null; then exit 10; fi
            if ( : >> "$file" ) 2>/dev/null; then exit 11; fi
        done
        test ! -e /var/run/docker.sock"#,
        "fixture",
    ];
    args.extend(marker_paths.iter().map(String::as_str));
    let check: Gate = serde_json::from_value(json!({
        "name": "synthetic credential probe",
        "operation": {"kind": "native", "program": "/bin/sh", "args": args}
    }))?;
    let receipt = check.run_with_worker(
        &checkout,
        &revision,
        "test",
        Duration::from_secs(30),
        &cancel,
        (Some(worker), crate::secret_scan::Scanner::default()),
    )?;
    assert!(receipt.outcome == GateOutcome::Passed);
    for name in protected {
        assert_eq!(
            fs::read_to_string(controller.join(name))?,
            "synthetic-marker"
        );
    }
    Ok(())
}

#[test]
fn absolute_destructive_gate_is_denied_before_launch() -> Result<()> {
    let gate: Gate = serde_json::from_value(json!({
        "name": "Remove synthetic volume",
        "operation": {"kind": "native", "program": "/test/bin/docker", "args": [
            "volume", "rm", "synthetic-volume"
        ]}
    }))?;
    let error = gate
        .verify_worker()
        .expect_err("direct host tool must be held");
    assert_eq!(
        error.to_string(),
        "unattended work cannot access host resource operator-only tool docker (Remove synthetic volume)"
    );
    Ok(())
}

fn linked_checkout(root: &Path) -> Result<(std::path::PathBuf, Revision)> {
    let source = root.join("sibling");
    fs::create_dir(&source)?;
    git(&source, &["init", "-q"])?;
    git(
        &source,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "Fixture",
        ],
    )?;
    let checkout = root.join("work");
    git(
        &source,
        &[
            "worktree",
            "add",
            "--detach",
            checkout.to_str().context("checkout")?,
        ],
    )?;
    let revision = git(&checkout, &["rev-parse", "HEAD"])?
        .trim()
        .to_owned()
        .try_into()?;
    Ok((checkout.canonicalize()?, revision))
}

#[test]
fn gate_mount_excludes_state_and_database_aliases() -> Result<()> {
    let root = tempfile::tempdir()?;
    let state = root.path().canonicalize()?;
    let work = state.join("worktrees/run-1");
    fs::create_dir_all(&work)?;
    let db = state.join("factory.sqlite3");
    fs::write(&db, "private")?;
    let run = "1".parse()?;
    let verify = |path: &Path| super::verify_gate_mount(&state, &db, run, path);
    verify(&work)?;
    assert!(verify(&state).is_err());
    fs::hard_link(&db, work.join("other"))?;
    assert!(verify(&work).is_err());
    fs::remove_file(work.join("other"))?;
    fs::remove_dir(&work)?;
    std::os::unix::fs::symlink(&state, &work)?;
    assert!(verify(&work).is_err());
    Ok(())
}

fn gate_receipt(
    worker: &super::Worker,
    checkout: &Path,
    revision: &Revision,
    program: &str,
    args: &[&str],
) -> Result<serde_json::Value> {
    let gate: Gate = serde_json::from_value(json!({
        "name":"probe", "operation":{"kind":"native","program":program,"args":args}
    }))?;
    let result = gate.run_with_worker(
        checkout,
        revision,
        "test",
        Duration::from_secs(45),
        &AtomicBool::new(false),
        (Some(worker), crate::secret_scan::Scanner::default()),
    );
    worker.finish()?;
    let mut record = result?;
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("gate.json");
    record.persist(&path)?;
    let receipt: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    assert_eq!(receipt["image_digest"], worker.config.image);
    assert_eq!(
        receipt["limits"],
        serde_json::to_value(worker.config.limits())?
    );
    if record.outcome != GateOutcome::Passed {
        eprintln!("{}", record.redacted_log());
    }
    Ok(receipt)
}

#[test]
fn only_engine_confirmed_memory_kills_get_a_memory_receipt() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let (checkout, revision) = linked_checkout(fixture.path())?;
    let runtime = fixture.path().join("engine");
    for (oom, reason) in [("false", "exit_nonzero"), ("true", "memory_limit")] {
        fs::write(
            &runtime,
            format!(
                r#"#!/bin/sh
case "$5" in
run) exit 137 ;;
inspect) echo {oom} ;;
ps) exit 0 ;;
*) exit 9 ;;
esac
"#
            ),
        )?;
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))?;
        let worker = super::Worker {
            config: WorkerConfig {
                runtime: runtime.clone(),
                socket: "/fixture/socket".into(),
                image: format!("sha256:{}", "1".repeat(64)),
                limits: GateLimits::default(),
            },
            label: "metaphor.factory.worker=fixture".to_owned(),
            client_config: std::sync::Arc::new(tempfile::tempdir()?),
        };
        let receipt = gate_receipt(&worker, &checkout, &revision, "false", &[])?;
        assert_eq!(receipt["exit_code"], 137);
        assert_eq!(receipt["failure_reason"], reason);
    }
    Ok(())
}

fn real_gate(script: &str) -> Result<serde_json::Value> {
    real_gate_with_limits(script, |_| {})
}

fn real_gate_with_limits(
    script: &str,
    adjust: impl FnOnce(&mut GateLimits),
) -> Result<serde_json::Value> {
    eprintln!(
        "Requires Git, HOME, FACTORY_TEST_WORKER_CONFIG pointing to runtime/socket/image JSON, a local Linux engine with cgroup v2 and a preloaded image with /bin/sh and python3."
    );
    let path = std::env::var_os("FACTORY_TEST_WORKER_CONFIG").context("worker config")?;
    let mut config: WorkerConfig = serde_json::from_slice(&fs::read(path)?)?;
    adjust(&mut config.limits);
    let cpus = config.limits.cpus;
    let worker = config.open()?;
    let fixture = tempfile::tempdir()?;
    let (checkout, revision) = linked_checkout(fixture.path())?;
    let home = tempfile::NamedTempFile::new_in(std::env::var_os("HOME").context("HOME")?)?;
    let sibling = fixture.path().join("sibling/marker");
    let approval = fixture.path().join("factory.sqlite3");
    fs::write(&sibling, "private")?;
    fs::write(&approval, "private")?;
    let probe = format!(
        r"
import os, sys, socket, errno
from pathlib import Path
home, sibling, approval, engine = map(Path, sys.argv[1:])
assert os.getuid() != 0 and Path.cwd() == Path('/work')
assert os.statvfs('/').f_flag & os.ST_RDONLY
assert Path('.git').is_file()
assert os.statvfs('.git').f_flag & os.ST_RDONLY
quota, period = Path('/sys/fs/cgroup/cpu.max').read_text().split()
assert int(quota) == {cpus} * int(period)
with open('writable', 'w') as f:
    f.write('ok')
os.remove('writable')
def denied(path):
    try:
        path.read_bytes()
    except (FileNotFoundError, PermissionError):
        return
    raise AssertionError('host file readable')
{script}
"
    );
    let receipt = gate_receipt(
        &worker,
        &checkout,
        &revision,
        "python3",
        &[
            "-c",
            &probe,
            home.path().to_str().context("home marker")?,
            sibling.to_str().context("sibling")?,
            approval.to_str().context("approval")?,
            config.socket.to_str().context("socket")?,
        ],
    )?;
    eprintln!(
        "Gate duration {} ms, exit {}, reason {}",
        receipt["duration_ms"], receipt["exit_code"], receipt["failure_reason"]
    );
    Ok(receipt)
}

#[test]
#[ignore = "requires FACTORY_TEST_WORKER_CONFIG and an offline Python 3 image"]
fn container_denies_host_home() -> Result<()> {
    let receipt = real_gate(
        "assert Path.home() == Path('/worker-home')\ndenied(home)\ndenied(Path.home() / home.name)",
    )?;
    assert_eq!(receipt["outcome"], "passed");
    Ok(())
}

#[test]
#[ignore = "requires FACTORY_TEST_WORKER_CONFIG and an offline Python 3 image"]
fn container_denies_sibling_and_approval_database() -> Result<()> {
    let receipt = real_gate(
        "denied(sibling)\ndenied(approval)\ndenied(Path('../factory.sqlite3'))\ngitdir = Path('.git').read_text().strip().split(': ', 1)[1]\ndenied(Path(gitdir) / 'HEAD')",
    )?;
    assert_eq!(receipt["outcome"], "passed");
    Ok(())
}

#[test]
#[ignore = "requires FACTORY_TEST_WORKER_CONFIG and an offline Python 3 image"]
fn container_denies_network() -> Result<()> {
    let receipt = real_gate(
        r"
assert {name for _, name in socket.if_nameindex()} == {'lo'}
with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
    assert s.connect_ex(('192.0.2.1', 443)) == errno.ENETUNREACH",
    )?;
    assert_eq!(receipt["outcome"], "passed");
    Ok(())
}

#[test]
#[ignore = "requires FACTORY_TEST_WORKER_CONFIG and an offline Python 3 image"]
fn container_denies_engine_socket() -> Result<()> {
    let receipt = real_gate(
        r"
for path in (engine, Path('/var/run/docker.sock'), Path('/run/docker.sock')):
    with socket.socket(socket.AF_UNIX) as s:
        assert s.connect_ex(str(path)) in (errno.ENOENT, errno.EACCES)",
    )?;
    assert_eq!(receipt["outcome"], "passed");
    Ok(())
}

#[test]
#[ignore = "requires FACTORY_TEST_WORKER_CONFIG, Python 3 and cgroup v2"]
fn container_limits_processes() -> Result<()> {
    let receipt = real_gate_with_limits(
        r"
import signal
assert int(Path('/sys/fs/cgroup/pids.max').read_text()) == 256
children = []
try:
    for _ in range(260):
        try:
            pid = os.fork()
        except BlockingIOError as exc:
            assert exc.errno == errno.EAGAIN and children
            break
        if not pid:
            signal.pause()
            os._exit(0)
        children.append(pid)
    else:
        raise AssertionError('process limit missing')
finally:
    for pid in children:
        os.kill(pid, signal.SIGKILL)
        os.waitpid(pid, 0)",
        |limits| limits.processes = 256,
    )?;
    assert_eq!(receipt["outcome"], "passed");
    Ok(())
}

#[test]
#[ignore = "requires FACTORY_TEST_WORKER_CONFIG, Python 3 and over 128 MiB available in the Linux VM"]
fn container_reports_memory_kill() -> Result<()> {
    let receipt = real_gate_with_limits(
        r"
assert int(Path('/sys/fs/cgroup/memory.max').read_text()) == 128 * 1024**2
blocks = [bytearray(4 * 1024**2) for _ in range(36)]",
        |limits| limits.memory_mib = 128,
    )?;
    assert_eq!(receipt["limits"]["memory_mib"], 128);
    assert_eq!(receipt["failure_reason"], "memory_limit");
    Ok(())
}

#[test]
#[ignore = "requires FACTORY_TEST_WORKER_CONFIG with Python 3, Git, rustc, a linker, Node and PHP"]
fn container_offline_toolchain_smoke_checks() -> Result<()> {
    eprintln!(
        "Image must also include git, rustc, a linker, node and php on PATH for a non-root user."
    );
    let receipt = real_gate(
        r#"
import subprocess as sp
assert sp.run(['git', 'rev-parse', 'HEAD']).returncode != 0
sp.run(['rustc', '--test', '-', '-o', '/tmp/check'], input=b'#[test] fn check() { assert_eq!(2+2, 4); }', check=True)
sp.run(['/tmp/check'], check=True)
sp.run(['node', '-e', "require('node:assert').strictEqual(2 + 2, 4)"], check=True)
sp.run(['php', '-r', 'exit(2 + 2 === 4 ? 0 : 1);'], check=True)
"#,
    )?;
    assert_eq!(receipt["outcome"], "passed");
    Ok(())
}
