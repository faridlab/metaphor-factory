use super::data::{Only, Problem, Question};
use clap::ValueEnum;

pub(super) fn parse(target: &str) -> Result<Question, Problem> {
    let (path, query) = target
        .split_once('?')
        .map_or((target, None), |(p, q)| (p, Some(q)));
    let question = match path {
        "/api/v1/decisions" => Question::Decisions,
        "/api/v1/spend" => Question::Spend,
        "/api/v1/production" => Question::Production,
        "/api/v1/releases" => Question::Releases,
        "/api/v1/team" => Question::Team,
        "/api/v1/now" => Question::Now,
        "/api/v1/workspaces" => Question::Workspaces,
        "/api/v1/tools" => Question::Tools,
        "/api/v1/knowledge" => Question::Knowledge,
        "/api/v1/work" => {
            let mut project = None;
            let mut only = None;
            for pair in query.into_iter().flat_map(|q| q.split('&')) {
                let (key, value) = pair.split_once('=').ok_or(Problem::BAD)?;
                let value = decode(value)?;
                match key {
                    "project" if project.is_none() => project = Some(value),
                    "only" if only.is_none() => {
                        only = Some(Only::from_str(&value, false).map_err(|_| Problem::BAD)?);
                    }
                    _ => return Err(Problem::BAD),
                }
            }
            return Ok(Question::Work(project, only));
        }
        _ => {
            let id = path
                .strip_prefix("/api/v1/runs/")
                .filter(|id| id.bytes().all(|b| b.is_ascii_digit()))
                .ok_or(Problem::NOT_FOUND)?;
            Question::Run(id.parse().map_err(|_| Problem::NOT_FOUND)?)
        }
    };
    if query.is_some() {
        return Err(Problem::BAD);
    }
    Ok(question)
}

fn decode(raw: &str) -> Result<String, Problem> {
    let mut bytes = raw.bytes();
    let mut decoded = Vec::with_capacity(raw.len());
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let mut digit = || {
                bytes
                    .next()
                    .and_then(|b| char::from(b).to_digit(16))
                    .ok_or(Problem::BAD)
            };
            let value = digit()? * 16 + digit()?;
            decoded.push(u8::try_from(value).map_err(|_| Problem::BAD)?);
        } else {
            decoded.push(byte);
        }
    }
    let value = String::from_utf8(decoded).map_err(|_| Problem::BAD)?;
    if value.chars().any(char::is_control) {
        return Err(Problem::BAD);
    }
    Ok(value)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_decode_the_project_once() {
        let question = parse("/api/v1/work?project=a+b%2Fc%2520%26").unwrap();
        assert!(matches!(question, Question::Work(Some(p),None) if p == "a+b/c%20&"));
        for url in [
            "/api/v1/work?project=%2",
            "/api/v1/work?project=%C0%80",
            "/api/v1/work?project=%7F",
            "/api/v1/decisions?x",
        ] {
            assert!(matches!(
                parse(url),
                Err(Problem {
                    code: "bad_request",
                    ..
                })
            ));
        }
    }
}
