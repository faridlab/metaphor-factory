//! Find pairs in a whole tree. Review only has to search a small set of
//! additions. Both paths use the same candidates and four-token overlap.

use std::collections::HashMap;

use anyhow::Result;

use super::{Candidate, Function, SIMILAR, similarity};

fn bucket(gram: u32) -> usize {
    (gram.wrapping_mul(0x9e37_79b9) >> 16) as usize
}

// Rare windows first keeps the lists short. Collisions in the frequency
// estimate only affect order. The index keys are the full windows.
fn prefixes(grams: &[u32], counts: &[usize]) -> (Vec<u32>, usize) {
    let n = grams.len();
    // For lengths a <= b, a match shares at least 85% of a and 85/115
    // of b. In a common order the first shared window must occur in both
    // prefixes, since neither suffix alone can hold that many matches.
    let store = n + 1 - (SIMILAR * n).div_ceil(100);
    let query = n + 1 - (SIMILAR * n).div_ceil(200 - SIMILAR);
    let mut keys = grams.to_vec();
    keys.sort_unstable_by_key(|&g| (counts[bucket(g)], g));
    keys.truncate(query);
    let last = keys[store - 1];
    keys.dedup();
    let stored = keys.partition_point(|&g| (counts[bucket(g)], g) <= (counts[bucket(last)], last));
    (keys, stored)
}

// Keep lookup work linear in the number of indexed windows even when
// thousands of different bodies share a single common prefix window.
pub(crate) const WINDOW_LIMIT: usize = 4096;

pub(crate) fn indexed_pairs(
    mut functions: Vec<Function>,
    window_limit: usize,
    mut check_time: impl FnMut() -> Result<()>,
    mut emit: impl FnMut(usize, usize, &Function, &Function, usize) -> Result<()>,
) -> Result<u64> {
    if functions.len() < 2 {
        return Ok(0);
    }
    functions.sort_by_key(|f| f.body.len());
    let mut counts = vec![0_usize; 1 << 16];
    let mut candidates = Vec::with_capacity(functions.len());
    let mut parity = Vec::with_capacity(functions.len());
    for function in functions {
        check_time()?;
        let candidate = Candidate::new(function);
        let mut bits = 0_u128;
        for &gram in &candidate.grams {
            let bin = bucket(gram);
            counts[bin] += 1;
            bits ^= 1_u128 << (bin >> 9);
        }
        parity.push(bits);
        candidates.push(candidate);
    }

    let mut lists = HashMap::<_, Vec<usize>>::new();
    let mut seen = vec![usize::MAX; candidates.len()];
    let mut skipped = 0_u64;
    let mut visits = 0_usize;
    for (j, right) in candidates.iter().enumerate() {
        check_time()?;
        let kind = right.function.kind;
        let b = right.grams.len();
        let (keys, stored) = prefixes(&right.grams, &counts);
        for (offset, &key) in keys.iter().enumerate() {
            let Some(list) = lists.get(&(kind, key)) else {
                continue;
            };
            // Candidates enter lists in order of length.
            let start = list.partition_point(|&i| {
                let a = candidates[i].grams.len();
                200 * a < SIMILAR * (a + b)
            });
            // If this is the first common window, at least offset windows
            // of the longer body are missing from the shorter one.
            let end = list.partition_point(|&i| {
                let a = candidates[i].grams.len();
                SIMILAR * (a + b) <= 200 * (b - offset)
            });
            let possible = &list[start.min(end)..end];
            let take = possible.len().min(window_limit);
            skipped += (possible.len() - take) as u64;
            for &i in &possible[..take] {
                visits += 1;
                if visits.is_multiple_of(256) {
                    check_time()?;
                }
                if seen[i] == j {
                    continue;
                }
                seen[i] = j;
                let left = &candidates[i];
                // Each differing bit requires at least one unmatched window.
                // Collisions can hide differences but cannot invent them.
                let different = (parity[i] ^ parity[j]).count_ones() as usize;
                if 100 * different > (100 - SIMILAR) * (left.grams.len() + b) {
                    continue;
                }
                let score = similarity(&left.grams, &right.grams);
                if score >= SIMILAR {
                    emit(i, j, &left.function, &right.function, score)?;
                }
            }
        }
        for &key in &keys[..stored] {
            lists.entry((kind, key)).or_default().push(j);
        }
    }
    Ok(skipped)
}
