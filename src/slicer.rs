use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use dreammaker as dm;
use dm::Token;
use dm::lexer::{Punctuation, Token};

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
    pub end_line: usize,
}

pub struct LexedSource {
    source: String,
    tokens: Vec<SpanToken>,
}

impl LexedSource {
    pub fn new(source: String) -> Self {
        let tokens = lex_tokens(&source);
        Self { source, tokens }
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
    let len = source.len();
    let mut ctx = dm::Context::default();
    ctx.set_print_severity(None);

    let lexer = dm::lexer::Lexer::new(&ctx, dm::FileId::UNKNOWN, source.as_bytes());
    let mut out = Vec::new();
    for lt in lexer {
        if matches!(lt.token, Token::DocComment(_)) {
            continue;
        }
        let start_byte = loc_to_byte(&line_starts, len, lt.start);
        if start_byte >= len {
            // Skip synthetic trailing newline emitted by dreammaker::Lexer at EOF.
            continue;
        }
        let end_byte = loc_to_byte(&line_starts, len, lt.end).max(start_byte);
        let start_line = (lt.start.line as usize).max(1);
        let end_line = if matches!(lt.token, Token!['\n']) {
            start_line
        } else {
            (lt.end.line as usize).max(start_line)
        };
        out.push(SpanToken {
            token: lt.token,
            start_byte,
            end_byte,
            start_line,
            end_line,
        });
    }
    out
}

const DM_KEYWORDS: &[&str] = &[
    "if", "else", "for", "while", "do", "switch", "return", "throw", "try", "catch", "spawn",
    "del", "new", "in", "to", "as", "var", "proc", "verb", "list", "alist", "pick", "prob",
    "locate", "istype", "isnum", "istext", "isnull", "ispath", "islist", "isloc", "ismob",
    "isobj", "isturf", "isarea", "isatom", "ismovable", "length", "len", "copytext", "findtext",
    "replacetext", "splittext", "jointext", "lowertext", "uppertext", "num2text", "text2num",
    "min", "max", "clamp", "round", "floor", "ceil", "abs", "sqrt", "sin", "cos", "tan",
    "arcsin", "arccos", "arctan", "log", "rand", "rand_seed", "sleep", "animate", "flick",
    "icon", "matrix", "sound", "filter", "file", "generator", "vector", "rgb", "hsv", "hsl",
    "turn", "step", "walk", "get_step", "get_dir", "get_dist", "range", "view", "oview",
    "hearers", "ohearers", "orange", "urange", "block", "contents", "call", "text", "html_encode",
    "html_decode", "url_encode", "url_decode", "json_encode", "json_decode", "sha1", "md5",
    "time2text", "arglist", "typesof", "hascall", "initial", "issaved", "fcopy", "fdel",
    "fexists", "flist", "file2text", "text2file", "shell", "shutdown", "world", "usr", "src",
    "args", "global", "null",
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

/// Determine 1-based inclusive end line of a DM proc starting at `start_line_1based`
/// inside an already-lexed source file.
pub fn find_proc_end_line_in_lex(lex: &LexedSource, start_line_1based: usize) -> usize {
    if start_line_1based == 0 {
        return 0;
    }
    let start_idx = lex.tokens.partition_point(|t| t.start_line < start_line_1based);
    let tokens = &lex.tokens[start_idx..];
    if tokens.is_empty() {
        return start_line_1based;
    }

    let mut header_indent = 0usize;
    let mut saw_header_code = false;
    let mut paren_depth = 0i32;
    let mut last_code_line = start_line_1based;
    let mut at_line_head = true;
    let mut line_indent = 0usize;

    let mut idx = 0usize;
    while idx < tokens.len() {
        let st = &tokens[idx];
        match &st.token {
            Token!['\t'] if at_line_head => {
                line_indent += 4;
                idx += 1;
                continue;
            }
            Token![' '] if at_line_head => {
                line_indent += 1;
                idx += 1;
                continue;
            }
            Token!['\n'] => {
                if !saw_header_code && st.start_line == start_line_1based {
                    header_indent = line_indent;
                    saw_header_code = true;
                }
                at_line_head = true;
                line_indent = 0;
                idx += 1;
                continue;
            }
            _ => {}
        }

        if st.start_line == start_line_1based && !saw_header_code {
            header_indent = line_indent;
            saw_header_code = true;
        }

        if at_line_head && st.start_line > start_line_1based && paren_depth == 0 {
            if matches!(st.token, Token![#]) && line_indent <= header_indent {
                // Look ahead past consecutive preprocessor directive lines to see
                // whether the proc body resumes deeper than `header_indent`.
                let mut look = idx;
                let mut body_continues = false;
                while look < tokens.len() {
                    // Advance to end of current directive line.
                    while look < tokens.len() && !matches!(tokens[look].token, Token!['\n']) {
                        look += 1;
                    }
                    // Skip newline(s) and leading whitespace of the next non-empty line.
                    let mut next_indent = 0usize;
                    while look < tokens.len() {
                        match tokens[look].token {
                            Token!['\n'] => {
                                next_indent = 0;
                                look += 1;
                            }
                            Token!['\t'] => {
                                next_indent += 4;
                                look += 1;
                            }
                            Token![' '] => {
                                next_indent += 1;
                                look += 1;
                            }
                            _ => break,
                        }
                    }
                    if look >= tokens.len() {
                        break;
                    }
                    if matches!(tokens[look].token, Token![#]) {
                        continue;
                    }
                    body_continues = next_indent > header_indent;
                    break;
                }
                if !body_continues {
                    break;
                }
            } else if line_indent <= header_indent {
                break;
            }
        }

        at_line_head = false;
        match st.token {
            Token!['('] | Token!['['] | Token::Punct(Punctuation::SafeLBracket) => {
                paren_depth += 1;
            }
            Token![')'] | Token![']'] => {
                paren_depth = (paren_depth - 1).max(0);
            }
            _ => {}
        }
        last_code_line = last_code_line.max(st.end_line);
        idx += 1;
    }

    last_code_line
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

pub fn slice_proc_code<S: AsRef<str>>(
    lines: &[S],
    start_line_1based: usize,
    end_line_1based: usize,
    raw: bool,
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
    let joined = lines[s..e]
        .iter()
        .map(AsRef::as_ref)
        .collect::<Vec<_>>()
        .join("\n");
    if raw {
        return joined;
    }
    let no_comments = strip_comments(&joined);
    fold_macro_calls(&no_comments, fold_macros)
}

fn is_type_root(seg: &str) -> bool {
    matches!(
        seg,
        "datum" | "obj" | "mob" | "turf" | "area" | "atom" | "client" | "world" | "image" | "sound"
    )
}

/// Single-pass scan over a lexed proc slice detecting `..()` parent calls and extracting
/// type-path, macro, and proc-call references.
pub fn analyze_proc_in_lex(
    lex: &LexedSource,
    start_line_1based: usize,
    end_line_1based: usize,
    known_macros: &HashMap<String, bool>,
    known_procs: &HashSet<String>,
) -> (bool, Vec<ExtractedRef>) {
    if start_line_1based == 0 || end_line_1based < start_line_1based {
        return (false, Vec::new());
    }
    let start_idx = lex.tokens.partition_point(|t| t.start_line < start_line_1based);
    let end_idx = lex.tokens.partition_point(|t| t.start_line <= end_line_1based);
    let tokens = &lex.tokens[start_idx..end_idx];
    if tokens.is_empty() {
        return (false, Vec::new());
    }

    let bytes = lex.source.as_bytes();
    let mut has_parent_call = false;
    let mut out = Vec::new();
    let mut seen: HashSet<(String, &'static str, usize)> = HashSet::new();

    // Skip the proc definition header before its opening '(' on `start_line_1based`
    // so the header path and proc name are not mistaken for refs, while scanning default args.
    let mut idx = 0usize;
    let mut found_header_lparen = false;
    while idx < tokens.len() && tokens[idx].start_line == start_line_1based {
        if matches!(tokens[idx].token, Token!['(']) {
            found_header_lparen = true;
            break;
        }
        idx += 1;
    }
    if !found_header_lparen {
        // No '(' on the header line; start scanning on subsequent lines.
    }

    while idx < tokens.len() {
        let st = &tokens[idx];
        match &st.token {
            Token![..] => {
                if let Some(next) = tokens.get(idx + 1)
                    && matches!(next.token, Token!['('])
                    && next.start_byte == st.end_byte
                {
                    has_parent_call = true;
                    idx += 2;
                    continue;
                }
            }
            Token![/] => {
                let prev_ok = st.start_byte == 0
                    || !(bytes[st.start_byte - 1].is_ascii_alphanumeric()
                        || bytes[st.start_byte - 1] == b'_'
                        || bytes[st.start_byte - 1] == b')'
                        || bytes[st.start_byte - 1] == b']');
                if prev_ok {
                    let path_start = st.start_byte;
                    let mut path_end = st.end_byte;
                    let mut j = idx + 1;
                    while let Some(nt) = tokens.get(j) {
                        if nt.start_byte != path_end {
                            break;
                        }
                        if matches!(
                            nt.token,
                            Token![/] | Token::Ident(..) | Token![in]
                        ) {
                            path_end = nt.end_byte;
                            j += 1;
                        } else {
                            break;
                        }
                    }
                    let raw_path = lex.source[path_start..path_end].trim_end_matches('/');
                    if let Some(first_seg) =
                        raw_path.strip_prefix('/').and_then(|r| r.split('/').next())
                        && is_type_root(first_seg)
                        && raw_path.matches('/').count() >= 1
                    {
                        let sym = raw_path.to_owned();
                        if seen.insert((sym.clone(), "type", st.start_line)) {
                            out.push(ExtractedRef {
                                symbol: sym,
                                kind: "type",
                                line: st.start_line,
                            });
                        }
                        idx = j;
                        continue;
                    }
                }
            }
            Token::Ident(ident, _) => {
                let ident_str = ident.as_str();
                let followed_by_paren = bytes.get(st.end_byte) == Some(&b'(');
                let prefixed = is_member_or_path_prefixed(bytes, st.start_byte);
                let matched_macro = !prefixed
                    && known_macros
                        .get(ident_str)
                        .is_some_and(|&is_fn| is_fn == followed_by_paren);
                if matched_macro {
                    let sym = ident_str.to_owned();
                    if seen.insert((sym.clone(), "macro", st.start_line)) {
                        out.push(ExtractedRef {
                            symbol: sym,
                            kind: "macro",
                            line: st.start_line,
                        });
                    }
                } else if followed_by_paren
                    && !is_dm_keyword(ident_str)
                    && known_procs.contains(ident_str)
                {
                    let sym = ident_str.to_owned();
                    if seen.insert((sym.clone(), "proc", st.start_line)) {
                        out.push(ExtractedRef {
                            symbol: sym,
                            kind: "proc",
                            line: st.start_line,
                        });
                    }
                }
            }
            _ => {}
        }
        idx += 1;
    }

    (has_parent_call, out)
}

/// Extract type-path and macro references from a variable initializer expression.
pub fn extract_expr_refs(
    expr: &str,
    line_no: usize,
    known_macros: &HashMap<String, bool>,
) -> Vec<ExtractedRef> {
    let empty_procs = HashSet::new();
    let synthetic = format!("({expr})");
    let lex = LexedSource::new(synthetic);
    let (_, mut refs) = analyze_proc_in_lex(&lex, 1, 1, known_macros, &empty_procs);
    for r in &mut refs {
        r.line = line_no;
    }
    refs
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

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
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

    for st in &tokens[eq_idx + 1..] {
        if st.start_line >= line_1based + 20 {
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
    } else {
        Some(truncate_utf8(final_expr, 512))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use indoc::indoc;

    #[test]
    fn find_proc_end_handles_nested_blocks_and_trailing_comments() {
        let lex = LexedSource::new(indoc! {r#"
            /datum/reagent/proc/on_mob_life(mob/living/carbon/M)
                if(M.stat == DEAD)
                    return
                M.adjustBruteLoss(-1)

            // Next proc doc comment
            /datum/reagent/proc/other()
                return
        "#}
        .to_owned());
        assert_eq!(find_proc_end_line_in_lex(&lex, 1), 4);
    }

    #[test]
    fn find_proc_end_handles_multiline_params_strings_and_ifdef() {
        let lex = LexedSource::new(
            indoc! {r#"
                /mob/proc/foo(
                        a,
                        b)
                    var/msg = {"hello
                at column zero
                    "}
                #ifdef DEBUG
                    world.log << msg
                #endif
                    return 1
                /mob/proc/bar()
            "#}
            .to_owned(),
        );
        assert_eq!(find_proc_end_line_in_lex(&lex, 1), 10);
    }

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
    fn raw_strings_do_not_leak_comments_parent_calls_or_macros() {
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

        let lex = LexedSource::new(code.to_owned());
        let line_count = code.lines().count();
        let macros: HashMap<String, bool> = [("FAKE_RAW_MACRO".to_owned(), false), ("REAL_MACRO".to_owned(), false)]
            .into_iter()
            .collect();
        let procs: HashSet<String> = HashSet::new();
        let (has_parent, refs) = analyze_proc_in_lex(&lex, 1, line_count, &macros, &procs);
        assert!(!has_parent, "raw string ..() must not count as parent call");
        assert!(refs.iter().any(|r| r.symbol == "REAL_MACRO"));
        assert!(!refs.iter().any(|r| r.symbol == "FAKE_RAW_MACRO"));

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

        let multiline = "var/h = {\"<a title=\"x>\nLANG(\"k0\", null)\n\"}\nsay(LANG(\"k1\", null))\n";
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
    fn analyze_proc_slice_detects_parent_calls_only_in_code() {
        let empty_macros = HashMap::new();
        let empty_procs = HashSet::new();
        let with_parent = LexedSource::new(
            indoc! {r#"
                /mob/Login()
                    . = ..()
                    return
            "#}
            .to_owned(),
        );
        assert!(analyze_proc_in_lex(&with_parent, 1, 3, &empty_macros, &empty_procs).0);

        let only_comments_and_strings = LexedSource::new(
            indoc! {r#"
                /mob/Login()
                    // ..()
                    var/s = "..()"
            "#}
            .to_owned(),
        );
        assert!(
            !analyze_proc_in_lex(
                &only_comments_and_strings,
                1,
                3,
                &empty_macros,
                &empty_procs
            )
            .0
        );
    }

    #[test]
    fn analyze_proc_slice_extracts_macro_proc_and_type_refs() {
        let lex = LexedSource::new(
            indoc! {r#"
                /mob/living/carbon/human/proc/acid_act(acidpwr, acid_volume)
                    var/acidity = acidpwr * min(acid_volume * ACID_SCALE, 0.1)
                    apply_damage(acidity)
                    var/t = /datum/component/acid
            "#}
            .to_owned(),
        );
        let macros: HashMap<String, bool> = [("ACID_SCALE".to_owned(), false)].into_iter().collect();
        let procs: HashSet<String> = ["apply_damage".to_owned(), "acid_act".to_owned()]
            .into_iter()
            .collect();
        let (_, refs) = analyze_proc_in_lex(&lex, 1, 4, &macros, &procs);
        assert!(refs.contains(&ExtractedRef {
            symbol: "ACID_SCALE".to_owned(),
            kind: "macro",
            line: 2,
        }));
        assert!(refs.contains(&ExtractedRef {
            symbol: "apply_damage".to_owned(),
            kind: "proc",
            line: 3,
        }));
        assert!(refs.contains(&ExtractedRef {
            symbol: "/datum/component/acid".to_owned(),
            kind: "type",
            line: 4,
        }));
        assert!(!refs.iter().any(|r| r.symbol == "acid_act"));
    }

    #[test]
    fn analyze_proc_slice_extracts_root_types_and_header_default_arg_calls() {
        let lex = LexedSource::new(
            indoc! {r#"
                /obj/item/proc/dump(atom/target = drop_location())
                    if(istype(target, /turf))
                        return 1
            "#}
            .to_owned(),
        );
        let macros = HashMap::new();
        let procs: HashSet<String> = ["dump", "drop_location"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let (_, refs) = analyze_proc_in_lex(&lex, 1, 3, &macros, &procs);
        assert!(
            refs.contains(&ExtractedRef {
                symbol: "drop_location".to_owned(),
                kind: "proc",
                line: 1,
            }),
            "expected header default arg call drop_location, got: {refs:?}"
        );
        assert!(
            refs.contains(&ExtractedRef {
                symbol: "/turf".to_owned(),
                kind: "type",
                line: 2,
            }),
            "expected root type /turf, got: {refs:?}"
        );
        assert!(!refs.iter().any(|r| r.symbol == "dump"));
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
}
