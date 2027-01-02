use std::path::Path;

use anyhow::{Result, ensure};

#[derive(Clone, Copy)]
pub enum System {
    Launchd,
    Systemd,
}

fn argument(path: &Path) -> Result<&str> {
    let text = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("expected a UTF-8 path"))?;
    ensure!(
        path.is_absolute() && !text.chars().any(char::is_control),
        "expected an absolute path without control characters"
    );
    Ok(text)
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn unit(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
}

/// Render a user start file without installing or loading it.
///
/// # Errors
/// Refuses relative paths, control characters and invalid UTF-8.
pub fn start_file(
    system: System,
    program: &Path,
    config: &Path,
    state: &Path,
    port: u16,
) -> Result<String> {
    let program = argument(program)?;
    let config = argument(config)?;
    let log = state.join("service.log");
    let log = argument(&log)?;
    Ok(match system {
        System::Launchd => format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>metaphor-factory</string>
  <key>ProgramArguments</key>
  <array>
    <string>{}</string>
    <string>--config</string>
    <string>{}</string>
    <string>service</string>
    <string>run</string>
    <string>--port</string>
    <string>{port}</string>
  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ThrottleInterval</key><integer>15</integer>
  <key>Umask</key><integer>63</integer>
  <key>StandardErrorPath</key><string>{}</string>
</dict>
</plist>
"#,
            xml(program),
            xml(config),
            xml(log)
        ),
        System::Systemd => format!(
            r#"[Unit]
Description=Metaphor Factory local service

[Service]
ExecStart="{}" --config "{}" service run --port {port}
Restart=on-failure
RestartSec=15

[Install]
WantedBy=default.target
"#,
            unit(program),
            // The executable path is resolved before argument expansion.
            unit(config).replace('$', "$$")
        ),
    })
}
