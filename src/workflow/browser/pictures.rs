//! Private screenshot pairs. Keep the Git index and base files out of the tested tree.
use std::fmt::Write as _;
use std::fs::{OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::{Check, Digest, Report, Screenshot, Sha256, WorkflowError, supervisor, write_private};
use crate::{git, handoff::Revision};

pub(super) fn checkout(
    root: &Path,
    revision: &Revision,
    cancel: &AtomicBool,
    timeout: Duration,
) -> Check<tempfile::TempDir> {
    let private = || {
        tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
    };
    let tree = private()?;
    let index = private()?;
    let mut cmd = git::command(root);
    cmd.env("GIT_INDEX_FILE", index.path().join("index"))
        .env("GIT_WORK_TREE", tree.path())
        .args([
            "--no-replace-objects",
            "read-tree",
            "--reset",
            "-u",
            "--no-sparse-checkout",
            revision.as_str(),
        ]);
    if !supervisor::capture(cmd, timeout, cancel)?.status.success() {
        return Err(io::Error::other("could not materialize the base revision").into());
    }
    Ok(tree)
}

fn png(data: &str) -> io::Result<Vec<u8>> {
    let invalid = || io::Error::other("invalid PNG from browser");
    let mut bytes = Vec::with_capacity(data.len() * 3 / 4);
    let mut buffer = 0u32;
    let mut bits = 0;
    for byte in data.trim_end_matches('=').bytes() {
        let digit = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err(invalid()),
        };
        buffer = (buffer << 6) | u32::from(digit);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((buffer >> bits).to_le_bytes()[0]);
        }
    }
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(invalid());
    }
    Ok(bytes)
}

impl Report {
    pub(super) fn picture(&self, index: usize, kind: &str) -> String {
        format!("browser-{kind}-{index}-{}.png", self.width)
    }

    pub(super) fn save(
        &mut self,
        dir: &Path,
        index: usize,
        data: &str,
        ratio: Option<f64>,
    ) -> Check<()> {
        let file = self.picture(index, if self.base { "base" } else { "after" });
        let bytes = png(data)?;
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(dir.join(&file))?
            .write_all(&bytes)?;
        let mut sha256 = String::with_capacity(64);
        for byte in Sha256::digest(&bytes) {
            let _ = write!(sha256, "{byte:02x}");
        }
        self.shots.push(Screenshot {
            file: file.clone(),
            width: self.width,
            page: self.page.clone(),
            sha256,
            difference_ratio: ratio,
        });
        if self.base {
            if self.originals.values().map(String::len).sum::<usize>() + data.len()
                > 64 * 1024 * 1024
            {
                return Err(super::ExecutionError::OutputLimit);
            }
            self.originals.insert(file, data.to_owned());
        }
        Ok(())
    }

    pub(super) fn comparison(&self) -> Option<String> {
        let count = self.originals.len();
        if count == 0 {
            return None;
        }
        let compared = self
            .shots
            .iter()
            .filter(|shot| shot.difference_ratio.is_some())
            .count();
        Some(format!(
            "Pixel ratios available for {compared} of {count} pairs. Base walk reported {} faults.",
            self.baseline_errors
        ))
    }

    pub(super) fn gallery(&self, dir: &Path) -> Result<(), WorkflowError> {
        let mut html = String::from(
            r#"<!doctype html><html lang="en"><meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src 'self'; style-src 'unsafe-inline'">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Browser review</title><style>
body{font:16px system-ui;margin:2rem;color:#18222c;background:#f5f7fa}
main{display:flex;gap:1rem;flex-wrap:wrap}figure{margin:0;flex:1 1 340px}
img{max-width:100%;border:1px solid #ccd3df}figcaption{margin-bottom:.6rem}
</style><h1>Browser review</h1>"#,
        );
        for shot in &self.shots {
            if !shot.file.starts_with("browser-after-") {
                continue;
            }
            let page = shot
                .page
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            let _ = write!(html, "<h2>{page} · {} px</h2>", shot.width);
            if let Some(ratio) = shot.difference_ratio {
                let _ = write!(html, "<p>{:.3}% of pixels changed</p>", ratio * 100.0);
            }
            html.push_str("<main>");
            let base = shot.file.replace("-after-", "-base-");
            for (label, name) in [("Base", &base), ("After", &shot.file)] {
                if self.shots.iter().any(|s| s.file == *name) {
                    let _ = write!(
                        html,
                        r#"<figure><figcaption>{label}</figcaption><a href="{name}"><img src="{name}" alt="{label} screenshot"></a></figure>"#
                    );
                }
            }
            html.push_str("</main>");
        }
        write_private(&dir.join("browser.html"), html.as_bytes())
    }
}
