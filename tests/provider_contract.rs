use std::path::Path;
use std::process::Command;

use metaphor_factory::provider::{
    Adapter, AuthStatus, Capabilities, Event, Invocation, ProviderError, Request, Role, Stream,
};

struct FakeProvider {
    available: bool,
    authentication: AuthStatus,
}

impl Adapter for FakeProvider {
    fn probe(&self) -> Result<Capabilities, ProviderError> {
        if !self.available {
            return Err(ProviderError::Unavailable {
                name: "fake",
                source: std::io::ErrorKind::NotFound.into(),
            });
        }
        Ok(Capabilities {
            version: "1".to_owned(),
            roles: vec![Role::Implement],
            authentication: self.authentication,
        })
    }

    fn prepare(&self, request: &Request<'_>) -> Result<Invocation, ProviderError> {
        self.probe()?.require(request.role)?;
        let mut command = Command::new("fake");
        command.current_dir(request.checkout);
        Ok(Invocation {
            command,
            stdin: request.prompt.as_bytes().to_vec(),
        })
    }

    fn decode(&mut self, line: &str) -> Result<Option<Event>, ProviderError> {
        Ok(Some(serde_json::from_str(line)?))
    }
}

#[test]
fn run_contract_combines_events_and_exit_status() -> anyhow::Result<()> {
    let mut adapter = FakeProvider {
        available: true,
        authentication: AuthStatus::ReportedAvailable,
    };
    let mut stream = Stream::default();
    for line in [
        r#"{"event":"started","session":"test-session"}"#,
        r#"{"event":"progress"}"#,
        r#"{"event":"completed","output":"ready"}"#,
    ] {
        if let Some(event) = adapter.decode(line)? {
            stream.apply(event)?;
        }
    }
    assert!(matches!(
        adapter.decode("not JSON"),
        Err(ProviderError::Malformed(_))
    ));
    let complete = stream.finish(true)?;
    assert_eq!(complete.session, "test-session");
    assert_eq!(complete.output, "ready");
    assert!(complete.usage.is_none());
    assert_eq!(
        adapter.decode(r#"{"event":"failed"}"#)?,
        Some(Event::Failed { usage: None })
    );
    assert!(matches!(
        Stream::Failed { usage: None }.finish(true),
        Err(ProviderError::Failed)
    ));
    assert!(matches!(
        Stream::default().finish(true),
        Err(ProviderError::Incomplete)
    ));
    assert!(matches!(
        Stream::Completed {
            session: "test".to_owned(),
            output: "ready".to_owned(),
            usage: None
        }
        .finish(false),
        Err(ProviderError::Failed)
    ));
    Ok(())
}

#[test]
fn invocation_respects_availability_and_capabilities() -> anyhow::Result<()> {
    let mut adapter = FakeProvider {
        available: false,
        authentication: AuthStatus::Unknown,
    };
    let mut request = Request {
        role: Role::Implement,
        checkout: Path::new("approved"),
        prompt: "synthetic task",
    };
    assert!(matches!(
        adapter.prepare(&request),
        Err(ProviderError::Unavailable { .. })
    ));
    adapter.available = true;
    request.role = Role::Review;
    assert!(matches!(
        adapter.prepare(&request),
        Err(ProviderError::UnsupportedRole(Role::Review))
    ));
    request.role = Role::Implement;
    adapter.authentication = AuthStatus::ReportedUnavailable;
    assert!(matches!(
        adapter.prepare(&request),
        Err(ProviderError::AuthenticationUnavailable)
    ));
    adapter.authentication = AuthStatus::ReportedAvailable;
    let invocation = adapter.prepare(&request)?;
    assert_eq!(invocation.command.get_current_dir(), Some(request.checkout));
    assert_eq!(invocation.stdin, request.prompt.as_bytes());
    Ok(())
}
