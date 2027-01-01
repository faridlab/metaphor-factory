//! Only the operator's client directory and endpoint may select a server.
use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::Deserialize;

use super::{
    WorkflowError,
    database::{Snapshot, capture, failure},
};

const ADMIN_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Server {
    host: String,
    port: u16,
    user: String,
    bin: PathBuf,
}

impl Server {
    pub(super) fn valid(&self) -> bool {
        let socket = Path::new(&self.host);
        self.port != 0
            && self.bin.is_absolute()
            && !self.user.is_empty()
            && self
                .user
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            && (self.host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
                || (socket.is_absolute()
                    && !self.host.contains([',', '\0'])
                    && !socket.components().any(|c| c == Component::ParentDir)))
    }

    pub(super) fn outside(&self, source: &Path) -> Result<bool, WorkflowError> {
        for tool in ["psql", "createdb", "dropdb"] {
            if self.bin.join(tool).canonicalize()?.starts_with(source) {
                return Ok(false);
            }
        }
        let socket = Path::new(&self.host);
        Ok(!socket.is_absolute() || !socket.canonicalize()?.starts_with(source))
    }

    pub(super) fn configure(&self, cmd: &mut Command, name: &str) {
        cmd.env("PGHOST", &self.host)
            .env("PGPORT", self.port.to_string())
            .env("PGUSER", &self.user)
            .env("PGDATABASE", name)
            .env("PGCONNECT_TIMEOUT", "5");
    }

    fn admin(&self, program: &str) -> Command {
        let mut cmd = Command::new(self.bin.join(program));
        cmd.current_dir("/").env_clear().arg("-w");
        self.configure(&mut cmd, "postgres");
        cmd
    }

    fn query(
        &self,
        name: &str,
        sql: &str,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>, WorkflowError> {
        let mut cmd = self.admin("psql");
        cmd.args(["-X", "-qAt", "-v", "ON_ERROR_STOP=1", "-d", name, "-c", sql]);
        capture(cmd, timeout, cancel)
    }

    // Both values interpolated into catalog queries are generated and checked
    // locally. No migration, connection string or table name supplies SQL here.
    pub(super) fn identity(&self, name: &str) -> Result<Option<(u32, String)>, WorkflowError> {
        let sql = format!(
            "SELECT json_build_array(oid::bigint, COALESCE(shobj_description(oid,'pg_database'),'')) FROM pg_catalog.pg_database WHERE datname='{name}'"
        );
        let data = self.query("postgres", &sql, ADMIN_TIMEOUT, &AtomicBool::new(false))?;
        if data.is_empty() {
            return Ok(None);
        }
        serde_json::from_slice(&data)
            .map(Some)
            .map_err(|_| failure("cannot verify private database identity"))
    }

    pub(super) fn create(&self, name: &str, marker: &str) -> Result<u32, WorkflowError> {
        let mut cmd = self.admin("createdb");
        // createdb installs the random description before any project command.
        // Finish this bounded operation even when cancellation arrives.
        cmd.args([
            "--maintenance-db=postgres",
            "--template=template0",
            name,
            marker,
        ]);
        capture(cmd, ADMIN_TIMEOUT, &AtomicBool::new(false))?;
        match self.identity(name)? {
            Some((oid, description)) if description == marker => Ok(oid),
            _ => Err(failure("could not confirm database creation")),
        }
    }

    pub(super) fn remove(
        &self,
        name: &str,
        marker: &str,
        oid: Option<u32>,
    ) -> Result<(), WorkflowError> {
        let Some((actual, description)) = self.identity(name)? else {
            return Ok(());
        };
        if description != marker || oid.is_some_and(|expected| actual != expected) {
            return Err(failure("database ownership unconfirmed, refusing removal"));
        }
        let mut cmd = self.admin("dropdb");
        cmd.args(["--maintenance-db=postgres", name]);
        capture(cmd, ADMIN_TIMEOUT, &AtomicBool::new(false))?;
        Ok(())
    }

    pub(super) fn snapshot(
        &self,
        name: &str,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<Snapshot, WorkflowError> {
        let data = self.query(name, include_str!("snapshot.sql"), timeout, cancel)?;
        serde_json::from_slice(&data).map_err(|_| failure("invalid PostgreSQL snapshot"))
    }

    pub(super) fn seed(
        &self,
        name: &str,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<(), WorkflowError> {
        self.query(name,r"
            SET search_path = pg_catalog;
            DO $seed$
            DECLARE t record; empty boolean;
            BEGIN
              FOR t IN SELECT oid::regclass AS tab FROM pg_class
                WHERE relkind IN ('r','p') AND NOT relispartition
                AND relnamespace IN (SELECT oid FROM pg_namespace WHERE nspname !~ '^pg_' AND nspname <> 'information_schema')
              LOOP
                EXECUTE format('SELECT NOT EXISTS (SELECT FROM %s)',t.tab) INTO empty;
                IF empty THEN
                  FOR i IN 1..1024 LOOP
                    EXECUTE format('INSERT INTO %s DEFAULT VALUES',t.tab);
                  END LOOP;
                END IF;
              END LOOP;
            END $seed$",timeout,cancel)?;
        Ok(())
    }

    pub(super) fn wait_sample(&self, name: &str, stop: &AtomicBool) -> Option<u64> {
        let sql = format!(
            "SELECT max(floor(1000 * extract(epoch FROM clock_timestamp()-l.waitstart)))::bigint
            FROM pg_catalog.pg_locks l JOIN pg_catalog.pg_stat_activity a USING (pid)
            WHERE NOT l.granted AND a.datname='{name}'"
        );
        let data = self
            .query("postgres", &sql, Duration::from_secs(2), stop)
            .ok()?;
        std::str::from_utf8(&data).ok()?.trim().parse().ok()
    }
}
