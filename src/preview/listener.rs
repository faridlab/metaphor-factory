//! A successful HTTP probe alone cannot establish the bind address or the owner.
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

use anyhow::{Result, ensure};

#[cfg(target_os = "linux")]
pub(super) fn private(pid: u32, port: u16) -> Result<bool> {
    use anyhow::Context;
    use std::fs;
    let mut found = false;
    for table in ["tcp", "tcp6"] {
        let text = match fs::read_to_string(format!("/proc/net/{table}")) {
            Err(e) if table == "tcp6" && e.kind() == std::io::ErrorKind::NotFound => continue,
            result => result?,
        };
        for row in text.lines().skip(1) {
            let fields: Vec<_> = row.split_whitespace().collect();
            ensure!(fields.len() >= 10, "invalid TCP table");
            if fields[3] != "0A" {
                continue;
            }
            let (ip, number) = fields[1].split_once(':').context("missing TCP port")?;
            if u16::from_str_radix(number, 16)? != port {
                continue;
            }
            ensure!(
                table == "tcp"
                    && u32::from_str_radix(ip, 16)?.to_ne_bytes() == Ipv4Addr::LOCALHOST.octets(),
                "preview listener is not loopback only"
            );
            let socket = format!("socket:[{}]", fields[9]);
            ensure!(
                fs::read_dir(format!("/proc/{pid}/fd"))?
                    .flatten()
                    .any(|fd| fs::read_link(fd.path())
                        .is_ok_and(|target| target == std::path::Path::new(&socket))),
                "preview listener belongs to another process"
            );
            found = true;
        }
    }
    Ok(found)
}

#[cfg(target_os = "macos")]
pub(super) fn private(pid: u32, port: u16) -> Result<bool> {
    let result = std::process::Command::new("/usr/sbin/lsof")
        .env_clear()
        .args([
            "-nP",
            "-a",
            &format!("-iTCP:{port}"),
            "-sTCP:LISTEN",
            "-Fpn",
        ])
        .output()?;
    if !result.status.success() && result.stdout.is_empty() {
        return Ok(false);
    }
    ensure!(
        result.status.success(),
        "could not inspect preview listener"
    );
    let mut owner = false;
    let mut found = false;
    for field in std::str::from_utf8(&result.stdout)?.lines() {
        if let Some(value) = field.strip_prefix('p') {
            owner = value.parse::<u32>()? == pid;
        } else if let Some(address) = field.strip_prefix('n') {
            ensure!(
                owner && address == format!("127.0.0.1:{port}"),
                "preview needs its own loopback listener"
            );
            found = true;
        }
    }
    Ok(found)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(super) fn private(_: u32, _: u16) -> Result<bool> {
    anyhow::bail!("cannot verify the preview listener on this platform")
}

pub(super) fn healthy(port: u16, path: &str) -> bool {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let timeout = Duration::from_millis(250);
    let probe = || -> std::io::Result<bool> {
        let mut stream = TcpStream::connect_timeout(&address, timeout)?;
        stream.set_write_timeout(Some(timeout))?;
        stream.set_read_timeout(Some(timeout))?;
        write!(
            stream,
            "GET {path} HTTP/1.0\r\nHost: {address}\r\nConnection: close\r\n\r\n"
        )?;
        let mut status = [0; 13];
        stream.read_exact(&mut status)?;
        Ok(matches!(&status[..9], b"HTTP/1.0 " | b"HTTP/1.1 ")
            && status[9] == b'2'
            && status[10..12].iter().all(u8::is_ascii_digit)
            && status[12] == b' ')
    };
    probe().unwrap_or(false)
}
