use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::OnceLock;

use dm::Token;
use dm::lexer::{Punctuation, Token};
use dreammaker as dm;
use schemars::JsonSchema;
use serde::Serialize;
use xxhash_rust::xxh3::xxh3_64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedRef {
    pub symbol: String,
    pub kind: &'static str,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub struct SpanToken {
    pub token: Token,
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line: usize,
}

pub struct LexedSource {
    source: String,
    line_starts: Vec<usize>,
    tokens: Vec<SpanToken>,
}

impl LexedSource {
    pub fn new(source: String) -> Self {
        let line_starts = build_line_starts(&source);
        let tokens = lex_tokens_with_starts(&source, &line_starts);
        Self {
            source,
            line_starts,
            tokens,
        }
    }
}

fn build_line_starts(source: &str) -> Vec<usize> {
    let bytes = source.as_bytes();
    let mut starts = vec![if bytes.starts_with(b"\xEF\xBB\xBF") {
        3
    } else {
        0
    }];
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            starts.push(i + 1);
        }
    }
    starts
}

fn loc_to_byte(line_starts: &[usize], len: usize, loc: dm::Location) -> usize {
    let line_idx = (loc.line as usize).saturating_sub(1);
    let col_idx = (loc.column as usize).saturating_sub(1);
    line_starts
        .get(line_idx)
        .map(|&ls| ls.saturating_add(col_idx).min(len))
        .unwrap_or(len)
}

/// Tokenize raw (unpreprocessed) DM source using `dreammaker::lexer::Lexer`,
/// preserving exact byte spans and 1-based line ranges.
pub fn lex_tokens(source: &str) -> Vec<SpanToken> {
    if source.is_empty() {
        return Vec::new();
    }
    let line_starts = build_line_starts(source);
    lex_tokens_with_starts(source, &line_starts)
}

fn lex_tokens_with_starts(source: &str, line_starts: &[usize]) -> Vec<SpanToken> {
    if source.is_empty() {
        return Vec::new();
    }
    let len = source.len();
    let mut ctx = dm::Context::default();
    ctx.set_print_severity(None);

    let lexer = dm::lexer::Lexer::new(&ctx, dm::FileId::UNKNOWN, source.as_bytes());
    let mut out = Vec::new();
    for lt in lexer {
        if matches!(lt.token, Token::DocComment(_)) {
            continue;
        }
        let start_byte = loc_to_byte(line_starts, len, lt.start);
        if start_byte >= len {
            // Skip synthetic trailing newline emitted by dreammaker::Lexer at EOF.
            continue;
        }
        let end_byte = loc_to_byte(line_starts, len, lt.end).max(start_byte);
        let start_line = (lt.start.line as usize).max(1);
        out.push(SpanToken {
            token: lt.token,
            start_byte,
            end_byte,
            start_line,
        });
    }
    out
}

const DM_KEYWORDS: &[&str] = &[
    "if", "else", "for", "while", "do", "switch", "return", "throw", "try", "catch", "spawn",
    "del", "new", "in", "to", "as", "var", "proc", "verb", "world", "usr", "src", "args", "global",
    "null",
];

pub fn is_dm_keyword(ident: &str) -> bool {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| DM_KEYWORDS.iter().copied().collect())
        .contains(ident)
}

#[inline]
fn is_all_caps_macro(ident: &str) -> bool {
    let bytes = ident.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_uppercase()
        && bytes
            .iter()
            .all(|&b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

#[inline]
fn is_member_or_path_prefixed(bytes: &[u8], i: usize) -> bool {
    if i == 0 {
        return false;
    }
    matches!(bytes[i - 1], b'.' | b':' | b'/')
}

#[inline]
fn is_ws_token(tok: &Token) -> bool {
    matches!(tok, Token![' '] | Token!['\t'] | Token!['\n'])
}

/// Append an inter-token gap to `out`, stripping `//` line comments and nested `/* ... */`
/// block comments while tracking per-line state so comment-only lines are dropped cleanly.
fn append_gap_without_comments(
    gap: &str,
    out: &mut String,
    line_out_start: &mut usize,
    line_had_code: &mut bool,
    line_had_comment: &mut bool,
) {
    let bytes = gap.as_bytes();
    let mut i = 0usize;
    let mut block_depth = 0usize;

    while i < bytes.len() {
        if block_depth > 0 {
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                block_depth += 1;
                i += 2;
            } else if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                block_depth -= 1;
                i += 2;
            } else if bytes[i] == b'\n' {
                if !*line_had_code && *line_had_comment {
                    out.truncate(*line_out_start);
                } else {
                    out.push('\n');
                }
                *line_out_start = out.len();
                *line_had_code = false;
                *line_had_comment = true;
                i += 1;
            } else {
                i += 1;
            }
            continue;
        }

        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            *line_had_comment = true;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            *line_had_comment = true;
            block_depth = 1;
            i += 2;
            continue;
        }
        if bytes[i] == b'\n' {
            if !*line_had_code && *line_had_comment {
                out.truncate(*line_out_start);
            } else {
                out.push('\n');
            }
            *line_out_start = out.len();
            *line_had_code = false;
            *line_had_comment = false;
            i += 1;
            continue;
        }
        if !bytes[i].is_ascii_whitespace() {
            *line_had_code = true;
        }
        let ch = gap[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
}

/// Strip `//` and `/* ... */` (including nested and doc) comments from a code slice
/// while preserving all DM string forms and interpolations.
pub fn strip_comments(code: &str) -> String {
    let tokens = lex_tokens(code);
    let mut out = String::with_capacity(code.len());
    let mut prev_end = 0usize;
    let mut line_out_start = 0usize;
    let mut line_had_code = false;
    let mut line_had_comment = false;

    for st in &tokens {
        if st.start_byte > prev_end {
            append_gap_without_comments(
                &code[prev_end..st.start_byte],
                &mut out,
                &mut line_out_start,
                &mut line_had_code,
                &mut line_had_comment,
            );
        }
        let text = &code[st.start_byte..st.end_byte];
        match &st.token {
            Token!['\n'] => {
                if !line_had_code && line_had_comment {
                    out.truncate(line_out_start);
                } else {
                    out.push('\n');
                }
                line_out_start = out.len();
                line_had_code = false;
                line_had_comment = false;
            }
            Token![' '] | Token!['\t'] => {
                out.push_str(text);
            }
            _ => {
                out.push_str(text);
                line_had_code = true;
                if text.contains('\n') {
                    line_out_start = out.len();
                    line_had_comment = false;
                }
            }
        }
        prev_end = st.end_byte;
    }

    if prev_end < code.len() {
        append_gap_without_comments(
            &code[prev_end..],
            &mut out,
            &mut line_out_start,
            &mut line_had_code,
            &mut line_had_comment,
        );
    }

    // Remove lines that became whitespace-only after comment removal, and collapse blank lines.
    let mut cleaned_lines: Vec<&str> = Vec::new();
    let mut prev_blank = false;
    for line in out.lines() {
        let trimmed_end = line.trim_end();
        if trimmed_end.is_empty() {
            if !prev_blank && !cleaned_lines.is_empty() {
                cleaned_lines.push("");
                prev_blank = true;
            }
        } else {
            cleaned_lines.push(trimmed_end);
            prev_blank = false;
        }
    }
    while cleaned_lines.last().is_some_and(|l| l.is_empty()) {
        cleaned_lines.pop();
    }
    cleaned_lines.join("\n")
}

fn split_top_level_args(inner: &str) -> Vec<&str> {
    let tokens = lex_tokens(inner);
    let mut args = Vec::new();
    let mut start = 0usize;
    let mut depth = 0i32;

    for st in &tokens {
        match st.token {
            Token!['('] | Token!['['] | Token!['{'] | Token::Punct(Punctuation::SafeLBracket) => {
                depth += 1;
            }
            Token![')'] | Token![']'] | Token!['}'] => {
                depth = (depth - 1).max(0);
            }
            Token![,] if depth == 0 => {
                args.push(inner[start..st.start_byte].trim());
                start = st.end_byte;
            }
            _ => {}
        }
    }
    let tail = inner[start..].trim();
    if !tail.is_empty() || !args.is_empty() {
        args.push(tail);
    }
    args
}

fn find_matching_paren_tok(tokens: &[SpanToken], open_idx: usize) -> Option<usize> {
    let mut depth = 1i32;
    let mut k = open_idx + 1;
    while k < tokens.len() && depth > 0 {
        match tokens[k].token {
            Token!['('] => depth += 1,
            Token![')'] => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return Some(k);
        }
        k += 1;
    }
    None
}

/// Fold macro invocations such as `LANG("datum.abc123", null)` -> `LANG(...)`,
/// `LANG("datum.abc123", "Some text")` -> `LANG("Some text")`, or `ASSERT(a == b, "bad")` -> `ASSERT(...)`.
/// Recursively folds nested target macros inside kept arguments and inside string interpolations.
pub fn fold_macro_calls(code: &str, fold_macros: &[String]) -> String {
    if fold_macros.is_empty() {
        return code.to_owned();
    }
    let targets: HashSet<&str> = fold_macros.iter().map(String::as_str).collect();
    fold_macro_calls_with_set(code, &targets)
}

fn fold_macro_calls_with_set(code: &str, targets: &HashSet<&str>) -> String {
    let tokens = lex_tokens(code);
    let mut out = String::with_capacity(code.len());
    let mut cursor = 0usize;
    let mut idx = 0usize;

    while idx < tokens.len() {
        let st = &tokens[idx];
        if let Token::Ident(name, _) = &st.token
            && targets.contains(name.as_str())
            && let Some(open_tok) = tokens.get(idx + 1)
            && matches!(open_tok.token, Token!['('])
            && open_tok.start_byte == st.end_byte
            && let Some(close_idx) = find_matching_paren_tok(&tokens, idx + 1)
        {
            let close_tok = &tokens[close_idx];
            out.push_str(&code[cursor..st.start_byte]);
            let inner = &code[open_tok.end_byte..close_tok.start_byte];
            let args = split_top_level_args(inner);
            if args.len() >= 2 && args[0].starts_with('"') {
                if args[1] == "null" && args.len() == 2 {
                    out.push_str(name.as_str());
                    out.push_str("(...)");
                } else {
                    out.push_str(name.as_str());
                    out.push('(');
                    let folded_tail: Vec<String> = args[1..]
                        .iter()
                        .map(|a| fold_macro_calls_with_set(a, targets))
                        .collect();
                    out.push_str(&folded_tail.join(", "));
                    out.push(')');
                }
            } else {
                out.push_str(name.as_str());
                out.push_str("(...)");
            }
            cursor = close_tok.end_byte;
            idx = close_idx + 1;
            continue;
        }
        idx += 1;
    }

    out.push_str(&code[cursor..]);
    out
}

/// Expand a single-line slice range (`start_line == end_line`) when the starting line opens
/// unclosed parentheses (e.g. a multi-line `GLOBAL_LIST_INIT(...)` macro invocation whose
/// DreamMaker proc location only records the opening line).
pub fn expand_unclosed_call_end_line<S: AsRef<str>>(
    lines: &[S],
    start_line_1based: usize,
    end_line_1based: usize,
) -> usize {
    if lines.is_empty()
        || start_line_1based == 0
        || start_line_1based > lines.len()
        || end_line_1based != start_line_1based
    {
        return end_line_1based;
    }
    let first_line = lines[start_line_1based - 1].as_ref();
    if !first_line.contains('(') {
        return end_line_1based;
    }
    let first_tokens = lex_tokens(first_line);
    let mut depth = 0i32;
    let mut saw_open = false;
    for st in &first_tokens {
        match st.token {
            Token!['('] => {
                depth += 1;
                saw_open = true;
            }
            Token![')'] => {
                depth = (depth - 1).max(0);
            }
            _ => {}
        }
    }
    if !saw_open || depth <= 0 {
        return end_line_1based;
    }

    const MAX_SCAN_LINES: usize = 500;
    let start_idx = start_line_1based - 1;
    let scan_end = (start_idx + MAX_SCAN_LINES).min(lines.len());
    let chunk = lines[start_idx..scan_end]
        .iter()
        .map(AsRef::as_ref)
        .collect::<Vec<_>>()
        .join("\n");
    let tokens = lex_tokens(&chunk);
    let mut depth = 0i32;
    let mut opened = false;
    for st in &tokens {
        match st.token {
            Token!['('] => {
                depth += 1;
                opened = true;
            }
            Token![')'] if opened => {
                depth -= 1;
                if depth == 0 {
                    return start_line_1based + st.start_line - 1;
                }
            }
            _ => {}
        }
    }
    end_line_1based
}

pub fn slice_proc_code<S: AsRef<str>>(
    lines: &[S],
    start_line_1based: usize,
    end_line_1based: usize,
    keep_comments: bool,
    no_fold: bool,
    fold_macros: &[String],
) -> String {
    if lines.is_empty()
        || start_line_1based == 0
        || start_line_1based > lines.len()
        || end_line_1based < start_line_1based
    {
        return String::new();
    }
    let s = start_line_1based - 1;
    let e = end_line_1based.min(lines.len());
    let mut out = lines[s..e]
        .iter()
        .map(AsRef::as_ref)
        .collect::<Vec<_>>()
        .join("\n");
    if !keep_comments {
        out = strip_comments(&out);
    }
    if !no_fold {
        out = fold_macro_calls(&out, fold_macros);
    }
    out
}

/// Return the 1-based line of the last non-whitespace token at or after `start_line_1based`.
/// Used only as a fallback when `dreammaker::objtree::ProcValue::body_range.end` crosses out of
/// the proc's file (e.g. a proc ending at EOF of an `#include`d `.dm` file).
pub fn last_code_line_in_lex(lex: &LexedSource, start_line_1based: usize) -> Option<usize> {
    lex.tokens
        .iter()
        .rev()
        .find(|t| t.start_line >= start_line_1based && !is_ws_token(&t.token))
        .map(|t| t.start_line)
}

/// Extract macro references inside the argument list of a functional macro invocation at `loc`.
/// Needed because `dreammaker::Preprocessor::annotate_macro` returns early while `in_expansion()`
/// is true, which skips macros passed as arguments to outer macro calls (e.g.
/// `SEND_SIGNAL(owner, COMSIG_FOO)` or `RegisterSignal(owner, COMSIG_FOO, PROC_REF(bar))`).
pub fn extract_macro_arg_refs_in_lex(
    lex: &LexedSource,
    loc: dm::Location,
    known_macros: &HashMap<String, bool>,
) -> Vec<ExtractedRef> {
    let target_byte = loc_to_byte(&lex.line_starts, lex.source.len(), loc);
    let idx = lex.tokens.partition_point(|t| t.start_byte < target_byte);
    let Some(ident_tok) = lex.tokens.get(idx) else {
        return Vec::new();
    };
    if ident_tok.start_byte != target_byte || !matches!(ident_tok.token, Token::Ident(..)) {
        return Vec::new();
    }
    let Some(open_tok) = lex.tokens.get(idx + 1) else {
        return Vec::new();
    };
    if !matches!(open_tok.token, Token!['(']) || open_tok.start_byte != ident_tok.end_byte {
        return Vec::new();
    }
    let Some(close_idx) = find_matching_paren_tok(&lex.tokens, idx + 1) else {
        return Vec::new();
    };

    let bytes = lex.source.as_bytes();
    let mut out = Vec::new();
    for st in &lex.tokens[idx + 2..close_idx] {
        if let Token::Ident(ident, _) = &st.token {
            let ident_str = ident.as_str();
            let followed_by_paren = bytes.get(st.end_byte) == Some(&b'(');
            let prefixed = is_member_or_path_prefixed(bytes, st.start_byte);
            if !prefixed
                && known_macros
                    .get(ident_str)
                    .is_some_and(|&is_fn| is_fn == followed_by_paren)
            {
                out.push(ExtractedRef {
                    symbol: ident_str.to_owned(),
                    kind: "macro",
                    line: st.start_line,
                });
            }
        }
    }
    out
}

/// Extract candidate macro identifiers from a code slice, skipping comments and string literals
/// (while descending into `[...]` string interpolations). Returns deduplicated `(ident, followed_by_paren)`.
pub fn extract_candidate_macro_idents(code: &str) -> Vec<(String, bool)> {
    let tokens = lex_tokens(code);
    let bytes = code.as_bytes();
    let mut found = Vec::new();
    let mut seen = HashSet::new();

    for st in &tokens {
        if let Token::Ident(ident, _) = &st.token {
            let ident_str = ident.as_str();
            let followed_by_paren = bytes.get(st.end_byte) == Some(&b'(');
            if !is_member_or_path_prefixed(bytes, st.start_byte)
                && ident_str.len() >= 2
                && (is_all_caps_macro(ident_str)
                    || (!is_dm_keyword(ident_str)
                        && (followed_by_paren || ident_str.contains('_'))))
            {
                let key = (ident_str.to_owned(), followed_by_paren);
                if seen.insert(key.clone()) {
                    found.push(key);
                }
            }
        }
    }

    found
}

/// Extract candidate `IDENT.member` field accesses from DM code or macro bodies,
/// skipping comments, strings, raw strings, path/member-prefixed bases, and
/// method calls (`IDENT.member(...)`).
pub fn extract_candidate_dotted_vars(code: &str) -> Vec<(String, String)> {
    let tokens: Vec<SpanToken> = lex_tokens(code)
        .into_iter()
        .filter(|st| !is_ws_token(&st.token))
        .collect();
    let bytes = code.as_bytes();
    let mut found = Vec::new();
    let mut seen = HashSet::new();

    for w in tokens.windows(3) {
        let (Token::Ident(base, _), Token![.], Token::Ident(member, _)) =
            (&w[0].token, &w[1].token, &w[2].token)
        else {
            continue;
        };
        if is_member_or_path_prefixed(bytes, w[0].start_byte)
            || is_dm_keyword(base.as_str())
            || bytes.get(w[2].end_byte) == Some(&b'(')
        {
            continue;
        }
        let key = (base.to_string(), member.to_string());
        if seen.insert(key.clone()) {
            found.push(key);
        }
    }

    found
}

fn strip_balanced_outer_parens<'a>(mut toks: &'a [&'a SpanToken]) -> &'a [&'a SpanToken] {
    while toks.len() >= 2
        && matches!(toks[0].token, Token!['('])
        && matches!(toks[toks.len() - 1].token, Token![')'])
    {
        let mut depth = 0usize;
        let mut wraps_all = true;
        for (i, st) in toks.iter().enumerate() {
            match st.token {
                Token!['('] => depth += 1,
                Token![')'] => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 && i + 1 < toks.len() {
                        wraps_all = false;
                        break;
                    }
                }
                _ => {}
            }
        }
        if wraps_all && depth == 0 {
            toks = &toks[1..toks.len() - 1];
        } else {
            break;
        }
    }
    toks
}

/// Returns `true` if `body` is a pure string literal (optionally wrapped in balanced parentheses)
/// with no interpolation or other tokens (e.g. `"toxin"`, `("co2")`).
pub fn is_pure_string_macro_body(body: &str) -> bool {
    let tokens = lex_tokens(body);
    let non_ws: Vec<&SpanToken> = tokens.iter().filter(|st| !is_ws_token(&st.token)).collect();
    let inner = strip_balanced_outer_parens(&non_ws);
    matches!(inner, [st] if matches!(st.token, Token::String(_, _)))
}

/// Returns `true` if `body` is a pure bit-shift or bitmask expression:
/// - a hex integer literal (optionally parenthesized or bitwise-negated, e.g. `0xFFFF`, `~0x0F`), or
/// - an expression containing at least one bitwise operator (`<<`, `>>`, `|`, `&`, `^`, `~`)
///   composed solely of ints, idents, parens, and bitwise operators (plus `-` when a shift is present,
///   e.g. `(1<<24)-1`).
///
/// Plain decimal integers (`0`, `3`, `-1`), floats, and arithmetic expressions return `false`.
pub fn is_bitmask_macro_body(body: &str) -> bool {
    let tokens = lex_tokens(body);
    let non_ws: Vec<&SpanToken> = tokens.iter().filter(|st| !is_ws_token(&st.token)).collect();
    if non_ws.is_empty() {
        return false;
    }

    let inner = strip_balanced_outer_parens(&non_ws);
    if let [st] = inner
        && matches!(st.token, Token::Int(_))
    {
        let raw = body.get(st.start_byte..st.end_byte).unwrap_or("");
        return raw.starts_with("0x") || raw.starts_with("0X");
    }

    let mut has_bitwise_op = false;
    let mut has_shift = false;
    let mut has_minus = false;

    for st in &non_ws {
        match st.token {
            Token::Int(_) | Token::Ident(_, _) | Token!['('] | Token![')'] => {}
            Token![<<] | Token![>>] => {
                has_bitwise_op = true;
                has_shift = true;
            }
            Token![|] | Token![&] | Token![^] | Token![~] => {
                has_bitwise_op = true;
            }
            Token![-] => {
                has_minus = true;
            }
            _ => return false,
        }
    }

    has_bitwise_op && (!has_minus || has_shift)
}

const MAX_VAR_RAW_EXPR_LINES: usize = 200;
const MAX_VAR_RAW_EXPR_BYTES: usize = 4096;
const MAX_MACRO_EVAL_DEPTH: usize = 16;
const MAX_REF_SNIPPET_LINES: usize = 10;
const MAX_REF_SNIPPET_BYTES: usize = 240;

fn truncate_utf8_with_ellipsis(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let keep = max_bytes.saturating_sub(3);
    let mut out = s[..s.floor_char_boundary(keep)].to_owned();
    out.push_str("...");
    out
}

/// Extract a compact single-line raw initializer expression for a var assignment
/// starting at `line_1based` inside an already-lexed source file.
pub fn extract_var_raw_expr_in_lex(lex: &LexedSource, line_1based: usize) -> Option<String> {
    if line_1based == 0 {
        return None;
    }
    let start_idx = lex.tokens.partition_point(|t| t.start_line < line_1based);
    let tokens = &lex.tokens[start_idx..];

    let mut eq_idx = None;
    for (i, st) in tokens.iter().enumerate() {
        if st.start_line > line_1based {
            break;
        }
        if matches!(st.token, Token![=]) {
            eq_idx = Some(i);
            break;
        }
    }
    let eq_idx = eq_idx?;
    let expr_start = tokens[eq_idx].end_byte;
    let mut expr_end = expr_start;
    let mut paren_depth = 0i32;
    let mut truncated_by_lines = false;

    for st in &tokens[eq_idx + 1..] {
        if st.start_line >= line_1based + MAX_VAR_RAW_EXPR_LINES {
            truncated_by_lines = true;
            break;
        }
        match st.token {
            Token!['\n'] if paren_depth == 0 => break,
            Token!['('] | Token!['['] | Token::Punct(Punctuation::SafeLBracket) => {
                paren_depth += 1;
            }
            Token![')'] | Token![']'] => {
                paren_depth = (paren_depth - 1).max(0);
            }
            _ => {}
        }
        if !is_ws_token(&st.token) {
            expr_end = st.end_byte;
        }
    }

    if expr_end <= expr_start {
        return None;
    }

    let raw = strip_comments(&lex.source[expr_start..expr_end]);
    let mut combined = String::new();
    for line in raw.lines() {
        let piece = line.trim().trim_end_matches('\\').trim();
        if piece.is_empty() {
            continue;
        }
        if !combined.is_empty()
            && !combined.ends_with('(')
            && !combined.ends_with('[')
            && !piece.starts_with(')')
            && !piece.starts_with(']')
        {
            combined.push(' ');
        }
        combined.push_str(piece);
    }

    let final_expr = combined.trim();
    if final_expr.is_empty() {
        None
    } else if final_expr.len() > MAX_VAR_RAW_EXPR_BYTES {
        Some(truncate_utf8_with_ellipsis(
            final_expr,
            MAX_VAR_RAW_EXPR_BYTES,
        ))
    } else if truncated_by_lines {
        let mut out = final_expr.to_owned();
        if out.len() + 3 > MAX_VAR_RAW_EXPR_BYTES {
            out = truncate_utf8_with_ellipsis(&out, MAX_VAR_RAW_EXPR_BYTES);
        } else {
            out.push_str("...");
        }
        Some(out)
    } else {
        Some(final_expr.to_owned())
    }
}

/// Statically evaluated scalar value for an object-like `#define` macro.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum MacroEvalValue {
    Int(i64),
    Float(f64),
    Str(String),
}

impl fmt::Display for MacroEvalValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MacroEvalValue::Int(i) => write!(f, "{i}"),
            MacroEvalValue::Float(v) => write!(f, "{v}"),
            MacroEvalValue::Str(s) => write!(f, "{s:?}"),
        }
    }
}

impl MacroEvalValue {
    fn as_f64(&self) -> Option<f64> {
        match self {
            MacroEvalValue::Int(i) => Some(*i as f64),
            MacroEvalValue::Float(v) => Some(*v),
            MacroEvalValue::Str(_) => None,
        }
    }

    fn is_truthy(&self) -> bool {
        match self {
            MacroEvalValue::Int(i) => *i != 0,
            MacroEvalValue::Float(v) => *v != 0.0,
            MacroEvalValue::Str(s) => !s.is_empty(),
        }
    }
}

struct MacroExprParser<'a, 'b, F> {
    source: &'a str,
    tokens: Vec<&'a SpanToken>,
    pos: usize,
    depth: usize,
    visiting: &'b mut HashSet<String>,
    lookup: &'b mut F,
}

impl<'a, 'b, F> MacroExprParser<'a, 'b, F>
where
    F: FnMut(&str) -> Option<String>,
{
    fn peek(&self) -> Option<&'a SpanToken> {
        self.tokens.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<&'a SpanToken> {
        let tok = self.peek()?;
        self.pos += 1;
        Some(tok)
    }

    fn parse_bitor(&mut self) -> Option<MacroEvalValue> {
        let mut lhs = self.parse_bitxor()?;
        while matches!(self.peek().map(|t| &t.token), Some(Token![|])) {
            self.next();
            let rhs = self.parse_bitxor()?;
            match (lhs, rhs) {
                (MacroEvalValue::Int(a), MacroEvalValue::Int(b)) => {
                    lhs = MacroEvalValue::Int(a | b);
                }
                _ => return None,
            }
        }
        Some(lhs)
    }

    fn parse_bitxor(&mut self) -> Option<MacroEvalValue> {
        let mut lhs = self.parse_bitand()?;
        while matches!(self.peek().map(|t| &t.token), Some(Token![^])) {
            self.next();
            let rhs = self.parse_bitand()?;
            match (lhs, rhs) {
                (MacroEvalValue::Int(a), MacroEvalValue::Int(b)) => {
                    lhs = MacroEvalValue::Int(a ^ b);
                }
                _ => return None,
            }
        }
        Some(lhs)
    }

    fn parse_bitand(&mut self) -> Option<MacroEvalValue> {
        let mut lhs = self.parse_shift()?;
        while matches!(self.peek().map(|t| &t.token), Some(Token![&])) {
            self.next();
            let rhs = self.parse_shift()?;
            match (lhs, rhs) {
                (MacroEvalValue::Int(a), MacroEvalValue::Int(b)) => {
                    lhs = MacroEvalValue::Int(a & b);
                }
                _ => return None,
            }
        }
        Some(lhs)
    }

    fn parse_shift(&mut self) -> Option<MacroEvalValue> {
        let mut lhs = self.parse_add()?;
        loop {
            let is_shl = match self.peek().map(|t| &t.token) {
                Some(Token![<<]) => true,
                Some(Token![>>]) => false,
                _ => break,
            };
            self.next();
            let rhs = self.parse_add()?;
            match (lhs, rhs) {
                (MacroEvalValue::Int(a), MacroEvalValue::Int(b)) => {
                    if !(0..64).contains(&b) {
                        return None;
                    }
                    let val = if is_shl {
                        a.checked_shl(b as u32)?
                    } else {
                        a.checked_shr(b as u32)?
                    };
                    lhs = MacroEvalValue::Int(val);
                }
                _ => return None,
            }
        }
        Some(lhs)
    }

    fn parse_add(&mut self) -> Option<MacroEvalValue> {
        let mut lhs = self.parse_mul()?;
        loop {
            let is_add = match self.peek().map(|t| &t.token) {
                Some(Token![+]) => true,
                Some(Token![-]) => false,
                _ => break,
            };
            self.next();
            let rhs = self.parse_mul()?;
            lhs = match (is_add, lhs, rhs) {
                (true, MacroEvalValue::Int(a), MacroEvalValue::Int(b)) => {
                    MacroEvalValue::Int(a.checked_add(b)?)
                }
                (false, MacroEvalValue::Int(a), MacroEvalValue::Int(b)) => {
                    MacroEvalValue::Int(a.checked_sub(b)?)
                }
                (true, MacroEvalValue::Str(mut a), MacroEvalValue::Str(b)) => {
                    a.push_str(&b);
                    MacroEvalValue::Str(a)
                }
                (true, a, b) => {
                    let v = a.as_f64()? + b.as_f64()?;
                    if !v.is_finite() {
                        return None;
                    }
                    MacroEvalValue::Float(v)
                }
                (false, a, b) => {
                    let v = a.as_f64()? - b.as_f64()?;
                    if !v.is_finite() {
                        return None;
                    }
                    MacroEvalValue::Float(v)
                }
            };
        }
        Some(lhs)
    }

    fn parse_mul(&mut self) -> Option<MacroEvalValue> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = match self.peek().map(|t| &t.token) {
                Some(Token![*]) => '*',
                Some(Token![/]) => '/',
                Some(Token![%]) => '%',
                _ => break,
            };
            self.next();
            let rhs = self.parse_unary()?;
            lhs = match (op, lhs, rhs) {
                ('*', MacroEvalValue::Int(a), MacroEvalValue::Int(b)) => {
                    MacroEvalValue::Int(a.checked_mul(b)?)
                }
                ('*', a, b) => {
                    let v = a.as_f64()? * b.as_f64()?;
                    if !v.is_finite() {
                        return None;
                    }
                    MacroEvalValue::Float(v)
                }
                ('/', MacroEvalValue::Int(a), MacroEvalValue::Int(b)) => {
                    if b == 0 {
                        return None;
                    }
                    if a % b == 0 {
                        MacroEvalValue::Int(a.checked_div(b)?)
                    } else {
                        let v = (a as f64) / (b as f64);
                        if !v.is_finite() {
                            return None;
                        }
                        MacroEvalValue::Float(v)
                    }
                }
                ('/', a, b) => {
                    let bv = b.as_f64()?;
                    if bv == 0.0 {
                        return None;
                    }
                    let v = a.as_f64()? / bv;
                    if !v.is_finite() {
                        return None;
                    }
                    MacroEvalValue::Float(v)
                }
                ('%', MacroEvalValue::Int(a), MacroEvalValue::Int(b)) => {
                    if b == 0 {
                        return None;
                    }
                    MacroEvalValue::Int(a.checked_rem(b)?)
                }
                ('%', a, b) => {
                    let bv = b.as_f64()?;
                    if bv == 0.0 {
                        return None;
                    }
                    let v = a.as_f64()? % bv;
                    if !v.is_finite() {
                        return None;
                    }
                    MacroEvalValue::Float(v)
                }
                _ => return None,
            };
        }
        Some(lhs)
    }

    fn parse_unary(&mut self) -> Option<MacroEvalValue> {
        match self.peek().map(|t| &t.token) {
            Some(Token![+]) => {
                self.next();
                let v = self.parse_unary()?;
                match v {
                    MacroEvalValue::Int(_) | MacroEvalValue::Float(_) => Some(v),
                    MacroEvalValue::Str(_) => None,
                }
            }
            Some(Token![-]) => {
                self.next();
                match self.parse_unary()? {
                    MacroEvalValue::Int(i) => Some(MacroEvalValue::Int(i.checked_neg()?)),
                    MacroEvalValue::Float(v) => Some(MacroEvalValue::Float(-v)),
                    MacroEvalValue::Str(_) => None,
                }
            }
            Some(Token![~]) => {
                self.next();
                match self.parse_unary()? {
                    MacroEvalValue::Int(i) => Some(MacroEvalValue::Int(!i)),
                    _ => None,
                }
            }
            Some(Token![!]) => {
                self.next();
                let v = self.parse_unary()?;
                Some(MacroEvalValue::Int(if v.is_truthy() { 0 } else { 1 }))
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Option<MacroEvalValue> {
        let st = self.next()?;
        match &st.token {
            Token::Int(i) => {
                let raw = self.source.get(st.start_byte..st.end_byte).unwrap_or("");
                let parsed =
                    if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
                        i64::from_str_radix(hex, 16).ok()
                    } else {
                        raw.parse::<i64>().ok()
                    };
                Some(MacroEvalValue::Int(parsed.unwrap_or(*i as i64)))
            }
            Token::Float(v) => {
                let raw = self.source.get(st.start_byte..st.end_byte).unwrap_or("");
                let val = raw.parse::<f64>().ok().unwrap_or(*v as f64);
                if !val.is_finite() {
                    return None;
                }
                Some(MacroEvalValue::Float(val))
            }
            Token::String(s, _) => Some(MacroEvalValue::Str(s.to_string())),
            Token::Ident(name, _) => {
                let name_str = name.as_str();
                if name_str == "TRUE" {
                    return Some(MacroEvalValue::Int(1));
                }
                if name_str == "FALSE" {
                    return Some(MacroEvalValue::Int(0));
                }
                if self.depth >= MAX_MACRO_EVAL_DEPTH || self.visiting.contains(name_str) {
                    return None;
                }
                let body = (self.lookup)(name_str)?;
                self.visiting.insert(name_str.to_owned());
                let val = eval_macro_expr_inner(&body, self.depth + 1, self.visiting, self.lookup);
                self.visiting.remove(name_str);
                val
            }
            Token!['('] => {
                let val = self.parse_bitor()?;
                if !matches!(self.next().map(|t| &t.token), Some(Token![')'])) {
                    return None;
                }
                Some(val)
            }
            _ => None,
        }
    }
}

fn eval_macro_expr_inner<F>(
    body: &str,
    depth: usize,
    visiting: &mut HashSet<String>,
    lookup: &mut F,
) -> Option<MacroEvalValue>
where
    F: FnMut(&str) -> Option<String>,
{
    let raw_tokens = lex_tokens(body);
    let tokens: Vec<&SpanToken> = raw_tokens
        .iter()
        .filter(|st| !is_ws_token(&st.token))
        .collect();
    if tokens.is_empty() {
        return None;
    }
    let mut parser = MacroExprParser {
        source: body,
        tokens,
        pos: 0,
        depth,
        visiting,
        lookup,
    };
    let val = parser.parse_bitor()?;
    if parser.pos != parser.tokens.len() {
        return None;
    }
    Some(val)
}

/// Statically evaluate a constant object-like macro body expression to an int, float, or string.
/// Resolves nested macro identifiers through `lookup` with cycle and depth guards.
pub fn eval_macro_expr(
    body: &str,
    lookup: &mut impl FnMut(&str) -> Option<String>,
) -> Option<MacroEvalValue> {
    let mut visiting = HashSet::new();
    eval_macro_expr_inner(body, 0, &mut visiting, lookup)
}

/// Extract a compact single-line source snippet starting at `line_1based`.
/// If parentheses remain open at the end of the line, joins subsequent lines (up to
/// `MAX_REF_SNIPPET_LINES` total) until balanced. Truncates safely at `MAX_REF_SNIPPET_BYTES`.
pub fn extract_ref_snippet_from_source(source: &str, line_1based: usize) -> Option<String> {
    if line_1based == 0 {
        return None;
    }
    let lines: Vec<&str> = source.lines().collect();
    let start_idx = line_1based.checked_sub(1)?;
    let first = lines.get(start_idx)?.trim();
    if first.is_empty() {
        return None;
    }

    let mut combined = first.to_owned();
    let mut lines_taken = 1usize;

    loop {
        let mut depth = 0i32;
        for st in lex_tokens(&combined) {
            match st.token {
                Token!['('] | Token!['['] | Token::Punct(Punctuation::SafeLBracket) => {
                    depth += 1;
                }
                Token![')'] | Token![']'] => {
                    depth = (depth - 1).max(0);
                }
                _ => {}
            }
        }
        if depth == 0 || lines_taken >= MAX_REF_SNIPPET_LINES {
            break;
        }
        let Some(next_raw) = lines.get(start_idx + lines_taken) else {
            break;
        };
        let next_trim = next_raw.trim();
        lines_taken += 1;
        if next_trim.is_empty() {
            continue;
        }
        if !combined.ends_with('(')
            && !combined.ends_with('[')
            && !next_trim.starts_with(')')
            && !next_trim.starts_with(']')
        {
            combined.push(' ');
        }
        combined.push_str(next_trim);
        if combined.len() >= MAX_REF_SNIPPET_BYTES {
            break;
        }
    }

    Some(truncate_utf8_with_ellipsis(
        &combined,
        MAX_REF_SNIPPET_BYTES,
    ))
}

/// Compute a normalized XXH3-64 fingerprint (`xxh3:<16-hex-chars>`) for an already-sliced
/// proc body. Collapses whitespace runs per line and drops empty lines so formatting edits do not
/// perturb the hash.
pub fn hash_proc_code(code: &str) -> String {
    let normalized = code
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let digest = xxh3_64(normalized.as_bytes());
    format!("xxh3:{digest:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use indoc::indoc;

    #[test]
    fn strip_comments_preserves_strings_and_interpolations() {
        let code = indoc! {r#"
            /datum/demo/proc/test()
                var/x = "// not a comment" // trailing
                var/s = "[a ? "http://x" : "y"]" // trailing
                /* block
                comment */
                return x
        "#};
        let stripped = strip_comments(code);
        assert_eq!(
            stripped,
            indoc! {r#"
                /datum/demo/proc/test()
                    var/x = "// not a comment"
                    var/s = "[a ? "http://x" : "y"]"
                    return x"#}
        );
    }

    #[test]
    fn strip_comments_handles_nested_block_and_doc_comments() {
        let code = indoc! {r#"
            /// Doc comment
            /datum/demo/proc/test()
                /** Block doc comment */
                var/x = 1 /* outer /* inner */ still comment */
                return x
        "#};
        let stripped = strip_comments(code);
        assert_eq!(
            stripped,
            indoc! {r#"
                /datum/demo/proc/test()
                    var/x = 1
                    return x"#}
        );
    }

    #[test]
    fn raw_strings_do_not_leak_comments_or_macros() {
        let code = indoc! {r#"
            /datum/demo/proc/test()
                var/a = @{"// not a comment
            ..()
            FAKE_RAW_MACRO
            "}
                var/b = @(END)// also not a comment FAKE_RAW_OTHER END
                return REAL_MACRO
        "#};
        let stripped = strip_comments(code);
        assert!(stripped.contains("// not a comment"));
        assert!(stripped.contains("// also not a comment"));

        assert_eq!(
            extract_candidate_macro_idents(code),
            vec![("REAL_MACRO".to_owned(), false)]
        );
    }

    #[test]
    fn fold_macro_calls_folds_lang_variants_and_generic_macros() {
        let fold = vec!["LANG".to_owned(), "ASSERT".to_owned()];

        let variants = indoc! {r#"
            to_chat(M, span_warning(LANG("datum.cc1b57a1bfbd09a9", null)))
            visible_message(LANG("datum.925ff6818287dad6", list(patient)))
            say(LANG("datum.abc", "Hello"))
        "#};
        assert_eq!(
            fold_macro_calls(variants, &fold),
            indoc! {r#"
                to_chat(M, span_warning(LANG(...)))
                visible_message(LANG(list(patient)))
                say(LANG("Hello"))
            "#}
        );

        let multiline =
            "var/h = {\"<a title=\"x>\nLANG(\"k0\", null)\n\"}\nsay(LANG(\"k1\", null))\n";
        assert_eq!(
            fold_macro_calls(multiline, &fold),
            "var/h = {\"<a title=\"x>\nLANG(\"k0\", null)\n\"}\nsay(LANG(...))\n"
        );

        let interp = "var/msg = \"[LANG(\"k2\", null)]<br>\"\n";
        assert_eq!(
            fold_macro_calls(interp, &fold),
            "var/msg = \"[LANG(...)]<br>\"\n"
        );

        let nested = "say(LANG(\"outer\", list(x ? y : LANG(\"inner\", null))))\n";
        assert_eq!(
            fold_macro_calls(nested, &fold),
            "say(LANG(list(x ? y : LANG(...))))\n"
        );

        let generic = "ASSERT(a == b, \"bad\")\n";
        assert_eq!(fold_macro_calls(generic, &fold), "ASSERT(...)\n");
    }

    #[test]
    fn split_top_level_args_ignores_commas_in_multiline_strings() {
        let args = split_top_level_args("\"k\", {\"a \" b } , c\"}");
        assert_eq!(args, vec!["\"k\"", "{\"a \" b } , c\"}"]);
    }

    #[test]
    fn expand_unclosed_call_end_line_expands_multiline_macro_calls() {
        let lines = vec![
            "// header",
            "GLOBAL_LIST_INIT(foo, list(",
            "\t/datum/a,",
            "\t/datum/b, // comment with )",
            "\t\"string with )\"",
            "))",
            "/datum/next",
        ];
        assert_eq!(expand_unclosed_call_end_line(&lines, 2, 2), 6);
        // Balanced single line stays unchanged.
        let single = vec!["/proc/foo() return bar(1)"];
        assert_eq!(expand_unclosed_call_end_line(&single, 1, 1), 1);
        // Multi-line range stays unchanged.
        assert_eq!(expand_unclosed_call_end_line(&lines, 2, 4), 4);
    }

    #[test]
    fn extract_candidate_macros_skips_comments_and_multiline_strings() {
        let code = indoc! {r#"
            // FAKE1
            /* FAKE2 */
            var/h = {"<div class="FAKE3">
            FAKE4
            "}
            var/s = "[REAL_IN_INTERP]"
            return REAL_MACRO
        "#};
        assert_eq!(
            extract_candidate_macro_idents(code),
            vec![
                ("REAL_IN_INTERP".to_owned(), false),
                ("REAL_MACRO".to_owned(), false),
            ]
        );
    }

    #[test]
    fn extract_candidate_dotted_vars_skips_calls_comments_and_strings() {
        let code = indoc! {r#"
            // SSmobs.ignored_comment
            var/x = "SSmobs.ignored_str"
            SSmobs.fire()
            var/dt = (SSmobs.wait / 10)
            var/again = SSmobs.wait + GLOB.tick_rate
            holder.nested.leaf
        "#};
        let vars = extract_candidate_dotted_vars(code);
        assert_eq!(
            vars,
            vec![
                ("SSmobs".to_owned(), "wait".to_owned()),
                ("GLOB".to_owned(), "tick_rate".to_owned()),
                ("holder".to_owned(), "nested".to_owned()),
            ]
        );
    }

    #[test]
    fn hash_proc_code_ignores_comments_whitespace_and_folded_macro_keys() {
        let fold = vec!["LANG".to_owned()];
        let v1_lines: Vec<String> = indoc! {r#"
            /datum/reagent/medicine/foo/on_mob_life(M, dt, ratio)
            	// old comment
            	M.adjust_brute_loss(-2 * ratio * dt)
            	to_chat(M, LANG("datum.111", null))
        "#}
        .lines()
        .map(ToOwned::to_owned)
        .collect();
        let v2_lines: Vec<String> = indoc! {r#"
            /datum/reagent/medicine/foo/on_mob_life(M, dt, ratio)
            	/* reformatted block comment */
            	M.adjust_brute_loss(-2 *   ratio * dt)

            	to_chat(M, LANG("datum.999", null))
        "#}
        .lines()
        .map(ToOwned::to_owned)
        .collect();
        let v3_lines: Vec<String> = indoc! {r#"
            /datum/reagent/medicine/foo/on_mob_life(M, dt, ratio)
            	M.adjust_brute_loss(-3 * ratio * dt)
            	to_chat(M, LANG("datum.999", null))
        "#}
        .lines()
        .map(ToOwned::to_owned)
        .collect();

        let h1 = hash_proc_code(&slice_proc_code(
            &v1_lines,
            1,
            v1_lines.len(),
            false,
            false,
            &fold,
        ));
        let h2 = hash_proc_code(&slice_proc_code(
            &v2_lines,
            1,
            v2_lines.len(),
            false,
            false,
            &fold,
        ));
        let h3 = hash_proc_code(&slice_proc_code(
            &v3_lines,
            1,
            v3_lines.len(),
            false,
            false,
            &fold,
        ));

        assert!(
            h1.starts_with("xxh3:") && h1.len() == 21,
            "unexpected hash format: {h1}"
        );
        assert_eq!(h1, h2);
        assert_ne!(h1, h3);
    }

    #[test]
    fn classifies_pure_string_and_bitmask_macro_bodies() {
        assert!(is_pure_string_macro_body("\"toxin\""));
        assert!(is_pure_string_macro_body("(\"co2\")"));
        assert!(!is_pure_string_macro_body("\"[t]\""));
        assert!(!is_pure_string_macro_body("\"a\" + \"b\""));
        assert!(!is_pure_string_macro_body(""));
        assert!(!is_pure_string_macro_body("'icon.dmi'"));

        assert!(is_bitmask_macro_body("1<<0"));
        assert!(is_bitmask_macro_body("(1<<4)"));
        assert!(is_bitmask_macro_body("(1<<0) | (1<<2)"));
        assert!(is_bitmask_macro_body("(1<<24)-1"));
        assert!(is_bitmask_macro_body("~0"));
        assert!(is_bitmask_macro_body("~(1<<3)"));
        assert!(is_bitmask_macro_body("FLAG_A | FLAG_B"));
        assert!(is_bitmask_macro_body("0xFFFF"));
        assert!(is_bitmask_macro_body("(0x00FF)"));

        assert!(!is_bitmask_macro_body("0"));
        assert!(!is_bitmask_macro_body("3"));
        assert!(!is_bitmask_macro_body("-1"));
        assert!(!is_bitmask_macro_body("0.4"));
        assert!(!is_bitmask_macro_body("0.5 * REAGENTS_METABOLISM"));
        assert!(!is_bitmask_macro_body("BASE - 1"));
        assert!(!is_bitmask_macro_body("REAGENTS_EFFECT_MULTIPLIER"));
    }

    #[test]
    fn extracts_long_multiline_var_raw_expr_without_truncation() {
        let mut src = String::from("var/list/traits = list(\n");
        for i in 1..=26 {
            src.push_str(&format!("\tTRAIT_{i},\n"));
        }
        src.push_str(")\n");
        let lex = LexedSource::new(src);
        let expr = extract_var_raw_expr_in_lex(&lex, 1).expect("expected raw expr");
        assert!(expr.contains("TRAIT_1,"));
        assert!(expr.contains("TRAIT_26,"));
        assert!(expr.ends_with(')'));
        assert!(!expr.ends_with("..."));
    }

    #[test]
    fn marks_var_raw_expr_ellipsis_when_exceeding_line_cap() {
        let mut src = String::from("var/list/huge = list(\n");
        for i in 1..=210 {
            src.push_str(&format!("\tITEM_{i},\n"));
        }
        src.push_str(")\n");
        let lex = LexedSource::new(src);
        let expr = extract_var_raw_expr_in_lex(&lex, 1).expect("expected raw expr");
        assert!(expr.ends_with("..."));
        assert!(expr.len() <= MAX_VAR_RAW_EXPR_BYTES);
    }

    #[test]
    fn evaluates_static_macro_expressions() {
        let defs: HashMap<&str, &str> = HashMap::from([
            ("FLAG_A", "(1<<0)"),
            ("FLAG_B", "(1<<2)"),
            ("FLAG_AB", "FLAG_A | FLAG_B"),
            ("BASE", "10"),
            ("HALF_BASE", "BASE / 2"),
            ("THIRD_BASE", "BASE / 3"),
            ("CYCLE_A", "CYCLE_B"),
            ("CYCLE_B", "CYCLE_A"),
            ("FN_LIKE", "x + 1"),
        ]);
        let mut lookup = |name: &str| defs.get(name).map(|s| (*s).to_owned());

        assert_eq!(
            eval_macro_expr("\"noblood\"", &mut lookup),
            Some(MacroEvalValue::Str("noblood".to_owned()))
        );
        assert_eq!(
            eval_macro_expr("\"foo\" + \"bar\"", &mut lookup),
            Some(MacroEvalValue::Str("foobar".to_owned()))
        );
        assert_eq!(
            eval_macro_expr("0x00FF", &mut lookup),
            Some(MacroEvalValue::Int(255))
        );
        assert_eq!(
            eval_macro_expr("FLAG_AB", &mut lookup),
            Some(MacroEvalValue::Int(5))
        );
        assert_eq!(
            eval_macro_expr("HALF_BASE", &mut lookup),
            Some(MacroEvalValue::Int(5))
        );
        assert_eq!(
            eval_macro_expr("THIRD_BASE", &mut lookup),
            Some(MacroEvalValue::Float(10.0 / 3.0))
        );
        assert_eq!(
            eval_macro_expr("0.1", &mut lookup),
            Some(MacroEvalValue::Float(0.1))
        );
        assert_eq!(
            eval_macro_expr("TRUE", &mut lookup),
            Some(MacroEvalValue::Int(1))
        );
        assert_eq!(
            eval_macro_expr("FALSE", &mut lookup),
            Some(MacroEvalValue::Int(0))
        );
        assert_eq!(
            eval_macro_expr("~(1<<0) & 0x0F", &mut lookup),
            Some(MacroEvalValue::Int(14))
        );
        assert_eq!(
            eval_macro_expr("!0", &mut lookup),
            Some(MacroEvalValue::Int(1))
        );
        assert_eq!(eval_macro_expr("CYCLE_A", &mut lookup), None);
        assert_eq!(eval_macro_expr("UNKNOWN_MACRO", &mut lookup), None);
        assert_eq!(eval_macro_expr("some_proc(1)", &mut lookup), None);
        assert_eq!(eval_macro_expr("1 << 64", &mut lookup), None);
        assert_eq!(eval_macro_expr("1 / 0", &mut lookup), None);
    }

    #[test]
    fn extracts_single_and_multiline_ref_snippets() {
        let src = indoc! {"
            /mob/proc/foo()
                adjust_tox_loss(5, forced = TRUE)
                adjust_tox_loss(
                    amount = 10,
                    forced = TRUE,
                )
        "};
        assert_eq!(
            extract_ref_snippet_from_source(src, 2).as_deref(),
            Some("adjust_tox_loss(5, forced = TRUE)")
        );
        assert_eq!(
            extract_ref_snippet_from_source(src, 3).as_deref(),
            Some("adjust_tox_loss(amount = 10, forced = TRUE,)")
        );
        assert_eq!(extract_ref_snippet_from_source(src, 0), None);
    }
}
