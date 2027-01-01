//! Rank complete listings before requesting any issue pages.
use std::collections::btree_map::Entry;

use crate::dit::Candidate;

use super::{BTreeMap, BTreeSet, MAX_CANDIDATES, Plan, Search, Value, WorkflowError, json};

type Listing = BTreeMap<String, String>;

// Ten tasks with eight candidates each use at most 160 KiB of summary text
// after JSON escaping. The analyst's entire reply is limited to 32 KiB.
const SUMMARY_BYTES: usize = 1024;

fn terms(task: &super::plan::Task) -> BTreeSet<String> {
    std::iter::once(&task.title)
        .chain(&task.keywords)
        .map(|term| {
            term.split(|c: char| !c.is_alphanumeric())
                .filter(|word| !word.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

fn shortlist<'a>(
    queries: &BTreeSet<String>,
    listings: &'a BTreeMap<String, Listing>,
) -> (Vec<(&'a str, &'a str)>, usize) {
    let mut matches = BTreeMap::new();
    for query in queries {
        let listing = &listings[query];
        for (handle, line) in listing {
            let (counts, _) = matches
                .entry(handle.as_str())
                .or_insert_with(|| (Vec::new(), line.as_str()));
            counts.push(listing.len());
        }
    }
    // Compare the rarest matching term first, so that one exact match is never
    // displaced by several common words. An equal start with more terms wins.
    // Ties follow the handle, independent of the order DIT returned.
    let mut ranked: Vec<_> = matches
        .into_iter()
        .map(|(handle, (mut counts, line))| {
            counts.sort_unstable();
            counts.push(usize::MAX);
            (counts, handle, line)
        })
        .collect();
    ranked.sort_unstable();
    let omitted = ranked.len().saturating_sub(MAX_CANDIDATES);
    let selected = ranked
        .into_iter()
        .take(MAX_CANDIDATES)
        .map(|(_, handle, line)| (handle, line))
        .collect();
    (selected, omitted)
}

pub(super) fn candidates(
    plan: &Plan,
    search: &dyn Search,
) -> Result<(Value, Value), WorkflowError> {
    let mut listings = BTreeMap::new();
    let mut tasks = Vec::new();
    for task in &plan.tasks {
        let queries = terms(task);
        for term in &queries {
            if let Entry::Vacant(slot) = listings.entry(term.clone()) {
                slot.insert(search.search_issues(term)?);
            }
        }
        tasks.push((&task.id, queries));
    }

    let mut pages: BTreeMap<&str, Candidate> = BTreeMap::new();
    let mut candidates = json!({});
    let mut omitted = json!({});
    for (id, queries) in tasks {
        let (selected, count) = shortlist(&queries, &listings);
        omitted[id] = json!(count);
        let mut hits = json!({});
        for (handle, line) in selected {
            if let Entry::Vacant(slot) = pages.entry(handle) {
                let mut hit = search.fetch_issue(handle, line)?;
                hit.summary
                    .truncate(hit.summary.floor_char_boundary(SUMMARY_BYTES));
                slot.insert(hit);
            }
            hits[handle] = json!(pages[handle]);
        }
        candidates[id] = hits;
    }
    Ok((candidates, omitted))
}
