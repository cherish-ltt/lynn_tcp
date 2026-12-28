//! Static architecture boundary tests enforcing DDD and Onion Architecture
//! dependency direction across `src/domain/` and `src/infrastructure/`.
//!
//! Rules enforced on non-test production code:
//! - `src/domain/routing/`, `src/domain/handler/`, `src/domain/state/`: 0 cross-layer references.
//! - `src/domain/**`: must not add any `crate::application` or `crate::infrastructure` dependency
//!   (existing debt is locked to exact per-file ceilings and may only decrease).
//! - `src/infrastructure/**`: must not add any `crate::application` dependency
//!   (existing debt is locked to exact per-file ceilings and may only decrease).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const DOMAIN_FORBIDDEN: &[&str] = &[
    "application",
    "infrastructure",
    "lynn_server",
    "lynn_client",
    "lynn_metrics",
    "lynn_tls",
    "lynn_kcp",
    "lynn_spate",
    "lynn_seaorm",
];

const INFRASTRUCTURE_FORBIDDEN: &[&str] = &["application", "lynn_server", "lynn_client"];

const DOMAIN_ZERO_TOLERANCE_DIRS: &[&str] = &[
    "src/domain/routing/",
    "src/domain/handler/",
    "src/domain/state/",
];

/// Locked per-file ceilings for legacy cross-layer references in `src/domain/`.
/// Counts may only decrease as technical debt is cleaned up; new files or increases fail CI.
const DOMAIN_LEGACY_ALLOWLIST: &[(&str, usize)] = &[
    ("src/domain/model/lynn_user.rs", 6),
    ("src/domain/model/session.rs", 2),
];

/// Locked per-file ceilings for legacy cross-layer references in `src/infrastructure/`.
/// Counts may only decrease as technical debt is cleaned up; new files or increases fail CI.
const INFRASTRUCTURE_LEGACY_ALLOWLIST: &[(&str, usize)] = &[
    ("src/infrastructure/kcp/listener.rs", 2),
    ("src/infrastructure/kcp/stream.rs", 1),
    ("src/infrastructure/spate/listener.rs", 1),
    ("src/infrastructure/tcp/listener.rs", 1),
    ("src/infrastructure/tcp/reactor.rs", 3),
    ("src/infrastructure/tcp/session_io.rs", 1),
    ("src/infrastructure/tcp/stream.rs", 2),
];

#[derive(Debug, Clone, PartialEq, Eq)]
enum TokenKind {
    Ident(String),
    ColonColon,
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Hash,
    Semi,
    Comma,
    Bang,
    Other,
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokenKind,
    line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Violation {
    file: String,
    line: usize,
    target: String,
}

struct Lexer<'a> {
    bytes: &'a [u8],
    pos: usize,
    line: usize,
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let ch = self.peek()?;
        self.pos += 1;
        if ch == b'\n' {
            self.line += 1;
        }
        Some(ch)
    }

    fn skip_line_comment(&mut self) {
        while let Some(ch) = self.bump() {
            if ch == b'\n' {
                break;
            }
        }
    }

    fn skip_block_comment(&mut self) {
        let mut depth = 1usize;
        while depth > 0 {
            match (self.peek(), self.peek_at(1)) {
                (Some(b'/'), Some(b'*')) => {
                    self.bump();
                    self.bump();
                    depth += 1;
                },
                (Some(b'*'), Some(b'/')) => {
                    self.bump();
                    self.bump();
                    depth -= 1;
                },
                (Some(_), _) => {
                    self.bump();
                },
                (None, _) => break,
            }
        }
    }

    fn skip_quoted(&mut self) {
        self.bump();
        while let Some(ch) = self.bump() {
            if ch == b'\\' {
                let _ = self.bump();
            } else if ch == b'"' {
                break;
            }
        }
    }

    fn try_skip_raw_string(&mut self, prefix_len: usize) -> bool {
        let mut idx = self.pos + prefix_len;
        let mut hashes = 0usize;
        while self.bytes.get(idx) == Some(&b'#') {
            hashes += 1;
            idx += 1;
        }
        if self.bytes.get(idx) != Some(&b'"') {
            return false;
        }
        self.pos = idx + 1;
        while let Some(ch) = self.bump() {
            if ch == b'"' && self.matches_hashes(hashes) {
                self.pos += hashes;
                return true;
            }
        }
        true
    }

    fn matches_hashes(&self, count: usize) -> bool {
        (0..count).all(|i| self.bytes.get(self.pos + i) == Some(&b'#'))
    }

    fn try_skip_char_literal(&mut self) -> bool {
        if self.peek() != Some(b'\'') {
            return false;
        }
        let Some(next) = self.peek_at(1) else {
            return false;
        };
        if next == b'\\' {
            self.bump();
            self.bump();
            while let Some(ch) = self.bump() {
                if ch == b'\'' {
                    return true;
                }
            }
            return true;
        }
        if self.peek_at(2) == Some(b'\'') {
            self.bump();
            self.bump();
            self.bump();
            return true;
        }
        false
    }

    fn lex_ident(&mut self) -> String {
        let start = self.pos;
        while let Some(ch) = self.peek() {
            if ch.is_ascii_alphanumeric() || ch == b'_' {
                self.pos += 1;
            } else {
                break;
            }
        }
        String::from_utf8_lossy(&self.bytes[start..self.pos]).into_owned()
    }

    fn try_skip_prefixed_literal(&mut self, ch: u8) -> bool {
        let next = self.peek_at(1);
        let third = self.peek_at(2);
        if ch == b'r' && matches!(next, Some(b'"' | b'#')) && self.try_skip_raw_string(1) {
            return true;
        }
        if matches!(ch, b'b' | b'c')
            && next == Some(b'r')
            && matches!(third, Some(b'"' | b'#'))
            && self.try_skip_raw_string(2)
        {
            return true;
        }
        if matches!(ch, b'b' | b'c') && next == Some(b'"') {
            self.bump();
            self.skip_quoted();
            return true;
        }
        if ch == b'b' && next == Some(b'\'') {
            self.bump();
            return self.try_skip_char_literal();
        }
        false
    }

    fn tokenize(&mut self) -> Vec<Token> {
        let mut tokens = Vec::new();
        while let Some(ch) = self.peek() {
            if ch.is_ascii_whitespace() {
                self.bump();
            } else if ch == b'/' && self.peek_at(1) == Some(b'/') {
                self.skip_line_comment();
            } else if ch == b'/' && self.peek_at(1) == Some(b'*') {
                self.bump();
                self.bump();
                self.skip_block_comment();
            } else if ch == b'"' {
                self.skip_quoted();
            } else if (ch == b'\'' && self.try_skip_char_literal())
                || self.try_skip_prefixed_literal(ch)
            {
                continue;
            } else {
                tokens.push(self.next_token(ch));
            }
        }
        tokens
    }

    fn next_token(&mut self, ch: u8) -> Token {
        let line = self.line;
        if ch.is_ascii_alphabetic() || ch == b'_' {
            return Token {
                kind: TokenKind::Ident(self.lex_ident()),
                line,
            };
        }
        if ch == b':' && self.peek_at(1) == Some(b':') {
            self.bump();
            self.bump();
            return Token {
                kind: TokenKind::ColonColon,
                line,
            };
        }
        self.bump();
        let kind = match ch {
            b'{' => TokenKind::LBrace,
            b'}' => TokenKind::RBrace,
            b'(' => TokenKind::LParen,
            b')' => TokenKind::RParen,
            b'[' => TokenKind::LBracket,
            b']' => TokenKind::RBracket,
            b'#' => TokenKind::Hash,
            b';' => TokenKind::Semi,
            b',' => TokenKind::Comma,
            b'!' => TokenKind::Bang,
            _ => TokenKind::Other,
        };
        Token { kind, line }
    }
}

fn find_matching_bracket(tokens: &[Token], open_idx: usize) -> usize {
    let mut depth = 0usize;
    for (idx, tok) in tokens.iter().enumerate().skip(open_idx) {
        match tok.kind {
            TokenKind::LBracket => depth += 1,
            TokenKind::RBracket => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return idx;
                }
            },
            _ => {},
        }
    }
    tokens.len().saturating_sub(1)
}

fn is_cfg_test_attribute(attr_tokens: &[Token]) -> bool {
    if !matches!(
        attr_tokens.first().map(|t| &t.kind),
        Some(TokenKind::Ident(name)) if name == "cfg"
    ) {
        return false;
    }
    let mut i = 1;
    let mut not_depth = 0usize;
    let mut paren_stack = Vec::new();
    while i < attr_tokens.len() {
        match &attr_tokens[i].kind {
            TokenKind::Ident(name)
                if name == "not"
                    && matches!(
                        attr_tokens.get(i + 1).map(|t| &t.kind),
                        Some(TokenKind::LParen)
                    ) =>
            {
                not_depth += 1;
                paren_stack.push(true);
                i += 2;
                continue;
            },
            TokenKind::LParen => {
                paren_stack.push(false);
            },
            TokenKind::RParen => {
                if paren_stack.pop() == Some(true) {
                    not_depth = not_depth.saturating_sub(1);
                }
            },
            TokenKind::Ident(name) if name == "test" && not_depth == 0 => {
                return true;
            },
            _ => {},
        }
        i += 1;
    }
    false
}

fn skip_outer_attributes(tokens: &[Token], mut idx: usize) -> usize {
    while idx + 1 < tokens.len()
        && tokens[idx].kind == TokenKind::Hash
        && tokens[idx + 1].kind == TokenKind::LBracket
    {
        idx = find_matching_bracket(tokens, idx + 1) + 1;
    }
    idx
}

fn skip_annotated_item(tokens: &[Token], start: usize) -> usize {
    let mut idx = skip_outer_attributes(tokens, start);
    let mut brace_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    while idx < tokens.len() {
        match tokens[idx].kind {
            TokenKind::LBrace => brace_depth += 1,
            TokenKind::RBrace => {
                brace_depth = brace_depth.saturating_sub(1);
                if brace_depth == 0 && paren_depth == 0 && bracket_depth == 0 {
                    return idx + 1;
                }
            },
            TokenKind::LParen => paren_depth += 1,
            TokenKind::RParen => paren_depth = paren_depth.saturating_sub(1),
            TokenKind::LBracket => bracket_depth += 1,
            TokenKind::RBracket => bracket_depth = bracket_depth.saturating_sub(1),
            TokenKind::Semi if brace_depth == 0 && paren_depth == 0 && bracket_depth == 0 => {
                return idx + 1;
            },
            _ => {},
        }
        idx += 1;
    }
    tokens.len()
}

fn strip_cfg_test_items(tokens: &[Token]) -> Vec<Token> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut idx = 0;
    while idx < tokens.len() {
        if tokens[idx].kind == TokenKind::Hash
            && idx + 1 < tokens.len()
            && tokens[idx + 1].kind == TokenKind::LBracket
        {
            let close = find_matching_bracket(tokens, idx + 1);
            if is_cfg_test_attribute(&tokens[idx + 2..close]) {
                idx = skip_annotated_item(tokens, close + 1);
                continue;
            }
        }
        out.push(tokens[idx].clone());
        idx += 1;
    }
    out
}

fn scan_crate_brace_group(
    tokens: &[Token],
    open_brace: usize,
    file: &str,
    forbidden: &[&str],
    violations: &mut Vec<Violation>,
) -> usize {
    let mut idx = open_brace + 1;
    let mut depth = 1usize;
    let mut expect_root_segment = true;
    while idx < tokens.len() && depth > 0 {
        match &tokens[idx].kind {
            TokenKind::LBrace => {
                depth += 1;
                expect_root_segment = false;
            },
            TokenKind::RBrace => depth -= 1,
            TokenKind::Comma if depth == 1 => expect_root_segment = true,
            TokenKind::Ident(seg) if depth == 1 && expect_root_segment => {
                if forbidden.contains(&seg.as_str()) {
                    violations.push(Violation {
                        file: file.to_string(),
                        line: tokens[idx].line,
                        target: format!("crate::{seg}"),
                    });
                }
                expect_root_segment = false;
            },
            _ if depth == 1 => expect_root_segment = false,
            _ => {},
        }
        idx += 1;
    }
    idx
}

fn scan_source(file: &str, src: &str, forbidden: &[&str]) -> Vec<Violation> {
    let raw_tokens = Lexer::new(src).tokenize();
    let tokens = strip_cfg_test_items(&raw_tokens);
    let mut violations = Vec::new();
    let mut idx = 0;
    while idx + 2 < tokens.len() {
        let is_crate = matches!(&tokens[idx].kind, TokenKind::Ident(s) if s == "crate");
        if is_crate && tokens[idx + 1].kind == TokenKind::ColonColon {
            match &tokens[idx + 2].kind {
                TokenKind::Ident(seg) => {
                    if forbidden.contains(&seg.as_str()) {
                        violations.push(Violation {
                            file: file.to_string(),
                            line: tokens[idx + 2].line,
                            target: format!("crate::{seg}"),
                        });
                    }
                    idx += 3;
                    continue;
                },
                TokenKind::LBrace => {
                    idx =
                        scan_crate_brace_group(&tokens, idx + 2, file, forbidden, &mut violations);
                    continue;
                },
                _ => {},
            }
        }
        idx += 1;
    }
    violations
}

fn collect_production_rs_files(dir: &Path, root: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_production_rs_files(&path, root, out);
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.ends_with(".rs") || name == "tests.rs" || name.ends_with("_tests.rs") {
            continue;
        }
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        out.push((rel, path));
    }
}

fn scan_layer(subdir: &str, forbidden: &[&str]) -> BTreeMap<String, Vec<Violation>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    collect_production_rs_files(&root.join(subdir), root, &mut files);
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut by_file = BTreeMap::new();
    let mut read_errors = Vec::new();
    for (rel, path) in files {
        match fs::read_to_string(&path) {
            Ok(src) => {
                let found = scan_source(&rel, &src, forbidden);
                if !found.is_empty() {
                    by_file.insert(rel, found);
                }
            },
            Err(err) => read_errors.push(format!("{rel}: {err}")),
        }
    }
    assert!(
        read_errors.is_empty(),
        "failed to read source files in {subdir}:\n{}",
        read_errors.join("\n")
    );
    by_file
}

fn assert_allowlist(
    layer_name: &str,
    found: &BTreeMap<String, Vec<Violation>>,
    allowlist: &[(&str, usize)],
) {
    let allowed: BTreeMap<&str, usize> = allowlist.iter().copied().collect();
    let mut failures = Vec::new();
    for (file, violations) in found {
        let max_allowed = allowed.get(file.as_str()).copied().unwrap_or(0);
        if violations.len() > max_allowed {
            let details: Vec<String> = violations
                .iter()
                .map(|v| format!("  {}:{} -> {}", v.file, v.line, v.target))
                .collect();
            failures.push(format!(
                "{file}: found {} cross-layer reference(s), max allowed is {max_allowed}\n{}",
                violations.len(),
                details.join("\n")
            ));
        }
    }
    for (&file, &max_allowed) in &allowed {
        let actual = found.get(file).map_or(0, Vec::len);
        if actual < max_allowed {
            eprintln!(
                "note: {file} now has {actual} cross-layer reference(s) (ceiling {max_allowed}); consider tightening {layer_name} allowlist"
            );
        }
    }
    assert!(
        failures.is_empty(),
        "{layer_name} architecture boundary violations detected:\n{}",
        failures.join("\n")
    );
}

#[test]
fn domain_pure_submodules_have_zero_cross_layer_dependencies() {
    let found = scan_layer("src/domain", DOMAIN_FORBIDDEN);
    let mut failures = Vec::new();
    for (file, violations) in &found {
        if DOMAIN_ZERO_TOLERANCE_DIRS
            .iter()
            .any(|prefix| file.starts_with(prefix))
        {
            for v in violations {
                failures.push(format!("{}:{} -> {}", v.file, v.line, v.target));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "Pure domain submodules (routing/handler/state) must have 0 cross-layer references:\n{}",
        failures.join("\n")
    );
}

#[test]
fn domain_production_code_respects_legacy_allowlist() {
    let found = scan_layer("src/domain", DOMAIN_FORBIDDEN);
    assert_allowlist("domain", &found, DOMAIN_LEGACY_ALLOWLIST);
}

#[test]
fn infrastructure_production_code_respects_legacy_allowlist() {
    let found = scan_layer("src/infrastructure", INFRASTRUCTURE_FORBIDDEN);
    assert_allowlist("infrastructure", &found, INFRASTRUCTURE_LEGACY_ALLOWLIST);
}

#[test]
fn scanner_handles_grouped_imports_comments_strings_and_cfg_test() {
    let sample = r###"
// crate::application::comment_ignored
/* nested /* crate::infrastructure::block_ignored */ crate::application::still_ignored */
const DOC: &str = "crate::application::string_ignored";
const RAW: &str = r#"crate::infrastructure::raw_ignored"#;

#[cfg(test)]
use crate::application::test_only_import;

#[cfg(all(test, feature = "server"))]
mod tests {
    use crate::infrastructure::test_mod_ignored;
    fn helper() {
        let _ = crate::application::also_ignored();
    }
}

#[cfg(not(test))]
use crate::lynn_server::prod_only_reexport;

use crate::{
    Result,
    application::server::{a, b},
    domain::model::foo,
    infrastructure::metrics::METRICS,
};

fn prod<'a>(x: &'a str) -> char {
    let _ = 'a';
    let _ = crate::application::inline_call();
    x.chars().next().unwrap_or('\'')
}
"###;

    let domain_hits = scan_source("sample.rs", sample, DOMAIN_FORBIDDEN);
    let domain_targets: Vec<&str> = domain_hits.iter().map(|v| v.target.as_str()).collect();
    assert_eq!(
        domain_targets,
        vec![
            "crate::lynn_server",
            "crate::application",
            "crate::infrastructure",
            "crate::application",
        ]
    );

    let infra_hits = scan_source("sample.rs", sample, INFRASTRUCTURE_FORBIDDEN);
    let infra_targets: Vec<&str> = infra_hits.iter().map(|v| v.target.as_str()).collect();
    assert_eq!(
        infra_targets,
        vec![
            "crate::lynn_server",
            "crate::application",
            "crate::application",
        ]
    );
}
