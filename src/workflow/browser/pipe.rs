//! Chrome reads NUL-delimited JSON on fd 3 and writes replies and events on fd 4.
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::OwnedFd;
use std::os::unix::{fs::PermissionsExt, net::UnixStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::{Value, json};

use super::{Check, ExecutionError, Limit, Report, Settings, supervisor};

mod walk;

pub(super) fn run(
    settings: &Settings,
    origin: &str,
    dir: &Path,
    limit: &Limit<'_>,
    report: &mut Report,
) -> Check<()> {
    let profile = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let mut cmd = Command::new("/bin/sh");
    // Only the fixed descriptor wiring is shell syntax. All arguments are literal.
    cmd.env_clear()
        .env("HOME", profile.path())
        .current_dir(profile.path())
        .args([
            "-c",
            r#"exec "$@" 3<&0 4>&1 </dev/null >/dev/null"#,
            "chrome",
        ])
        .arg(&settings.executable)
        .args([
            "--headless",
            "--remote-debugging-pipe",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-background-networking",
            "--disable-component-update",
            "--disable-sync",
            "--disable-extensions",
            "--disable-component-extensions-with-background-pages",
            "--disable-default-apps",
            "--disable-quic",
            "--disable-breakpad",
            "--disable-crash-reporter",
            "--disable-features=MediaRouter,OptimizationHints,Prerender2,DnsOverHttps",
            "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
            "--password-store=basic",
            "--use-mock-keychain",
            "--proxy-server=http://deny.invalid:9",
        ])
        // A fixed, unresolvable proxy also covers numeric addresses and strips Chrome's
        // implicit loopback bypass. Only the exact slot origin can connect directly.
        .arg(format!("--proxy-bypass-list=<-loopback>;{origin}"))
        .arg(format!("--user-data-dir={}", profile.path().display()));
    let host = settings.host().ok_or_else(invalid)?;
    let ip = if host == "[::1]" {
        "[::1]"
    } else {
        "127.0.0.1"
    };
    cmd.arg(format!(
        "--host-resolver-rules=MAP {host} {ip}, MAP * ~NOTFOUND"
    ))
    .arg("about:blank");
    let redactor = crate::gate_diagnostics::Redactor::for_process();
    report.command = cmd
        .get_args()
        .skip(3)
        .map(|arg| {
            let value = arg.to_string_lossy();
            if value.starts_with("--user-data-dir=") {
                "--user-data-dir=<private>".to_owned()
            } else {
                redactor.text(&value)
            }
        })
        .collect();
    let (input, child_input) = UnixStream::pair()?;
    let (output, child_output) = UnixStream::pair()?;
    input.set_nonblocking(true)?;
    output.set_nonblocking(true)?;
    cmd.stdin(Stdio::from(OwnedFd::from(child_input)))
        .stdout(Stdio::from(OwnedFd::from(child_output)));
    let result = supervisor::service(cmd, limit.cancel, |_| {
        let mut pipe = Pipe {
            input,
            output: BufReader::new(output),
            settings,
            origin,
            report,
            limit,
            session: String::new(),
            id: 0,
            loaded: false,
            requests: HashMap::new(),
        };
        pipe.call("Browser.setDownloadBehavior", json!({"behavior":"deny"}))?;
        pipe.call("Target.setDiscoverTargets", json!({"discover":true}))?;
        for (index, page) in settings.pages.iter().enumerate() {
            for &width in &settings.widths {
                pipe.walk(page, index, width, dir)?;
            }
        }
        Ok(())
    });
    let cleanup = profile.close();
    result?;
    cleanup.map_err(Into::into)
}

fn invalid() -> io::Error {
    io::Error::other("invalid browser response")
}

struct Pipe<'a> {
    input: UnixStream,
    output: BufReader<UnixStream>,
    settings: &'a Settings,
    origin: &'a str,
    report: &'a mut Report,
    limit: &'a Limit<'a>,
    session: String,
    id: u64,
    loaded: bool,
    requests: HashMap<String, String>,
}

fn field<'a>(value: &'a Value, key: &str) -> io::Result<&'a str> {
    value[key].as_str().ok_or_else(invalid)
}

fn retry(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

impl Pipe<'_> {
    fn send(&mut self, method: &str, params: Value, session: &str) -> Check<u64> {
        self.id += 1;
        let mut message = json!({"method":method,"id":self.id});
        message["params"] = params;
        if !session.is_empty() {
            message["sessionId"] = json!(session);
        }
        let mut bytes = serde_json::to_vec(&message).map_err(io::Error::other)?;
        bytes.push(0);
        let mut rest = bytes.as_slice();
        while !rest.is_empty() {
            self.limit.check()?;
            match self.input.write(rest) {
                Ok(0) => return Err(invalid().into()),
                Ok(n) => rest = &rest[n..],
                Err(e) if retry(&e) => std::thread::sleep(Duration::from_millis(3)),
                Err(e) => return Err(e.into()),
            }
        }
        Ok(self.id)
    }

    fn read(&mut self) -> Check<Value> {
        let mut bytes = Vec::new();
        loop {
            self.limit.check()?;
            let data = match self.output.fill_buf() {
                Ok([]) => return Err(io::Error::other("browser pipe closed").into()),
                Ok(bytes) => bytes,
                Err(e) if retry(&e) => {
                    std::thread::sleep(Duration::from_millis(3));
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            if bytes.len() + data.len() > 16 * 1024 * 1024 {
                return Err(ExecutionError::OutputLimit);
            }
            if let Some(n) = data.iter().position(|b| *b == 0) {
                bytes.extend_from_slice(&data[..n]);
                self.output.consume(n + 1);
                return serde_json::from_slice(&bytes).map_err(|_| invalid().into());
            }
            let n = data.len();
            bytes.extend_from_slice(data);
            self.output.consume(n);
        }
    }

    fn call(&mut self, method: &'static str, params: Value) -> Check<Value> {
        self.report.stage = method;
        let id = self.send(method, params, &self.session.clone())?;
        loop {
            let mut msg = self.read()?;
            if msg["id"] == id {
                return msg
                    .get_mut("result")
                    .map(Value::take)
                    .ok_or_else(|| io::Error::other(format!("{method} rejected")).into());
            }
            self.event(&msg)?;
        }
    }

    fn allowed(&self, url: &str) -> bool {
        url.strip_prefix(self.origin)
            .is_some_and(|path| path.starts_with('/'))
    }

    fn blocked(&mut self, url: &str) {
        let name = url.split(['?', '#']).next().unwrap_or_default();
        let safe = if name.starts_with("http://")
            || name.starts_with("https://")
            || name.starts_with("ws://")
            || name.starts_with("wss://")
        {
            name.rsplit_once('@').map_or(name, |(_, tail)| tail)
        } else {
            "non-HTTP address"
        };
        self.report.fail(&format!("blocked request {safe}"));
    }

    fn response(&mut self, url: &str, status: Option<u64>) {
        if !self.allowed(url) {
            self.blocked(url);
            return;
        }
        if self.settings.allow.iter().any(|a| {
            a.status.map(u64::from) == status
                && url.strip_prefix(self.origin) == Some(a.path.as_str())
        }) {
            return;
        }
        let reason = status.map_or_else(
            || "request failed".to_owned(),
            |code| format!("HTTP {code}"),
        );
        self.report.fail(&format!(
            "{reason} {}",
            url.split(['?', '#']).next().unwrap_or_default()
        ));
    }

    fn target(&mut self, params: &Value) -> Check<()> {
        let target = &params["targetInfo"];
        let url = field(target, "url")?;
        // Chrome opens its own interface and built-in extensions. A web page
        // cannot create either kind of target.
        if (target["type"] == "browser_ui" && url.starts_with("chrome://"))
            || (target["type"] == "service_worker" && url.starts_with("chrome-extension://"))
        {
            return Ok(());
        }
        if !url.is_empty() && url != "about:blank" && !self.allowed(url) {
            self.blocked(url);
            return Ok(());
        }
        if matches!(
            target["type"].as_str(),
            Some("shared_worker" | "service_worker")
        ) {
            self.report.fail("unsupported background worker");
        }
        if params["waitingForDebugger"] == true {
            if target["type"] == "worker" && self.allowed(url) {
                let child = field(params, "sessionId")?;
                for method in ["Network.enable", "Runtime.enable", "Fetch.enable"] {
                    self.send(method, json!({}), child)?;
                }
                self.send(
                    "Target.setAutoAttach",
                    json!({"autoAttach":true,"waitForDebuggerOnStart":true,"flatten":true}),
                    child,
                )?;
                self.send("Runtime.runIfWaitingForDebugger", json!({}), child)?;
            } else {
                self.report.fail("unexpected window, frame or worker");
            }
        }
        Ok(())
    }

    fn event(&mut self, msg: &Value) -> Check<()> {
        let p = &msg["params"];
        let session = msg["sessionId"].as_str().unwrap_or_default();
        let key = || format!("{session}:{}", p["requestId"]);
        if msg.get("error").is_some() {
            self.report
                .fail("browser rejected a request or worker control");
        }
        match msg["method"].as_str().unwrap_or_default() {
            "Fetch.requestPaused" => {
                let url = field(&p["request"], "url")?;
                let id = &p["requestId"];
                if self.allowed(url) {
                    self.send("Fetch.continueRequest", json!({"requestId":id}), session)?;
                } else {
                    self.blocked(url);
                    self.send(
                        "Fetch.failRequest",
                        json!({"requestId":id,"errorReason":"BlockedByClient"}),
                        session,
                    )?;
                }
            }
            "Network.requestWillBeSent" => {
                let url = field(&p["request"], "url")?;
                if !self.allowed(url) && !url.starts_with("data:") {
                    self.blocked(url);
                }
                if self.requests.len() >= 2048 || url.len() > 65536 {
                    return Err(ExecutionError::OutputLimit);
                }
                self.requests.insert(key(), url.to_owned());
            }
            "Network.loadingFinished" => {
                self.requests.remove(&key());
            }
            "Network.loadingFailed" => {
                if let Some(url) = self.requests.remove(&key()) {
                    self.response(&url, None);
                } else {
                    self.report.fail("request failed");
                }
            }
            "Network.responseReceived" => {
                let response = &p["response"];
                if let Some(code @ 400..=599) = response["status"].as_u64() {
                    self.response(field(response, "url")?, Some(code));
                }
            }
            "Network.webSocketCreated" | "Network.webTransportCreated" => {
                self.blocked(field(p, "url")?);
            }
            "Page.windowOpen" => {
                let url = field(p, "url")?;
                if self.allowed(url) {
                    self.report.fail("unexpected new window");
                } else {
                    self.blocked(url);
                }
            }
            "Target.targetCreated" | "Target.targetInfoChanged" | "Target.attachedToTarget" => {
                self.target(p)?;
            }
            "Page.frameNavigated" => {
                let url = field(&p["frame"], "url")?;
                if url != "about:blank" && !self.allowed(url) {
                    self.blocked(url);
                }
            }
            "Runtime.consoleAPICalled" if p["type"] == "error" || p["type"] == "assert" => {
                self.report.fail("console error");
            }
            "Runtime.exceptionThrown" => self.report.fail("uncaught exception"),
            "Page.loadEventFired" if session == self.session => self.loaded = true,
            _ => {}
        }
        Ok(())
    }
}
