//! One bounded HTTP/1.1 read per connection. There is no file server.
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use metaphor_factory::safety;

use super::{Config, graph::Inspection, pages};

const CONNECTIONS: usize = 4;
const TIMEOUT: Duration = Duration::from_secs(2);
const BAD: &str = "400 Bad Request";
const DENIED: &str = "403 Forbidden";
const TIMEOUT_STATUS: &str = "408 Request Timeout";
const REDIRECT: &str = "303 See Other";
const METHOD: &str = "405 Method Not Allowed";

struct Session<'a> {
    config: &'a Config,
    path: &'a Path,
    inspection: &'a Inspection,
    host: String,
    prefix: String,
    token: String,
    cookie: String,
    exchanged: AtomicBool,
}

fn secret() -> anyhow::Result<String> {
    use std::fmt::Write as _;
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    let mut hex = String::with_capacity(64);
    for byte in bytes {
        write!(hex, "{byte:02x}")?;
    }
    Ok(hex)
}

// The length is public. Examine every byte and keep the optimizer from
// replacing the reduction with an early-exit string comparison.
fn matches_secret(expected: &str, value: &str) -> bool {
    if expected.len() != value.len() {
        return false;
    }
    let mut difference = 0;
    for (left, right) in expected.bytes().zip(value.bytes()) {
        difference |= std::hint::black_box(left ^ right);
    }
    difference == 0
}

pub(super) fn serve(
    config: &Config,
    path: &Path,
    port: u16,
    inspection: &Inspection,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    safety::check()?;
    let stop = crate::execution::cancellation(false)?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    listener.set_nonblocking(true)?;
    let addr = listener.local_addr()?;
    let session = Session {
        config,
        path,
        inspection,
        host: addr.to_string(),
        // Cookies ignore ports. Give this instance its own path so ordinary
        // requests to other loopback services do not carry the cookie.
        prefix: format!("/console-{}", secret()?),
        token: secret()?,
        cookie: format!("factory_session={}", secret()?),
        exchanged: AtomicBool::new(false),
    };
    writeln!(
        out,
        "http://{addr}{}/?token={}",
        session.prefix, session.token
    )?;
    out.flush()?;
    thread::scope(|scope| -> anyhow::Result<()> {
        let mut workers = Vec::with_capacity(CONNECTIONS);
        while !stop.load(Ordering::Relaxed) && safety::check().is_ok() {
            workers.retain(|worker: &thread::ScopedJoinHandle<'_, ()>| !worker.is_finished());
            if workers.len() < CONNECTIONS {
                match listener.accept() {
                    Ok((socket, _)) => {
                        let session = &session;
                        let stop = &stop;
                        workers.push(thread::Builder::new().spawn_scoped(scope, move || {
                            let _monitor = session.config.monitor();
                            let _ = session.respond(socket, stop);
                        })?);
                        continue;
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                    Err(error) => return Err(error.into()),
                }
            }
            thread::sleep(Duration::from_millis(15));
        }
        stop.store(true, Ordering::Relaxed);
        Ok(())
    })
}

fn read_request<'a>(socket: &mut TcpStream, bytes: &'a mut [u8]) -> Result<&'a str, &'static str> {
    let deadline = Instant::now() + TIMEOUT;
    let mut used = 0;
    let mut line = 0;
    loop {
        let left = deadline
            .checked_duration_since(Instant::now())
            .ok_or(TIMEOUT_STATUS)?;
        socket
            .set_read_timeout(Some(left))
            .map_err(|_| TIMEOUT_STATUS)?;
        let count = socket
            .read(&mut bytes[used..])
            .map_err(|error| match error.kind() {
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => TIMEOUT_STATUS,
                _ => BAD,
            })?;
        if count == 0 {
            return Err(BAD);
        }
        for i in used..used + count {
            if i - line > 2048 {
                return Err(BAD);
            }
            if bytes[i] == b'\n' {
                if i == line || bytes[i - 1] != b'\r' {
                    return Err(BAD);
                }
                if i == line + 1 {
                    return std::str::from_utf8(&bytes[..line]).map_err(|_| BAD);
                }
                line = i + 1;
            }
        }
        used += count;
        if used == bytes.len() {
            return Err(BAD);
        }
    }
}

impl Session<'_> {
    fn authorize<'a>(&self, raw: &'a str) -> Result<&'a str, &'static str> {
        let mut lines = raw.split_terminator("\r\n");
        let mut parts = lines.next().ok_or(BAD)?.split(' ');
        let method = parts.next().ok_or(BAD)?;
        let target = parts.next().ok_or(BAD)?;
        if parts.next() != Some("HTTP/1.1")
            || parts.next().is_some()
            || !target.starts_with('/')
            || !target
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/?=-".contains(&b))
        {
            return Err(BAD);
        }
        if !matches!(method, "GET" | "HEAD") {
            return Err(METHOD);
        }
        let mut seen = std::collections::BTreeSet::new();
        let mut authenticated = false;
        for line in lines {
            let (key, value) = line.split_once(':').ok_or(BAD)?;
            if seen.len() >= 32
                || key.is_empty()
                || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                || !value.bytes().all(|b| b == b' ' || b.is_ascii_graphic())
            {
                return Err(BAD);
            }
            let key = key.to_ascii_lowercase();
            let value = value.trim();
            match key.as_str() {
                "host" if value != self.host => return Err(DENIED),
                "origin" if value.strip_prefix("http://") != Some(self.host.as_str()) => {
                    return Err(DENIED);
                }
                "sec-fetch-site" if !matches!(value, "same-origin" | "none") => return Err(DENIED),
                "transfer-encoding" | "content-length" | "expect" | "upgrade" => return Err(BAD),
                "cookie" => {
                    authenticated = value
                        .split(';')
                        .any(|pair| matches_secret(&self.cookie, pair.trim()));
                }
                _ => {}
            }
            if !seen.insert(key) {
                return Err(BAD);
            }
        }
        if !seen.contains("host") {
            return Err(DENIED);
        }
        let target = target.strip_prefix(&self.prefix).ok_or(DENIED)?;
        if let Some(token) = target.strip_prefix("/?token=") {
            if method == "GET"
                && matches_secret(&self.token, token)
                && !self.exchanged.swap(true, Ordering::Relaxed)
            {
                return Err(REDIRECT);
            }
            return Err(DENIED);
        }
        if !authenticated || !self.exchanged.load(Ordering::Relaxed) {
            return Err(DENIED);
        }
        Ok(target)
    }

    fn respond(&self, mut socket: TcpStream, stop: &AtomicBool) -> io::Result<()> {
        socket.set_nonblocking(false)?;
        let mut bytes = [0; 8192];
        let result = read_request(&mut socket, &mut bytes)
            .and_then(|request| self.authorize(request))
            .and_then(|target| {
                pages::render(
                    self.config,
                    self.path,
                    &self.prefix,
                    target,
                    self.inspection,
                )
            });
        let (status, body) = match result {
            Ok(body) => ("200 OK", body),
            Err(REDIRECT) => (REDIRECT, String::new()),
            Err(status) => (status, status.to_owned()),
        };
        if stop.load(Ordering::Relaxed) || safety::check().is_err() {
            return Ok(());
        }
        let extra = match status {
            REDIRECT => format!(
                "Location: {0}/\r\nSet-Cookie: {1}; Path={0}/; HttpOnly; SameSite=Strict\r\n",
                self.prefix, self.cookie
            ),
            METHOD => "Allow: GET, HEAD\r\n".to_owned(),
            _ => String::new(),
        };
        let mut response = format!(
            "HTTP/1.1 {status}\r\n{extra}Connection: close\r\n\
            Content-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
            Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; script-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\n\
            X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\
            Cache-Control: no-store\r\nX-Frame-Options: DENY\r\nCross-Origin-Resource-Policy: same-origin\r\n\r\n",
            body.len()
        );
        if !bytes.starts_with(b"HEAD ") {
            response.push_str(&body);
        }
        let deadline = Instant::now() + TIMEOUT;
        let mut remaining = response.as_bytes();
        while !remaining.is_empty() && !stop.load(Ordering::Relaxed) {
            socket.set_write_timeout(Some(deadline.saturating_duration_since(Instant::now())))?;
            let sent = socket.write(remaining)?;
            if sent == 0 {
                break;
            }
            remaining = &remaining[sent..];
        }
        Ok(())
    }
}
