//! Compare lexical headers within a file. Keep source text out of receipts.
use super::{Kind, Token, closing, lex};
use std::collections::BTreeMap;

struct Header<'a> {
    name: &'a str,
    line: u32,
    signature: Vec<&'a str>,
}

fn headers(source: &str) -> Vec<Header<'_>> {
    let tokens = lex(Kind::Rust, source);
    let mut result = Vec::new();
    let mut scope = Vec::new();
    let mut levels = Vec::new();
    let mut start = 0;
    while let Some(offset) = header_end(&tokens[start..]) {
        let end = start + offset;
        let header = &tokens[start..end];
        let block = tokens[end].text == "{";
        start = end + 1;
        if let Some(index) = header.iter().position(|t| t.text == "pub")
            && let Some(item) = public_header(&header[index..], &scope)
        {
            result.push(item);
        }
        if block {
            if header.iter().any(|t| t.text == "fn") {
                start = closing(&tokens, end).saturating_add(1).min(tokens.len());
                continue;
            }
            levels.push(scope.len());
            if let Some(i) = header
                .iter()
                .position(|t| matches!(t.text, "impl" | "mod" | "struct" | "trait" | "enum"))
            {
                scope.extend(header[i..].iter().map(|t| t.text));
            }
        } else if tokens[end].text == "}" {
            scope.truncate(levels.pop().unwrap_or_default());
        }
    }
    result
}

// Array lengths and const arguments inside parameter types can contain
// punctuation that would otherwise end the header.
fn header_end(tokens: &[Token<'_>]) -> Option<usize> {
    let mut depth = 0_usize;
    for (index, token) in tokens.iter().enumerate() {
        match token.text {
            "(" | "[" => depth += 1,
            ")" | "]" => depth = depth.saturating_sub(1),
            "{" | "}" | ";" if depth == 0 => return Some(index),
            _ => {}
        }
    }
    None
}

fn public_header<'a>(tokens: &[Token<'a>], scope: &[&'a str]) -> Option<Header<'a>> {
    if tokens.get(1)?.text == "(" {
        return None;
    }
    let index = tokens
        .iter()
        .position(|t| {
            matches!(
                t.text,
                "fn" | "struct" | "type" | "mod" | "enum" | "trait" | "use" | "union" | "static"
            )
        })
        .or_else(|| tokens.iter().position(|t| t.text == "const"));
    let name = tokens.get(index.map_or(1, |i| i + 1))?.text;
    let mut signature = scope.to_vec();
    signature.extend(tokens.iter().map(|t| t.text));
    Some(Header {
        name,
        line: tokens[0].line,
        signature,
    })
}

pub(crate) fn changed_signatures<'a>(before: &'a str, after: &str) -> Vec<(&'a str, u32)> {
    let mut remaining = BTreeMap::new();
    for item in headers(after) {
        *remaining.entry(item.signature).or_insert(0_u32) += 1;
    }
    let mut changed = Vec::new();
    for item in headers(before) {
        let count = remaining.entry(item.signature).or_default();
        if *count == 0 {
            changed.push((item.name, item.line));
        } else {
            *count -= 1;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_bodies_comments_and_spacing_but_checks_types_and_visibility() {
        let old = "pub async fn read(\n n: u8,\n) -> u8 { n }";
        let new = "pub async fn read(n: /* width */ u8,) -> u8 { other(n) }";
        assert_eq!(changed_signatures(old, new), Vec::<(&str, u32)>::new());
        for changed in [
            "pub fn read(n:u8) -> u16 {0}",
            "pub(crate) fn read() {}",
            "",
        ] {
            assert_eq!(changed_signatures(old, changed), [("read", 1)]);
        }
        assert_eq!(
            changed_signatures("pub fn read(b: [u8; 8]) {}", "pub fn read(b: [u8; 16]) {}"),
            [("read", 1)]
        );
        assert_eq!(
            changed_signatures("fn local() { let s = \"pub fn example()\"; }", ""),
            Vec::<(&str, u32)>::new()
        );
    }

    #[test]
    fn scopes_methods_and_tracks_aliases_and_public_fields() {
        assert_eq!(
            changed_signatures("impl A { pub fn f() {} }", "impl B { pub fn f() {} }"),
            [("f", 1)]
        );
        assert_eq!(
            changed_signatures("pub type Id = u32;", "pub type Id = u64;"),
            [("Id", 1)]
        );
        assert_eq!(
            changed_signatures(
                "pub struct Row { pub id: u32 }",
                "pub struct Row { pub id: u64 }"
            ),
            [("id", 1)]
        );
    }
}
