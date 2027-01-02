use super::*;
use crate::watch::state::Health::{Failing, Healthy, Unknown};
use std::os::unix::fs::PermissionsExt;

#[test]
fn readings_distinguish_failed_service_from_failed_measurement() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let settings = root.join("stack.yaml");
    fs::write(&settings, "")?;
    let script = root.join("probe");
    let mut target: Target = serde_json::from_value(json!({
        "repository":"example","environment":"demo","services":["api"],"kind":"test",
        "way_back":"propose","practice_days":7,"seconds":60,"settings":settings,
        "orcargo":root.join("unused"),"checks":{"api":[script]}
    }))?;
    let stop = AtomicBool::new(false);
    let command = vec![script.to_string_lossy().into_owned()];
    let read = |target: &Target, alerts: bool| {
        target.measure(alerts.then_some(command.as_slice()), 1, &stop)
    };
    assert_eq!(read(&target, false).health, Unknown);
    for (body, expected) in [
        ("exit 0", Healthy),
        ("exit 7", Failing),
        ("exit 22", Failing),
        ("exit 126", Unknown),
        ("exit 127", Unknown),
        ("kill -TERM $$", Unknown),
        ("exec sleep 4", Unknown),
        ("printf '\\377'", Unknown),
        ("head -c 1048577 /dev/zero", Unknown),
    ] {
        fs::write(&script, format!("#!/bin/sh\n{body}\n"))?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
        let mut result = read(&target, false);
        assert_eq!(result.health, expected, "{body}");
        assert_eq!(
            result.passed,
            if expected == Healthy {
                vec!["check:api"]
            } else {
                vec![]
            }
        );
        result.offline();
        assert_eq!(
            result.health,
            if expected == Healthy {
                Healthy
            } else {
                Unknown
            }
        );
    }
    fs::write(&script, "#!/missing/interpreter\n")?;
    assert_eq!(read(&target, false).health, Unknown);
    fs::set_permissions(&script, fs::Permissions::from_mode(0o722))?;
    fs::write(&script, "#!/bin/sh\nexit 1")?;
    assert_eq!(read(&target, false).health, Unknown);
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
    target
        .checks
        .insert("api".into(), vec!["/usr/bin/true".into()]);
    for (body, expected) in [
        ("echo '[]'", Healthy),
        ("echo '[\"down\"]'", Failing),
        ("echo '[\"bad name\"]'", Unknown),
        ("echo junk", Unknown),
        ("exit 1", Unknown),
    ] {
        fs::write(&script, format!("#!/bin/sh\n{body}"))?;
        assert_eq!(read(&target, true).health, expected);
    }
    target.error_rate = Some(super::super::Rate {
        command: command.clone(),
        maximum: 0.1,
    });
    for (body, expected) in [
        ("echo 0.1", Healthy),
        ("echo 0.11", Failing),
        ("echo NaN", Unknown),
        ("echo -1", Unknown),
        ("echo 1; exit 2", Unknown),
    ] {
        fs::write(&script, format!("#!/bin/sh\n{body}"))?;
        assert_eq!(read(&target, false).health, expected);
    }
    target
        .checks
        .insert("api".into(), vec!["/usr/bin/false".into()]);
    assert_eq!(read(&target, true).health, Failing);
    Ok(())
}
