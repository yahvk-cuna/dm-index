use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedRef {
    pub symbol: String,
    pub kind: &'static str,
    pub line: usize,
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

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum StrKind {
    Normal,
    Single,
    Multiline,
    RawNormal,
    RawMultiline,
}

impl StrKind {
    fn is_multiline(self) -> bool {
        matches!(self, StrKind::Multiline | StrKind::RawMultiline)
    }

    fn is_raw(self) -> bool {
        matches!(self, StrKind::RawNormal | StrKind::RawMultiline)
    }

    fn supports_interp(self) -> bool {
        matches!(self, StrKind::Normal | StrKind::Multiline)
    }
}

/// Advance past a backslash escape sequence safely on UTF-8 char boundaries.
#[inline]
fn escape_step(code: &str, i: usize) -> usize {
    if i + 1 >= code.len() {
        1
    } else if let Some(ch) = code[i + 1..].chars().next() {
        1 + ch.len_utf8()
    } else {
        1
    }
}

#[inline]
fn try_open_string(bytes: &[u8], i: usize) -> Option<(StrKind, usize)> {
    if i + 2 < bytes.len() && bytes[i] == b'@' && bytes[i + 1] == b'{' && bytes[i + 2] == b'"' {
        return Some((StrKind::RawMultiline, 3));
    }
    if i + 1 < bytes.len() && bytes[i] == b'@' && bytes[i + 1] == b'"' {
        return Some((StrKind::RawNormal, 2));
    }
    if i + 1 < bytes.len() && bytes[i] == b'{' && bytes[i + 1] == b'"' {
        return Some((StrKind::Multiline, 2));
    }
    if bytes[i] == b'"' {
        return Some((StrKind::Normal, 1));
    }
    if bytes[i] == b'\'' {
        return Some((StrKind::Single, 1));
    }
    None
}

#[inline]
fn try_close_string(kind: StrKind, bytes: &[u8], i: usize) -> Option<usize> {
    match kind {
        StrKind::Multiline | StrKind::RawMultiline => {
            if i + 1 < bytes.len() && bytes[i] == b'"' && bytes[i + 1] == b'}' {
                Some(2)
            } else {
                None
            }
        }
        StrKind::Normal | StrKind::RawNormal => {
            if bytes[i] == b'"' {
                Some(1)
            } else {
                None
            }
        }
        StrKind::Single => {
            if bytes[i] == b'\'' {
                Some(1)
            } else {
                None
            }
        }
    }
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

pub fn indent_width(line: &str) -> usize {
    let mut width = 0usize;
    for b in line.bytes() {
        match b {
            b'\t' => width += 4,
            b' ' => width += 1,
            _ => break,
        }
    }
    width
}

fn is_blank_or_comment_only(trimmed: &str, in_block_comment: &mut bool) -> bool {
    let bytes = trimmed.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if *in_block_comment {
            if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                *in_block_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if bytes[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            return true;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            *in_block_comment = true;
            i += 2;
            continue;
        }
        return false;
    }
    true
}

/// Update paren depth and multiline `{" ... "}` string / block comment state for one line,
/// returning `(line_has_backslash_continuation)`.
fn scan_line_state(
    line: &str,
    in_block_comment: &mut bool,
    in_multiline_str: &mut Option<StrKind>,
    paren_depth: &mut i32,
) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut cur_str: Option<StrKind> = *in_multiline_str;
    let mut interp_stack: Vec<(StrKind, usize)> = Vec::new();

    while i < bytes.len() {
        if *in_block_comment {
            if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                *in_block_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }

        if let Some(sk) = cur_str {
            if !sk.is_raw() && bytes[i] == b'\\' {
                i += escape_step(line, i);
                continue;
            }
            if sk.supports_interp() && bytes[i] == b'[' {
                interp_stack.push((sk, 0));
                cur_str = None;
                i += 1;
                continue;
            }
            if let Some(len) = try_close_string(sk, bytes, i) {
                cur_str = None;
                i += len;
                continue;
            }
            i += 1;
            continue;
        }

        if !interp_stack.is_empty() {
            if bytes[i] == b'[' {
                interp_stack.last_mut().unwrap().1 += 1;
                i += 1;
                continue;
            }
            if bytes[i] == b']' {
                if interp_stack.last().unwrap().1 == 0 {
                    let (outer, _) = interp_stack.pop().unwrap();
                    cur_str = Some(outer);
                } else {
                    interp_stack.last_mut().unwrap().1 -= 1;
                }
                i += 1;
                continue;
            }
        }

        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            break;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            *in_block_comment = true;
            i += 2;
            continue;
        }
        if let Some((sk, len)) = try_open_string(bytes, i) {
            cur_str = Some(sk);
            i += len;
            continue;
        }
        match bytes[i] {
            b'(' | b'[' => *paren_depth += 1,
            b')' | b']' => *paren_depth = (*paren_depth - 1).max(0),
            _ => {}
        }
        i += 1;
    }

    *in_multiline_str = cur_str.filter(|sk| sk.is_multiline());
    line.trim_end().ends_with('\\')
}

/// Determine 1-based inclusive end line of a DM proc starting at `start_line_1based`.
pub fn find_proc_end_line<S: AsRef<str>>(lines: &[S], start_line_1based: usize) -> usize {
    if lines.is_empty() || start_line_1based == 0 || start_line_1based > lines.len() {
        return start_line_1based;
    }
    let start_idx = start_line_1based - 1;
    let header_indent = indent_width(lines[start_idx].as_ref());
    let mut in_block_comment = false;
    let mut in_multiline_str: Option<StrKind> = None;
    let mut paren_depth = 0i32;

    let mut continued = scan_line_state(
        lines[start_idx].as_ref(),
        &mut in_block_comment,
        &mut in_multiline_str,
        &mut paren_depth,
    );

    let mut last_code_idx = start_idx;
    let mut idx = start_idx + 1;
    while idx < lines.len() {
        let line = lines[idx].as_ref();
        let trimmed = line.trim();

        if in_multiline_str.is_some() {
            last_code_idx = idx;
            continued = scan_line_state(
                line,
                &mut in_block_comment,
                &mut in_multiline_str,
                &mut paren_depth,
            );
            idx += 1;
            continue;
        }

        let was_block_comment = in_block_comment;
        let is_noncode = is_blank_or_comment_only(trimmed, &mut in_block_comment);
        if is_noncode {
            // Do not advance last_code_idx for trailing blanks/comments; wait to see if body continues.
            continued = !was_block_comment && trimmed.ends_with('\\');
            idx += 1;
            continue;
        }

        if continued || paren_depth > 0 {
            last_code_idx = idx;
            continued = scan_line_state(
                line,
                &mut in_block_comment,
                &mut in_multiline_str,
                &mut paren_depth,
            );
            idx += 1;
            continue;
        }

        let ind = indent_width(line);
        if trimmed.starts_with('#') && ind <= header_indent {
            // Look ahead past consecutive preprocessor/comment/blank lines to see whether
            // the body resumes deeper than header_indent.
            let mut look = idx + 1;
            let mut look_block = false;
            let mut body_continues = false;
            while look < lines.len() {
                let lt = lines[look].as_ref().trim();
                if is_blank_or_comment_only(lt, &mut look_block) || lt.starts_with('#') {
                    look += 1;
                    continue;
                }
                body_continues = indent_width(lines[look].as_ref()) > header_indent;
                break;
            }
            if body_continues {
                last_code_idx = idx;
                continued = scan_line_state(
                    line,
                    &mut in_block_comment,
                    &mut in_multiline_str,
                    &mut paren_depth,
                );
                idx += 1;
                continue;
            }
            break;
        }

        if ind <= header_indent {
            break;
        }

        last_code_idx = idx;
        continued = scan_line_state(
            line,
            &mut in_block_comment,
            &mut in_multiline_str,
            &mut paren_depth,
        );
        idx += 1;
    }

    last_code_idx + 1
}

/// Strip `//` and `/* ... */` comments from a code slice while preserving strings and interpolations.
pub fn strip_comments(code: &str) -> String {
    let bytes = code.as_bytes();
    let mut out = String::with_capacity(code.len());
    let mut i = 0usize;
    let mut in_block = false;
    let mut cur_str: Option<StrKind> = None;
    let mut interp_stack: Vec<(StrKind, usize)> = Vec::new();
    let mut line_had_code = false;
    let mut line_was_blank = true;
    let mut line_out_start = 0usize;

    while i < bytes.len() {
        if in_block {
            if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                in_block = false;
                line_was_blank = false;
                i += 2;
            } else {
                if bytes[i] == b'\n' {
                    if !line_had_code {
                        out.truncate(line_out_start);
                    }
                    if line_had_code || line_was_blank {
                        out.push('\n');
                    }
                    line_out_start = out.len();
                    line_had_code = false;
                    line_was_blank = true;
                }
                i += 1;
            }
            continue;
        }

        if let Some(sk) = cur_str {
            line_had_code = true;
            line_was_blank = false;
            if !sk.is_raw() && bytes[i] == b'\\' {
                let step = escape_step(code, i);
                out.push_str(&code[i..i + step]);
                i += step;
                continue;
            }
            if sk.supports_interp() && bytes[i] == b'[' {
                interp_stack.push((sk, 0));
                cur_str = None;
                out.push('[');
                i += 1;
                continue;
            }
            if let Some(len) = try_close_string(sk, bytes, i) {
                cur_str = None;
                out.push_str(&code[i..i + len]);
                i += len;
                continue;
            }
            if bytes[i] == b'\n' {
                out.push('\n');
                line_out_start = out.len();
                line_had_code = false;
                line_was_blank = true;
                i += 1;
                continue;
            }
            let ch = code[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }

        if !interp_stack.is_empty() {
            if bytes[i] == b'[' {
                interp_stack.last_mut().unwrap().1 += 1;
                line_had_code = true;
                line_was_blank = false;
                out.push('[');
                i += 1;
                continue;
            }
            if bytes[i] == b']' {
                line_had_code = true;
                line_was_blank = false;
                if interp_stack.last().unwrap().1 == 0 {
                    let (outer, _) = interp_stack.pop().unwrap();
                    cur_str = Some(outer);
                } else {
                    interp_stack.last_mut().unwrap().1 -= 1;
                }
                out.push(']');
                i += 1;
                continue;
            }
        }

        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            line_was_blank = false;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            line_was_blank = false;
            in_block = true;
            i += 2;
            continue;
        }
        if let Some((sk, len)) = try_open_string(bytes, i) {
            line_had_code = true;
            line_was_blank = false;
            cur_str = Some(sk);
            out.push_str(&code[i..i + len]);
            i += len;
            continue;
        }

        if bytes[i] == b'\n' {
            if !line_had_code {
                out.truncate(line_out_start);
            }
            if line_had_code || line_was_blank {
                out.push('\n');
            }
            line_out_start = out.len();
            line_had_code = false;
            line_was_blank = true;
            i += 1;
            continue;
        }

        if !bytes[i].is_ascii_whitespace() {
            line_had_code = true;
            line_was_blank = false;
        }
        let ch = code[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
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
    let bytes = inner.as_bytes();
    let mut args = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut depth = 0i32;
    let mut cur_str: Option<StrKind> = None;
    let mut interp_stack: Vec<(StrKind, usize)> = Vec::new();

    while i < bytes.len() {
        if let Some(sk) = cur_str {
            if !sk.is_raw() && bytes[i] == b'\\' {
                i += escape_step(inner, i);
                continue;
            }
            if sk.supports_interp() && bytes[i] == b'[' {
                interp_stack.push((sk, 0));
                cur_str = None;
                i += 1;
                continue;
            }
            if let Some(len) = try_close_string(sk, bytes, i) {
                cur_str = None;
                i += len;
                continue;
            }
            i += 1;
            continue;
        }
        if !interp_stack.is_empty() {
            if bytes[i] == b'[' {
                interp_stack.last_mut().unwrap().1 += 1;
                i += 1;
                continue;
            }
            if bytes[i] == b']' {
                if interp_stack.last().unwrap().1 == 0 {
                    let (outer, _) = interp_stack.pop().unwrap();
                    cur_str = Some(outer);
                } else {
                    interp_stack.last_mut().unwrap().1 -= 1;
                }
                i += 1;
                continue;
            }
        }
        if let Some((sk, len)) = try_open_string(bytes, i) {
            cur_str = Some(sk);
            i += len;
            continue;
        }
        match bytes[i] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = (depth - 1).max(0),
            b',' if depth == 0 && interp_stack.is_empty() => {
                args.push(inner[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let tail = inner[start..].trim();
    if !tail.is_empty() || !args.is_empty() {
        args.push(tail);
    }
    args
}

/// Find the byte index immediately past the `)` matching `code[open_paren] == '('`.
fn find_matching_paren(code: &str, open_paren: usize) -> Option<usize> {
    let bytes = code.as_bytes();
    let mut k = open_paren + 1;
    let mut depth = 1i32;
    let mut cur_str: Option<StrKind> = None;
    let mut interp_stack: Vec<(StrKind, usize)> = Vec::new();

    while k < bytes.len() && depth > 0 {
        if let Some(sk) = cur_str {
            if !sk.is_raw() && bytes[k] == b'\\' {
                k += escape_step(code, k);
                continue;
            }
            if sk.supports_interp() && bytes[k] == b'[' {
                interp_stack.push((sk, 0));
                cur_str = None;
                k += 1;
                continue;
            }
            if let Some(len) = try_close_string(sk, bytes, k) {
                cur_str = None;
                k += len;
                continue;
            }
            k += 1;
            continue;
        }
        if !interp_stack.is_empty() {
            if bytes[k] == b'[' {
                interp_stack.last_mut().unwrap().1 += 1;
                k += 1;
                continue;
            }
            if bytes[k] == b']' {
                if interp_stack.last().unwrap().1 == 0 {
                    let (outer, _) = interp_stack.pop().unwrap();
                    cur_str = Some(outer);
                } else {
                    interp_stack.last_mut().unwrap().1 -= 1;
                }
                k += 1;
                continue;
            }
        }
        if let Some((sk, len)) = try_open_string(bytes, k) {
            cur_str = Some(sk);
            k += len;
            continue;
        }
        match bytes[k] {
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        k += 1;
    }

    if depth == 0 { Some(k) } else { None }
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
    let bytes = code.as_bytes();
    let mut out = String::with_capacity(code.len());
    let mut i = 0usize;
    let mut cur_str: Option<StrKind> = None;
    let mut interp_stack: Vec<(StrKind, usize)> = Vec::new();

    while i < bytes.len() {
        if let Some(sk) = cur_str {
            if !sk.is_raw() && bytes[i] == b'\\' {
                let step = escape_step(code, i);
                out.push_str(&code[i..i + step]);
                i += step;
                continue;
            }
            if sk.supports_interp() && bytes[i] == b'[' {
                interp_stack.push((sk, 0));
                cur_str = None;
                out.push('[');
                i += 1;
                continue;
            }
            if let Some(len) = try_close_string(sk, bytes, i) {
                cur_str = None;
                out.push_str(&code[i..i + len]);
                i += len;
                continue;
            }
            let ch = code[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if !interp_stack.is_empty() {
            if bytes[i] == b'[' {
                interp_stack.last_mut().unwrap().1 += 1;
                out.push('[');
                i += 1;
                continue;
            }
            if bytes[i] == b']' {
                if interp_stack.last().unwrap().1 == 0 {
                    let (outer, _) = interp_stack.pop().unwrap();
                    cur_str = Some(outer);
                } else {
                    interp_stack.last_mut().unwrap().1 -= 1;
                }
                out.push(']');
                i += 1;
                continue;
            }
        }
        if let Some((sk, len)) = try_open_string(bytes, i) {
            cur_str = Some(sk);
            out.push_str(&code[i..i + len]);
            i += len;
            continue;
        }

        if (bytes[i].is_ascii_alphabetic() || bytes[i] == b'_')
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
        {
            let mut j = i + 1;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                j += 1;
            }
            let ident = &code[i..j];
            if targets.contains(ident)
                && j < bytes.len()
                && bytes[j] == b'('
                && let Some(k) = find_matching_paren(code, j)
            {
                let inner = &code[j + 1..k - 1];
                let args = split_top_level_args(inner);
                if args.len() >= 2 && args[0].starts_with('"') {
                    if args[1] == "null" && args.len() == 2 {
                        out.push_str(ident);
                        out.push_str("(...)");
                    } else {
                        out.push_str(ident);
                        out.push('(');
                        let folded_tail: Vec<String> = args[1..]
                            .iter()
                            .map(|a| fold_macro_calls_with_set(a, targets))
                            .collect();
                        out.push_str(&folded_tail.join(", "));
                        out.push(')');
                    }
                } else {
                    out.push_str(ident);
                    out.push_str("(...)");
                }
                i = k;
                continue;
            }
            out.push_str(ident);
            i = j;
            continue;
        }

        let ch = code[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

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

/// Single-pass scan over a proc slice detecting `..()` parent calls and extracting
/// type-path, macro, and proc-call references.
pub fn analyze_proc_slice<S: AsRef<str>>(
    lines: &[S],
    start_line_1based: usize,
    end_line_1based: usize,
    known_macros: &HashMap<String, bool>,
    known_procs: &HashSet<String>,
) -> (bool, Vec<ExtractedRef>) {
    if lines.is_empty() || start_line_1based == 0 || start_line_1based > lines.len() {
        return (false, Vec::new());
    }
    let s = start_line_1based - 1;
    let e = end_line_1based.min(lines.len());

    let mut has_parent_call = false;
    let mut out = Vec::new();
    let mut seen: HashSet<(String, &'static str, usize)> = HashSet::new();
    let mut in_block_comment = false;
    let mut in_multi: Option<StrKind> = None;

    for (offset, line_item) in lines[s..e].iter().enumerate() {
        let line = line_item.as_ref();
        let line_no = start_line_1based + offset;
        let bytes = line.as_bytes();
        let mut i = if offset == 0 {
            // Skip the proc definition header before its opening '(' so the header path
            // and proc name are not mistaken for refs, while scanning default arguments.
            match bytes.iter().position(|&b| b == b'(') {
                Some(pos) => pos,
                None => continue,
            }
        } else {
            0
        };
        let mut cur_str: Option<StrKind> = in_multi;
        let mut interp_stack: Vec<(StrKind, usize)> = Vec::new();

        while i < bytes.len() {
            if in_block_comment {
                if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    in_block_comment = false;
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            if let Some(sk) = cur_str {
                if !sk.is_raw() && bytes[i] == b'\\' {
                    i += escape_step(line, i);
                    continue;
                }
                if sk.supports_interp() && bytes[i] == b'[' {
                    interp_stack.push((sk, 0));
                    cur_str = None;
                    i += 1;
                    continue;
                }
                if let Some(len) = try_close_string(sk, bytes, i) {
                    cur_str = None;
                    i += len;
                } else {
                    i += 1;
                }
                continue;
            }
            if !interp_stack.is_empty() {
                if bytes[i] == b'[' {
                    interp_stack.last_mut().unwrap().1 += 1;
                    i += 1;
                    continue;
                }
                if bytes[i] == b']' {
                    if interp_stack.last().unwrap().1 == 0 {
                        let (outer, _) = interp_stack.pop().unwrap();
                        cur_str = Some(outer);
                    } else {
                        interp_stack.last_mut().unwrap().1 -= 1;
                    }
                    i += 1;
                    continue;
                }
            }
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
                break;
            }
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                in_block_comment = true;
                i += 2;
                continue;
            }
            if let Some((sk, len)) = try_open_string(bytes, i) {
                cur_str = Some(sk);
                i += len;
                continue;
            }

            // Parent call `..(`
            if i + 2 < bytes.len()
                && bytes[i] == b'.'
                && bytes[i + 1] == b'.'
                && bytes[i + 2] == b'('
                && (i == 0 || bytes[i - 1] != b'.')
            {
                has_parent_call = true;
                i += 3;
                continue;
            }

            // Type path literal: /datum/... or root type /mob, /obj, /turf, ...
            if bytes[i] == b'/'
                && (i == 0
                    || !(bytes[i - 1].is_ascii_alphanumeric()
                        || bytes[i - 1] == b'_'
                        || bytes[i - 1] == b')'
                        || bytes[i - 1] == b']'))
            {
                let mut j = i + 1;
                while j < bytes.len()
                    && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_' || bytes[j] == b'/')
                {
                    j += 1;
                }
                let raw_path = line[i..j].trim_end_matches('/');
                if let Some(first_seg) = raw_path.strip_prefix('/').and_then(|r| r.split('/').next())
                    && is_type_root(first_seg)
                    && raw_path.matches('/').count() >= 1
                {
                    let sym = raw_path.to_owned();
                    if seen.insert((sym.clone(), "type", line_no)) {
                        out.push(ExtractedRef {
                            symbol: sym,
                            kind: "type",
                            line: line_no,
                        });
                    }
                    i = j;
                    continue;
                }
            }

            // Identifier: macro or proc call
            if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
                let mut j = i + 1;
                while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                    j += 1;
                }
                let ident = &line[i..j];
                let followed_by_paren = j < bytes.len() && bytes[j] == b'(';
                let prefixed = is_member_or_path_prefixed(bytes, i);
                let matched_macro = !prefixed
                    && known_macros
                        .get(ident)
                        .is_some_and(|&is_fn| is_fn == followed_by_paren);
                if matched_macro {
                    let sym = ident.to_owned();
                    if seen.insert((sym.clone(), "macro", line_no)) {
                        out.push(ExtractedRef {
                            symbol: sym,
                            kind: "macro",
                            line: line_no,
                        });
                    }
                } else if followed_by_paren && !is_dm_keyword(ident) && known_procs.contains(ident) {
                    let sym = ident.to_owned();
                    if seen.insert((sym.clone(), "proc", line_no)) {
                        out.push(ExtractedRef {
                            symbol: sym,
                            kind: "proc",
                            line: line_no,
                        });
                    }
                }
                i = j;
                continue;
            }

            i += 1;
        }
        in_multi = cur_str.filter(|sk| sk.is_multiline());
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
    let lines = [synthetic.as_str()];
    let (_, mut refs) = analyze_proc_slice(&lines, 1, 1, known_macros, &empty_procs);
    for r in &mut refs {
        r.line = line_no;
    }
    refs
}

/// Extract candidate macro identifiers from a code slice, skipping comments and string literals
/// (while descending into `[...]` string interpolations). Returns deduplicated `(ident, followed_by_paren)`.
pub fn extract_candidate_macro_idents(code: &str) -> Vec<(String, bool)> {
    let bytes = code.as_bytes();
    let mut i = 0usize;
    let mut in_block_comment = false;
    let mut cur_str: Option<StrKind> = None;
    let mut interp_stack: Vec<(StrKind, usize)> = Vec::new();
    let mut found = Vec::new();
    let mut seen = HashSet::new();

    while i < bytes.len() {
        if in_block_comment {
            if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                in_block_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if let Some(sk) = cur_str {
            if !sk.is_raw() && bytes[i] == b'\\' {
                i += escape_step(code, i);
                continue;
            }
            if sk.supports_interp() && bytes[i] == b'[' {
                interp_stack.push((sk, 0));
                cur_str = None;
                i += 1;
                continue;
            }
            if let Some(len) = try_close_string(sk, bytes, i) {
                cur_str = None;
                i += len;
            } else {
                i += 1;
            }
            continue;
        }
        if !interp_stack.is_empty() {
            if bytes[i] == b'[' {
                interp_stack.last_mut().unwrap().1 += 1;
                i += 1;
                continue;
            }
            if bytes[i] == b']' {
                if interp_stack.last().unwrap().1 == 0 {
                    let (outer, _) = interp_stack.pop().unwrap();
                    cur_str = Some(outer);
                } else {
                    interp_stack.last_mut().unwrap().1 -= 1;
                }
                i += 1;
                continue;
            }
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            in_block_comment = true;
            i += 2;
            continue;
        }
        if let Some((sk, len)) = try_open_string(bytes, i) {
            cur_str = Some(sk);
            i += len;
            continue;
        }

        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let mut j = i + 1;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                j += 1;
            }
            let ident = &code[i..j];
            let followed_by_paren = j < bytes.len() && bytes[j] == b'(';
            if !is_member_or_path_prefixed(bytes, i)
                && ident.len() >= 2
                && (is_all_caps_macro(ident)
                    || (!is_dm_keyword(ident)
                        && (followed_by_paren || ident.contains('_'))))
            {
                let key = (ident.to_owned(), followed_by_paren);
                if seen.insert(key.clone()) {
                    found.push(key);
                }
            }
            i = j;
            continue;
        }
        i += 1;
    }

    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use indoc::indoc;

    #[test]
    fn find_proc_end_handles_nested_blocks_and_trailing_comments() {
        let src = [
            "/datum/reagent/proc/on_mob_life(mob/living/carbon/M)",
            "\tif(M.stat == DEAD)",
            "\t\treturn",
            "\tM.adjustBruteLoss(-1)",
            "",
            "// Next proc doc comment",
            "/datum/reagent/proc/other()",
            "\treturn",
        ];
        assert_eq!(find_proc_end_line(&src, 1), 4);
    }

    #[test]
    fn find_proc_end_handles_multiline_params_strings_and_ifdef() {
        let src = [
            "/mob/proc/foo(",
            "\t\ta,",
            "\t\tb)",
            "\tvar/msg = {\"hello",
            "at column zero",
            "\"}",
            "#ifdef DEBUG",
            "\tworld.log << msg",
            "#endif",
            "\treturn 1",
            "/mob/proc/bar()",
        ];
        assert_eq!(find_proc_end_line(&src, 1), 10);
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
        let with_parent = ["/mob/Login()", "\t. = ..()", "\treturn"];
        assert!(analyze_proc_slice(&with_parent, 1, 3, &empty_macros, &empty_procs).0);

        let only_comments_and_strings = ["/mob/Login()", "\t// ..()", "\tvar/s = \"..()\""];
        assert!(
            !analyze_proc_slice(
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
        let lines = [
            "/mob/living/carbon/human/proc/acid_act(acidpwr, acid_volume)",
            "\tvar/acidity = acidpwr * min(acid_volume * ACID_SCALE, 0.1)",
            "\tapply_damage(acidity)",
            "\tvar/t = /datum/component/acid",
        ];
        let macros: HashMap<String, bool> = [("ACID_SCALE".to_owned(), false)].into_iter().collect();
        let procs: HashSet<String> = ["apply_damage".to_owned(), "acid_act".to_owned()]
            .into_iter()
            .collect();
        let (_, refs) = analyze_proc_slice(&lines, 1, 4, &macros, &procs);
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
        let lines = [
            "/obj/item/proc/dump(atom/target = drop_location())",
            "\tif(istype(target, /turf))",
            "\t\treturn 1",
        ];
        let macros = HashMap::new();
        let procs: HashSet<String> = ["dump", "drop_location"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let (_, refs) = analyze_proc_slice(&lines, 1, 3, &macros, &procs);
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
