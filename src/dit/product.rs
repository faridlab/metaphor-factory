//! Product reports search through the same DIT workspace as their source issue.
use super::{DitError, Tracker, proposal_handle};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Serialize)]
pub(crate) struct Candidate {
    pub handle: String,
    pub id: String,
    pub summary: String,
}

pub(crate) trait Search {
    fn search_issues(&self, term: &str) -> Result<BTreeMap<String, String>, DitError>;
    fn fetch_issue(&self, handle: &str, line: &str) -> Result<Candidate, DitError>;
}

fn hits(listing: &str) -> Result<BTreeMap<String, String>, DitError> {
    let mut lines = listing.lines();
    let count = lines.next_back().ok_or(DitError::Proposal)?;
    let mut rows = BTreeMap::new();
    for line in lines {
        let handle = proposal_handle(line)?;
        // A numbered handle is # followed by at most ten decimal digits.
        if handle.len() > 11 || rows.insert(handle, line.to_owned()).is_some() {
            return Err(DitError::Proposal);
        }
    }
    let noun = if rows.len() == 1 { "issue" } else { "issues" };
    if count != format!("{} {noun}", rows.len()) {
        return Err(DitError::Proposal);
    }
    Ok(rows)
}

impl Search for Tracker<'_> {
    fn search_issues(&self, term: &str) -> Result<BTreeMap<String, String>, DitError> {
        // Only normalized words may enter the quoted DQL search.
        if term.trim().is_empty() || !term.chars().all(|c| c.is_alphanumeric() || c == ' ') {
            return Err(DitError::Proposal);
        }
        let bytes = self.invoke(None, "list", &[&format!("~ \"{term}\"")])?;
        hits(std::str::from_utf8(&bytes).map_err(|_| DitError::Proposal)?)
    }

    fn fetch_issue(&self, handle: &str, line: &str) -> Result<Candidate, DitError> {
        let page = self.issue_page(handle, "20000")?;
        let issue = page.issue;
        if super::short_reference(&issue.id).is_none() {
            return Err(DitError::IssueIdentity);
        }
        let mut summary = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if let Some(body) = page.sections["body"]["text"].as_str() {
            summary.push(' ');
            summary.extend(
                body.chars()
                    .take(320)
                    .map(|c| if c.is_control() { ' ' } else { c }),
            );
        }
        Ok(Candidate {
            handle: handle.to_owned(),
            id: issue.id,
            summary,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_refuses_partial_or_malformed_listings() -> Result<(), DitError> {
        assert_eq!(hits("0 issues\n")?.len(), 0);
        let rows = hits("#2   todo   First\nABCDEFG   done   Second\n2 issues\n")?;
        assert_eq!(rows["ABCDEFG"], "ABCDEFG   done   Second");
        assert!(hits("#2  todo  First\n2 issues\n").is_err());
        assert!(hits("unexpected\n1 issue").is_err());
        Ok(())
    }
}
