//! A single lexical pass for definition hints and normalized function bodies.
//! Keep punctuation and control flow. Never put source text in a finding.

use super::Kind;

#[path = "public.rs"]
mod public;
pub(crate) use public::changed_signatures;

pub(super) struct Definition<'a> {
    pub name: &'a str,
    pub line: u32,
    pub end: u32,
    pub body: Option<Vec<u8>>,
}

#[derive(Clone, Copy)]
struct Token<'a> {
    text: &'a str,
    line: u32,
}

fn word(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '_' | '$')
}

fn quoted(text: &str, quote: char, complete: &mut bool) -> usize {
    let mut chars = text.char_indices().skip(1);
    while let Some((i, ch)) = chars.next() {
        if ch == quote {
            return i + 1;
        }
        if ch == '\\' {
            chars.next();
        }
    }
    *complete = false;
    text.len()
}

fn rust_literal(text: &str, complete: &mut bool) -> Option<usize> {
    let rest = text.strip_prefix('b').unwrap_or(text);
    let prefix = text.len() - rest.len();
    if let Some(raw) = rest.strip_prefix('r') {
        let count = raw.bytes().take_while(|&b| b == b'#').count();
        let body = raw[count..].strip_prefix('"')?;
        let end = format!("\"{}", &raw[..count]);
        let Some(index) = body.find(&end) else {
            *complete = false;
            return Some(text.len());
        };
        return Some(text.len() - body.len() + index + end.len());
    }
    if rest.starts_with('"') {
        return Some(prefix + quoted(rest, '"', complete));
    }
    let content = rest.strip_prefix('\'')?;
    // A lifetime has no closing quote.
    if content.starts_with('\\')
        || content
            .get(content.chars().next()?.len_utf8()..)?
            .starts_with('\'')
    {
        return Some(prefix + quoted(rest, '\'', complete));
    }
    None
}

fn lex(kind: Kind, text: &str) -> Vec<Token<'_>> {
    tokenize(kind, text).0
}

// Definition hints can use partial input. A repair needs an unambiguous comparison.
pub(super) fn code(kind: Kind, text: &str) -> Option<Vec<&str>> {
    let (tokens, complete) = tokenize(kind, text);
    complete.then(|| tokens.into_iter().map(|token| token.text).collect())
}

fn tokenize(kind: Kind, mut text: &str) -> (Vec<Token<'_>>, bool) {
    let mut complete = true;
    let mut tokens = Vec::new();
    let mut line = 1;
    while let Some(ch) = text.chars().next() {
        let mut skip = true;
        let len = if ch.is_whitespace() {
            text.find(|c: char| !c.is_whitespace())
                .unwrap_or(text.len())
        } else if text.starts_with("//")
            || (kind == Kind::Php && ch == '#' && !text.starts_with("#["))
        {
            text.find('\n').unwrap_or(text.len())
        } else if let Some(rest) = text.strip_prefix("/*") {
            if let Some(end) = rest.find("*/") {
                if kind == Kind::Rust && rest[..end].contains("/*") {
                    complete = false;
                }
                end + 4
            } else {
                complete = false;
                text.len()
            }
        } else {
            skip = false;
            if kind == Kind::Rust
                && let Some(len) = rust_literal(text, &mut complete)
            {
                len
            } else if kind != Kind::Rust && matches!(ch, '"' | '\'' | '`') {
                quoted(text, ch, &mut complete)
            } else if kind == Kind::Rust
                && let Some(raw) = text.strip_prefix("r#")
                && raw.starts_with(word)
            {
                2 + raw.find(|c| !word(c)).unwrap_or(raw.len())
            } else if word(ch) {
                let end = text.find(|c| !word(c)).unwrap_or(text.len());
                if ch.is_ascii_digit()
                    && let Some(decimal) = text[end..].strip_prefix('.')
                    && decimal.starts_with(|c: char| c.is_ascii_digit())
                {
                    end + 1 + decimal.find(|c| !word(c)).unwrap_or(decimal.len())
                } else {
                    end
                }
            } else {
                ch.len_utf8()
            }
        };
        let (part, rest) = text.split_at(len);
        if skip && kind == Kind::Php && part.contains("@test") {
            // Only a doc comment can declare a PHPUnit test.
            complete &= part.starts_with("/**");
            tokens.push(Token {
                text: "@test",
                line,
            });
        } else if !skip {
            tokens.push(Token { text: part, line });
        }
        line += u32::try_from(part.matches('\n').count()).unwrap_or_default();
        text = rest;
    }
    (tokens, complete)
}

fn normalized(kind: Kind, text: &str) -> u8 {
    const COMMON: &[&str] = &[
        "as", "async", "await", "break", "const", "continue", "else", "enum", "for", "if", "in",
        "let", "return", "static", "type", "while", "yield",
    ];
    const RUST: &[&str] = &[
        "extern", "fn", "impl", "loop", "match", "mod", "move", "mut", "pub", "ref", "struct",
        "trait", "unsafe", "use", "where", "dyn",
    ];
    const SCRIPT: &[&str] = &[
        "switch",
        "case",
        "default",
        "do",
        "function",
        "try",
        "catch",
        "throw",
        "finally",
        "new",
        "foreach",
        "var",
        "class",
        "instanceof",
        "typeof",
    ];
    if text.contains(['"', '`'])
        || (text.len() > 1 && text.ends_with('\''))
        || text.starts_with(char::is_numeric)
        || matches!(text, "true" | "false")
        || (kind != Kind::Rust && text == "null")
    {
        return 1;
    }
    if !text.starts_with(word) {
        return text.as_bytes()[0];
    }
    let keywords = if kind == Kind::Rust { RUST } else { SCRIPT };
    COMMON
        .iter()
        .chain(keywords)
        .position(|&s| s == text)
        .map_or(0, |i| 128 + u8::try_from(i).unwrap())
}

fn closing(tokens: &[Token<'_>], start: usize) -> usize {
    let mut depth = 0;
    for (i, token) in tokens.iter().enumerate().skip(start) {
        match token.text {
            "{" => depth += 1,
            "}" => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
    }
    tokens.len()
}

fn excluded(kind: Kind, header: &[Token<'_>]) -> bool {
    let has = |text: &str| header.iter().any(|token| token.text == text);
    match kind {
        Kind::Rust => (has("impl") && has("for")) || has("trait") || (has("#") && has("test")),
        Kind::TypeScript => header.windows(2).any(|pair| {
            matches!(pair[0].text, "it" | "test" | "describe") && matches!(pair[1].text, "(" | ".")
        }),
        Kind::Php => has("@test") || (has("Test") && has("#")),
        _ => false,
    }
}

fn function_pair(kind: Kind, pair: &[Token<'_>]) -> bool {
    pair[0].text == super::function_keyword(kind) && pair[1].text.starts_with(word)
}

pub(super) fn function_name(kind: Kind, declaration: &str) -> Option<&str> {
    lex(kind, declaration)
        .windows(2)
        .find(|pair| function_pair(kind, pair))
        .map(|pair| pair[1].text)
}

fn declaration<'a>(kind: Kind, header: &[Token<'a>]) -> Option<(&'a str, u32, bool)> {
    for (i, pair) in header.windows(2).enumerate() {
        let (keyword, name) = (pair[0], pair[1].text);
        if !name.starts_with(word) {
            continue;
        }
        let function = function_pair(kind, pair);
        let arrow = kind == Kind::TypeScript
            && matches!(keyword.text, "const" | "let" | "var")
            && header[i..]
                .windows(2)
                .any(|p| p[0].text == "=" && p[1].text == ">");
        if function
            || arrow
            || matches!(
                keyword.text,
                "struct" | "enum" | "trait" | "type" | "class" | "interface"
            )
        {
            if kind == Kind::Php && name.starts_with("test") {
                return None;
            }
            return Some((name, keyword.line, function || arrow));
        }
    }
    None
}

pub(super) fn definitions(kind: Kind, text: &str, bodies: bool) -> Vec<Definition<'_>> {
    let tokens = lex(kind, text);
    let mut result = Vec::new();
    let mut start = 0;
    while let Some(offset) = tokens[start..]
        .iter()
        .position(|t| matches!(t.text, "{" | "}" | ";"))
    {
        let end = start + offset;
        let header = &tokens[start..end];
        let block = tokens[end].text == "{";
        start = end + 1;
        let skip = excluded(kind, header);
        let definition = declaration(kind, header);
        let function = definition.is_some_and(|(_, _, f)| f);
        let mut body = None;
        if block && (skip || function) {
            let close = closing(&tokens, end);
            if close == tokens.len() {
                break;
            }
            if bodies && function && !skip {
                body = Some(
                    tokens[start..close]
                        .iter()
                        .map(|token| normalized(kind, token.text))
                        .collect(),
                );
            }
            start = close + 1;
        }
        if let Some((name, line, _)) = definition
            && (!function || (block && !skip))
        {
            result.push(Definition {
                name,
                line,
                end: tokens[start - 1].line,
                body,
            });
        }
    }
    result
}

// Only leading static imports. Stop before arbitrary expressions, where a
// regular expression or template can make lexical matches ambiguous.
pub(crate) fn imports(text: &str) -> Vec<&str> {
    let tokens = lex(Kind::TypeScript, text);
    let mut rest = tokens.as_slice();
    let mut paths = Vec::new();
    while let Some((keyword, tail)) = rest.split_first() {
        if keyword.text != "import" {
            break;
        }
        let Some(first) = tail.first() else { break };
        let literal = if first.text.starts_with(['\'', '"']) {
            0
        } else {
            let Some(index) = tail
                .iter()
                .position(|t| matches!(t.text, "from" | ";" | "(" | "=" | "import"))
            else {
                break;
            };
            if tail[index].text != "from" {
                break;
            }
            index + 1
        };
        let Some(token) = tail.get(literal) else {
            break;
        };
        let raw = token.text;
        if raw.len() < 2
            || !raw.starts_with(['\'', '"'])
            || raw.as_bytes().first() != raw.as_bytes().last()
        {
            break;
        }
        let path = &raw[1..raw.len() - 1];
        if !tail[..literal].iter().any(|token| token.text == "type")
            && !path.contains(['\\', '\n', '\r'])
            && (path.starts_with("./") || path.starts_with("../"))
        {
            paths.push(path);
        }
        rest = &tail[literal + 1..];
        if rest.first().is_some_and(|t| t.text == ";") {
            rest = &rest[1..];
        }
    }
    paths
}
