//! One bounded HTTP/1.1 read per connection. There is no file server.
use nix::poll::{PollFd, PollFlags, poll};
use std::borrow::Cow;
use std::fmt::Write as _;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::fd::AsFd;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub(super) use metaphor_factory::service::secret;
use metaphor_factory::{
    safety,
    service::{Lease, matches_secret},
};

use super::{
    Config, api, app,
    data::{self, Problem},
    graph::Inspection,
    pages,
};

const POLL_MS: u16 = 250;
const CONNECTIONS: usize = 32;
const READERS: usize = 4;
const SEND: Duration = Duration::from_secs(10);
const HTML: &str = "text/html; charset=utf-8";
const JSON: &str = "application/json; charset=utf-8";
const POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; script-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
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
    cookie: String,
    mode: Mode<'a>,
    readers: Readers,
    stop: Arc<AtomicBool>,
    exchanged: AtomicBool,
}

#[derive(Clone, Copy)]
enum Mode<'a> {
    Foreground(&'a str),
    Service(&'a Lease),
}

impl Mode<'_> {
    fn token_prefix(self) -> &'static str {
        match self {
            Self::Foreground(_) => "/?token=",
            Self::Service(_) => "/app/?token=",
        }
    }
}

impl Session<'_> {
    fn sign_in(&self, token: &str) -> Option<&'static str> {
        match self.mode {
            Mode::Foreground(expected) => (matches_secret(expected, token)
                && !self.exchanged.swap(true, Ordering::Relaxed))
            .then_some("/"),
            Mode::Service(lease) => {
                if !lease.exchange(token).ok()? {
                    return None;
                }
                self.exchanged.store(true, Ordering::Relaxed);
                Some("/app/")
            }
        }
    }

    fn ended(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
            || (matches!(self.mode, Mode::Foreground(_)) && safety::check().is_err())
    }
}

#[derive(Default)]
struct Readers {
    count: Mutex<usize>,
    available: Condvar,
}

struct Permit<'a>(&'a Readers);

impl Readers {
    fn acquire(&self) -> Result<Permit<'_>, Problem> {
        let count = self
            .count
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (mut count, _) = self
            .available
            .wait_timeout_while(count, TIMEOUT, |n| *n >= READERS)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *count >= READERS {
            return Err(Problem::BUSY);
        }
        *count += 1;
        Ok(Permit(self))
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        *self
            .0
            .count
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) -= 1;
        self.0.available.notify_one();
    }
}

pub(super) fn serve(
    config: &Config,
    path: &Path,
    port: u16,
    inspection: &Inspection,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    safety::check()?;
    start(
        config,
        path,
        port,
        inspection,
        Mode::Foreground(&secret()?),
        out,
    )
}

pub(crate) fn serve_service(
    config: &Config,
    path: &Path,
    port: u16,
    lease: &Lease,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let inspection = Inspection::load(config, None, None)?;
    start(config, path, port, &inspection, Mode::Service(lease), out)
}

fn start(
    config: &Config,
    path: &Path,
    port: u16,
    inspection: &Inspection,
    mode: Mode<'_>,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let stop = crate::execution::cancellation(false)?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("Cannot listen on port {port}. Choose another --port. {error}"),
        )
    })?;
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
        mode,
        stop,
        exchanged: AtomicBool::new(false),
        cookie: format!("factory_session={}", secret()?),
        readers: Readers::default(),
    };
    match mode {
        Mode::Foreground(token) => writeln!(out, "http://{addr}{}/?token={token}", session.prefix)?,
        Mode::Service(lease) => {
            let record = lease.publish(addr.port(), session.prefix.clone())?;
            crate::write_json(
                &mut *out,
                &serde_json::json!({"running":true,"port":record.port,"version":record.version}),
            )?;
        }
    }
    out.flush()?;
    listen(&listener, &session)
}

fn broken_listener(error: &io::Error) -> bool {
    use nix::libc;
    matches!(
        error.raw_os_error(),
        Some(libc::EBADF | libc::EINVAL | libc::ENOTSOCK)
    )
}

fn listen(listener: &TcpListener, session: &Session<'_>) -> anyhow::Result<()> {
    thread::scope(|scope| -> anyhow::Result<()> {
        let mut workers: Vec<thread::ScopedJoinHandle<'_, ()>> = Vec::with_capacity(CONNECTIONS);
        let mut pending = [PollFd::new(listener.as_fd(), PollFlags::POLLIN)];
        while !session.ended() && !matches!(session.mode, Mode::Service(lease) if lease.stopping())
        {
            for worker in workers.extract_if(.., |worker| worker.is_finished()) {
                let _ = worker.join();
            }
            let fds = if workers.len() < CONNECTIONS {
                &mut pending[..]
            } else {
                &mut []
            };
            let accepted = match poll(fds, POLL_MS) {
                Ok(0) | Err(nix::errno::Errno::EINTR) => continue,
                Err(error) => Err(io::Error::from(error)),
                Ok(_) => listener.accept(),
            };
            match accepted {
                Ok((socket, _)) => {
                    if let Ok(worker) = thread::Builder::new().spawn_scoped(scope, move || {
                        let _monitor = session.config.monitor();
                        let _ = session.respond(socket);
                    }) {
                        workers.push(worker);
                        continue;
                    }
                }
                Err(error) if broken_listener(&error) => return Err(error.into()),
                Err(_) => {}
            }
            // A full file or thread table can leave the listener readable.
            thread::sleep(Duration::from_millis(u64::from(POLL_MS)));
        }
        session.stop.store(true, Ordering::Relaxed);
        for worker in workers {
            let _ = worker.join();
        }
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
                .all(|b| b.is_ascii_alphanumeric() || b"/?=-.%_~!'()*&+".contains(&b))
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
        if target.starts_with(self.mode.token_prefix()) {
            return if method == "GET" {
                Ok(target)
            } else {
                Err(DENIED)
            };
        }
        if !authenticated || !self.exchanged.load(Ordering::Relaxed) {
            return Err(DENIED);
        }
        let path = target
            .split_once('?')
            .map_or(target, |(p, _)| p)
            .to_ascii_lowercase();
        if path.contains("..") || path.contains("%2e") || path.contains("%2f") {
            return Err("404 Not Found");
        }
        Ok(target)
    }

    fn route(&self, target: &str) -> Result<Response, Problem> {
        let config = Config::load(self.path).map_err(|_| Problem::UNAVAILABLE)?;
        if config.state_dir() != self.config.state_dir() {
            return Err(Problem::new(
                "unavailable",
                "The configured state folder changed. Restart the console with the intended configuration.",
            ));
        }
        if let Some(token) = target.strip_prefix(self.mode.token_prefix()) {
            let landing = self.sign_in(token).ok_or(SIGNED_OUT)?;
            let mut response = Response::redirect(&format!("{}{landing}", self.prefix));
            let _ = write!(
                response.extra,
                "Set-Cookie: {}; Path={}/; HttpOnly; SameSite=Strict\r\n",
                self.cookie, self.prefix
            );
            return Ok(response);
        }
        let path = target.split_once('?').map_or(target, |(p, _)| p);
        if path == "/app" || path.starts_with("/app/") {
            return app::serve(&self.prefix, path);
        }
        let _permit = self.readers.acquire()?;
        if target.starts_with("/api/") {
            let question = api::parse(target)?;
            let value = data::answer(&config, self.path, &question)?;
            return Ok(Response::json(&value));
        }
        pages::render(&config, self.path, &self.prefix, target, self.inspection).map(Response::html)
    }

    fn respond(&self, mut socket: TcpStream) -> io::Result<()> {
        socket.set_nonblocking(false)?;
        let mut bytes = [0; 8192];
        let request = read_request(&mut socket, &mut bytes);
        let result = catch_unwind(AssertUnwindSafe(|| {
            let target = request
                .and_then(|raw| self.authorize(raw))
                .map_err(request_problem)?;
            self.route(target)
                .map_err(|problem| (status_for(problem), problem))
        }));
        // Even a refused request can be recognised as an API call. Never use
        // this untrusted request line for routing or authentication.
        let api = bytes.split(|&b| b == b' ').nth(1).is_some_and(|target| {
            let path = target.split(|&b| b == b'?').next().unwrap_or_default();
            path.windows(5).any(|part| part == b"/api/")
        });
        let response = match result {
            Ok(Ok(response)) => response,
            Ok(Err((status, mut problem))) => {
                if matches!(self.mode, Mode::Service(_)) && problem.code == "newer_records" {
                    problem.message = "Upgrade the Factory, then run metaphor-factory service stop and metaphor-factory service start with the same configuration.";
                }
                Response::error(api, status, problem)
            }
            Err(_) => Response::error(api, "500 Internal Server Error", Problem::UNAVAILABLE),
        };
        if self.ended() {
            return Ok(());
        }
        response.send(&mut socket, self, !bytes.starts_with(b"HEAD "))
    }
}

const SIGNED_OUT: Problem = Problem::new("not_signed_in", "Sign in with a new console link.");

fn status_for(problem: Problem) -> &'static str {
    match problem.code {
        "not_found" => "404 Not Found",
        "not_signed_in" => DENIED,
        "bad_request" => BAD,
        _ => "503 Service Unavailable",
    }
}

fn request_problem(status: &'static str) -> (&'static str, Problem) {
    let problem = match status {
        DENIED => SIGNED_OUT,
        METHOD => Problem::new("method_not_allowed", "Use GET or HEAD."),
        "404 Not Found" => Problem::NOT_FOUND,
        _ => Problem::BAD,
    };
    (status, problem)
}

pub(super) struct Response {
    status: &'static str,
    mime: &'static str,
    body: Cow<'static, [u8]>,
    extra: String,
    pub policy: String,
}

impl Response {
    pub fn asset(mime: &'static str, bytes: &'static [u8]) -> Self {
        Self {
            status: "200 OK",
            mime,
            body: Cow::Borrowed(bytes),
            extra: String::new(),
            policy: POLICY.into(),
        }
    }

    pub fn html(page: String) -> Self {
        Self {
            body: Cow::Owned(page.into_bytes()),
            ..Self::asset(HTML, b"")
        }
    }

    fn json(value: &serde_json::Value) -> Self {
        Self {
            body: Cow::Owned(value.to_string().into_bytes()),
            ..Self::asset(JSON, b"")
        }
    }

    pub fn redirect(location: &str) -> Self {
        Self {
            status: REDIRECT,
            extra: format!("Location: {location}\r\n"),
            ..Self::asset(HTML, b"")
        }
    }

    fn error(api: bool, status: &'static str, problem: Problem) -> Self {
        let mut response = if api {
            Self::json(&problem.envelope())
        } else {
            Self::html(format!(
                "<!doctype html><title>{status}</title><p>{}</p>",
                problem.message
            ))
        };
        response.status = status;
        if status == METHOD {
            response.extra = "Allow: GET, HEAD\r\n".into();
        }
        response
    }

    fn send(&self, socket: &mut TcpStream, session: &Session<'_>, body: bool) -> io::Result<()> {
        let header = format!(
            "HTTP/1.1 {}\r\n{}Connection: close\r\n\
            Content-Type: {}\r\nContent-Length: {}\r\n\
            Content-Security-Policy: {}\r\n\
            X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\
            Cache-Control: no-store\r\nX-Frame-Options: DENY\r\nCross-Origin-Resource-Policy: same-origin\r\n\r\n",
            self.status,
            self.extra,
            self.mime,
            self.body.len(),
            self.policy
        );
        let deadline = Instant::now() + SEND;
        for mut remaining in [
            header.as_bytes(),
            if body { self.body.as_ref() } else { &[] },
        ] {
            while !remaining.is_empty() && !session.ended() {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Ok(());
                }
                socket.set_write_timeout(Some(left.min(Duration::from_millis(250))))?;
                match socket.write(remaining) {
                    Ok(0) => return Ok(()),
                    Ok(sent) => remaining = &remaining[sent..],
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                        ) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_bad_listeners_end_the_accept_loop() {
        use nix::libc;
        for code in [libc::ECONNABORTED, libc::EMFILE, libc::EINTR] {
            assert!(!broken_listener(&io::Error::from_raw_os_error(code)));
        }
        for code in [libc::EBADF, libc::EINVAL, libc::ENOTSOCK] {
            assert!(broken_listener(&io::Error::from_raw_os_error(code)));
        }
    }

    #[test]
    fn a_panicking_reader_releases_its_place() {
        let readers = Readers::default();
        let result = catch_unwind(|| {
            let _permit = readers.acquire().unwrap();
            panic!("request failed");
        });
        assert!(result.is_err());
        let permits: Vec<_> = (0..READERS).map(|_| readers.acquire().unwrap()).collect();
        assert!(matches!(
            readers.acquire(),
            Err(Problem { code: "busy", .. })
        ));
        drop(permits);
        assert!(readers.acquire().is_ok());
    }
}
