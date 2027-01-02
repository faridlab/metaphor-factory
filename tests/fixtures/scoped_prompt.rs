use super::context::Context;
use sha2::{Digest, Sha256};
use std::fmt::Write as _;

// Preserve the entire legacy prompt and snapshot except for the new runner line.
pub(crate) fn add(value: &mut Context, path: &str) {
    let line = format!(
        "Write scope: [\"{path}\"]. Create, change and delete files only inside this scope. Leave all other files unchanged, including documentation. If another file is needed, mention it in the report instead of editing it. A later step may narrow this scope.\n"
    );
    let start = value.prompt.find('\n').unwrap() + 1;
    value.prompt.insert_str(start, &line);
    *value.snapshot.layer_bytes.get_mut("role").unwrap() += line.len();
    value.snapshot.context_hash.clear();
    for byte in Sha256::digest(value.prompt.as_bytes()) {
        write!(value.snapshot.context_hash, "{byte:02x}").unwrap();
    }
}
