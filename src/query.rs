use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;

use anyhow::{Result, anyhow};
use rusqlite::{
    Connection, OptionalExtension, params,
    types::{Value, ValueRef},
};
use schemars::JsonSchema;
use serde::Serialize;

use crate::cli::{MacroMode, RefKind, SymbolKind};
use crate::db::{get_meta, git_head_commit, git_is_dirty, is_index_stale, normalize_rel_path};
use crate::format::{TokenBudget, estimate_tokens};
use crate::slicer::{
    MacroEvalValue, eval_macro_expr, expand_unclosed_call_end_line, extract_candidate_dotted_vars,
    extract_candidate_macro_idents, extract_ref_snippet_from_source, hash_proc_code,
    is_bitmask_macro_body, is_pure_string_macro_body, slice_proc_code,
};

pub struct QueryOpts<'a> {
    pub root: &'a Path,
    pub json: bool,
    pub max_tokens: usize,
    pub fold_macros: &'a [String],
}

fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

#[derive(Serialize, JsonSchema, Clone)]
pub struct AmbiguousEntry {
    pub target: String,
    pub candidates: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct JsonEnvelope<T: Serialize> {
    pub truncated: bool,
    pub total: usize,
    pub shown: usize,
    pub items: Vec<T>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ambiguous: Vec<AmbiguousEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
}

fn pack_json_items<T: Serialize>(items: Vec<T>, max_tokens: usize) -> Result<String> {
    pack_json_items_with_meta(items, Vec::new(), Vec::new(), max_tokens)
}

fn pack_json_items_with_meta<T: Serialize>(
    items: Vec<T>,
    ambiguous: Vec<AmbiguousEntry>,
    missing: Vec<String>,
    max_tokens: usize,
) -> Result<String> {
    if max_tokens == 0 {
        let env = JsonEnvelope {
            truncated: false,
            total: items.len(),
            shown: items.len(),
            items,
            ambiguous,
            missing,
        };
        let mut s = serde_json::to_string(&env)?;
        s.push('\n');
        return Ok(s);
    }
    let total = items.len();
    let empty_env = JsonEnvelope::<()> {
        truncated: false,
        total,
        shown: total,
        items: Vec::new(),
        ambiguous: ambiguous.clone(),
        missing: missing.clone(),
    };
    let overhead = estimate_tokens(&serde_json::to_string(&empty_env)?) + 2;
    let mut kept = Vec::new();
    let mut used = overhead;
    let mut truncated = false;
    for item in items {
        let ser = serde_json::to_string(&item)?;
        let cost = estimate_tokens(&ser) + 1;
        if !kept.is_empty() && used + cost > max_tokens {
            truncated = true;
            break;
        }
        used += cost;
        kept.push(item);
    }
    let env = JsonEnvelope {
        truncated,
        total,
        shown: kept.len(),
        items: kept,
        ambiguous,
        missing,
    };
    let mut s = serde_json::to_string(&env)?;
    s.push('\n');
    Ok(s)
}

#[derive(Serialize, JsonSchema)]
pub struct IndexStatusJson {
    pub db: String,
    pub dme: String,
    pub stale: bool,
    pub dirty: bool,
    pub recorded_head: String,
    pub current_head: String,
    pub db_bytes: u64,
    pub files: u64,
    pub types: u64,
    pub procs: u64,
    pub vars: u64,
    pub macros: u64,
    pub refs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rebuilt: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u128>,
}

fn display_owner(owner: &str) -> &str {
    if owner.is_empty() { "(global)" } else { owner }
}

fn read_source_lines(root: &Path, rel_path: &str) -> Result<Vec<String>> {
    let full = root.join(rel_path);
    let bytes = fs::read(&full)?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(text
        .lines()
        .map(|l| l.trim_end_matches('\r').to_owned())
        .collect())
}

pub fn cmd_status(
    conn: &Connection,
    opts: &QueryOpts,
    db_path: &Path,
    expected_dme: Option<&Path>,
) -> Result<String> {
    let dme_rel = get_meta(conn, "dme_path")?.unwrap_or_default();
    let dme_abs = opts.root.join(&dme_rel);
    let check_dme = expected_dme.unwrap_or(dme_abs.as_path());
    let stale = is_index_stale(db_path, opts.root, check_dme)?;
    let dirty = git_is_dirty(opts.root).unwrap_or(false);
    let recorded_head = get_meta(conn, "head_commit")?.unwrap_or_default();
    let current_head = git_head_commit(opts.root).unwrap_or_default();
    let parse_u64 = |k: &str| -> Result<u64> {
        Ok(get_meta(conn, k)?
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0))
    };
    let file_count = parse_u64("file_count")?;
    let type_count = parse_u64("type_count")?;
    let proc_count = parse_u64("proc_count")?;
    let var_count = parse_u64("var_count")?;
    let macro_count = parse_u64("macro_count")?;
    let ref_count = parse_u64("ref_count")?;
    let db_bytes = fs::metadata(db_path).map(|m| m.len()).unwrap_or(0);

    if opts.json {
        let mut s = serde_json::to_string(&IndexStatusJson {
            db: db_path.display().to_string(),
            dme: dme_rel,
            stale,
            dirty,
            recorded_head,
            current_head,
            db_bytes,
            files: file_count,
            types: type_count,
            procs: proc_count,
            vars: var_count,
            macros: macro_count,
            refs: ref_count,
            rebuilt: None,
            elapsed_ms: None,
        })?;
        s.push('\n');
        return Ok(s);
    }

    Ok(format!(
        "db: {} ({:.2} MB, stale={}, dirty={})\ndme: {}\nhead: {} (current: {})\ncounts: {} files, {} types, {} procs, {} vars, {} macros, {} refs\n",
        db_path.display(),
        db_bytes as f64 / (1024.0 * 1024.0),
        stale,
        dirty,
        dme_rel,
        if recorded_head.is_empty() {
            "none"
        } else {
            &recorded_head[..recorded_head.len().min(12)]
        },
        if current_head.is_empty() {
            "none"
        } else {
            &current_head[..current_head.len().min(12)]
        },
        file_count,
        type_count,
        proc_count,
        var_count,
        macro_count,
        ref_count
    ))
}

#[derive(Serialize, JsonSchema)]
pub struct FindRow {
    pub kind: String,
    pub name: String,
    pub path: String,
    pub file: String,
    pub line: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub var_type: Option<String>,
}

pub fn cmd_find(
    conn: &Connection,
    opts: &QueryOpts,
    query: &str,
    kind: Option<SymbolKind>,
    file_filter: Option<&str>,
    limit: usize,
) -> Result<String> {
    let q_norm = query.trim();
    if q_norm.is_empty() {
        return Err(anyhow!("query must not be empty"));
    }
    let file_sub = file_filter.map(normalize_rel_path);
    let file_like = file_sub.as_ref().map(|s| format!("%{}%", escape_like(s)));
    let kind_str = kind.map(SymbolKind::as_str);

    // Build FTS5 MATCH string using safe alphanumeric tokens, pushing kind into FTS5.
    let fts_tokens: Vec<String> = q_norm
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| !s.is_empty())
        .map(|s| format!("\"{s}\"*"))
        .collect();

    let mut rows: Vec<FindRow> = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    if !fts_tokens.is_empty() {
        let mut fts_query = fts_tokens.join(" ");
        if let Some(ks) = kind_str {
            fts_query = format!("kind:\"{ks}\" {fts_query}");
        }
        let fts_limit = (limit.saturating_mul(10)).max(300) as i64;
        if let Some(ref fl) = file_like {
            let mut stmt = conn.prepare(
                "SELECT kind, name, path, file FROM symbols_fts
                 WHERE symbols_fts MATCH ?1 AND file LIKE ?2 ESCAPE '\\'
                 LIMIT ?3",
            )?;
            let iter = stmt.query_map(params![fts_query, fl, fts_limit], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            for item in iter {
                let (k, n, p, f) = item?;
                if seen.insert((k.clone(), p.clone())) {
                    rows.push(FindRow {
                        kind: k,
                        name: n,
                        path: p,
                        file: f,
                        line: None,
                        var_type: None,
                    });
                }
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT kind, name, path, file FROM symbols_fts
                 WHERE symbols_fts MATCH ?1
                 LIMIT ?2",
            )?;
            let iter = stmt.query_map(params![fts_query, fts_limit], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            for item in iter {
                let (k, n, p, f) = item?;
                if seen.insert((k.clone(), p.clone())) {
                    rows.push(FindRow {
                        kind: k,
                        name: n,
                        path: p,
                        file: f,
                        line: None,
                        var_type: None,
                    });
                }
            }
        }
    }

    // Run escaped LIKE substring recall whenever FTS didn't fill limit or query is a single term
    // (so underscore-joined suffixes like `acid_act` are never hidden behind FTS5 prefix hits).
    let run_like = !q_norm.contains(char::is_whitespace) || rows.len() < limit;
    if run_like {
        let like_pat = format!("%{}%", escape_like(&q_norm.to_lowercase()));
        let like_limit = (limit.saturating_mul(4)).max(200) as i64;
        if kind_str.is_none() || kind_str == Some("type") {
            let sql = if file_like.is_some() {
                "SELECT t.path, COALESCE(f.rel_path, ''), t.line
                 FROM types t LEFT JOIN files f ON t.file_id = f.id
                 WHERE lower(t.path) LIKE ?1 ESCAPE '\\'
                   AND COALESCE(f.rel_path, '') LIKE ?2 ESCAPE '\\'
                 LIMIT ?3"
            } else {
                "SELECT t.path, COALESCE(f.rel_path, ''), t.line
                 FROM types t LEFT JOIN files f ON t.file_id = f.id
                 WHERE lower(t.path) LIKE ?1 ESCAPE '\\'
                 LIMIT ?2"
            };
            let mut stmt = conn.prepare(sql)?;
            let mapper = |r: &rusqlite::Row<'_>| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                ))
            };
            let items: Vec<_> = if let Some(ref fl) = file_like {
                stmt.query_map(params![like_pat, fl, like_limit], mapper)?
                    .collect::<rusqlite::Result<_>>()?
            } else {
                stmt.query_map(params![like_pat, like_limit], mapper)?
                    .collect::<rusqlite::Result<_>>()?
            };
            for (p, f, ln) in items {
                let name = p.rsplit('/').next().unwrap_or(&p).to_owned();
                if seen.insert(("type".to_owned(), p.clone())) {
                    rows.push(FindRow {
                        kind: "type".to_owned(),
                        name,
                        path: p,
                        file: f,
                        line: ln,
                        var_type: None,
                    });
                }
            }
        }
        if kind_str.is_none() || kind_str == Some("proc") {
            let sql = if file_like.is_some() {
                "SELECT p.owner_path, p.name, f.rel_path, p.line_start
                 FROM procs p JOIN files f ON p.file_id = f.id
                 WHERE (lower(p.name) LIKE ?1 ESCAPE '\\'
                        OR lower(p.owner_path || '/proc/' || p.name) LIKE ?1 ESCAPE '\\')
                   AND f.rel_path LIKE ?2 ESCAPE '\\'
                 ORDER BY p.override_index DESC, p.load_order DESC
                 LIMIT ?3"
            } else {
                "SELECT p.owner_path, p.name, f.rel_path, p.line_start
                 FROM procs p JOIN files f ON p.file_id = f.id
                 WHERE lower(p.name) LIKE ?1 ESCAPE '\\'
                    OR lower(p.owner_path || '/proc/' || p.name) LIKE ?1 ESCAPE '\\'
                 ORDER BY p.override_index DESC, p.load_order DESC
                 LIMIT ?2"
            };
            let mut stmt = conn.prepare(sql)?;
            let mapper = |r: &rusqlite::Row<'_>| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            };
            let items: Vec<_> = if let Some(ref fl) = file_like {
                stmt.query_map(params![like_pat, fl, like_limit], mapper)?
                    .collect::<rusqlite::Result<_>>()?
            } else {
                stmt.query_map(params![like_pat, like_limit], mapper)?
                    .collect::<rusqlite::Result<_>>()?
            };
            for (owner, name, f, ln) in items {
                let p = if owner.is_empty() {
                    format!("/proc/{name}")
                } else {
                    format!("{owner}/proc/{name}")
                };
                if seen.insert(("proc".to_owned(), p.clone())) {
                    rows.push(FindRow {
                        kind: "proc".to_owned(),
                        name,
                        path: p,
                        file: f,
                        line: Some(ln),
                        var_type: None,
                    });
                }
            }
        }
        if kind_str.is_none() || kind_str == Some("macro") {
            let sql = if file_like.is_some() {
                "SELECT m.name, COALESCE(f.rel_path, ''), m.line
                 FROM macros m LEFT JOIN files f ON m.file_id = f.id
                 WHERE lower(m.name) LIKE ?1 ESCAPE '\\'
                   AND COALESCE(f.rel_path, '') LIKE ?2 ESCAPE '\\'
                 ORDER BY m.load_order DESC
                 LIMIT ?3"
            } else {
                "SELECT m.name, COALESCE(f.rel_path, ''), m.line
                 FROM macros m LEFT JOIN files f ON m.file_id = f.id
                 WHERE lower(m.name) LIKE ?1 ESCAPE '\\'
                 ORDER BY m.load_order DESC
                 LIMIT ?2"
            };
            let mut stmt = conn.prepare(sql)?;
            let mapper = |r: &rusqlite::Row<'_>| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                ))
            };
            let items: Vec<_> = if let Some(ref fl) = file_like {
                stmt.query_map(params![like_pat, fl, like_limit], mapper)?
                    .collect::<rusqlite::Result<_>>()?
            } else {
                stmt.query_map(params![like_pat, like_limit], mapper)?
                    .collect::<rusqlite::Result<_>>()?
            };
            for (name, f, ln) in items {
                if seen.insert(("macro".to_owned(), name.clone())) {
                    rows.push(FindRow {
                        kind: "macro".to_owned(),
                        name: name.clone(),
                        path: name,
                        file: f,
                        line: ln,
                        var_type: None,
                    });
                }
            }
        }
        if kind_str.is_none() || kind_str == Some("var") {
            let sql = if file_like.is_some() {
                "SELECT v.name, COALESCE(f.rel_path, ''), v.line, v.var_type
                 FROM type_vars v LEFT JOIN files f ON v.file_id = f.id
                 WHERE v.type_path = ''
                   AND lower(v.name) LIKE ?1 ESCAPE '\\'
                   AND COALESCE(f.rel_path, '') LIKE ?2 ESCAPE '\\'
                 ORDER BY v.load_order DESC
                 LIMIT ?3"
            } else {
                "SELECT v.name, COALESCE(f.rel_path, ''), v.line, v.var_type
                 FROM type_vars v LEFT JOIN files f ON v.file_id = f.id
                 WHERE v.type_path = ''
                   AND lower(v.name) LIKE ?1 ESCAPE '\\'
                 ORDER BY v.load_order DESC
                 LIMIT ?2"
            };
            let mut stmt = conn.prepare(sql)?;
            let mapper = |r: &rusqlite::Row<'_>| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            };
            let items: Vec<_> = if let Some(ref fl) = file_like {
                stmt.query_map(params![like_pat, fl, like_limit], mapper)?
                    .collect::<rusqlite::Result<_>>()?
            } else {
                stmt.query_map(params![like_pat, like_limit], mapper)?
                    .collect::<rusqlite::Result<_>>()?
            };
            for (name, f, ln, vt) in items {
                if seen.insert(("var".to_owned(), name.clone())) {
                    rows.push(FindRow {
                        kind: "var".to_owned(),
                        name: name.clone(),
                        path: name,
                        file: f,
                        line: ln,
                        var_type: vt.and_then(|s| normalize_var_type_path(conn, &s).or(Some(s))),
                    });
                }
            }
        }
    }

    // Rank: exact path/name > suffix match > prefix match > substring.
    let q_lower = q_norm.to_lowercase();
    fn score_row<'a>(r: &'a FindRow, q_lower: &str) -> (u8, usize, &'a str) {
        let nl = r.name.to_lowercase();
        let pl = r.path.to_lowercase();
        let rank = if pl == q_lower || nl == q_lower {
            0
        } else if nl.starts_with(q_lower) {
            1
        } else if pl.ends_with(q_lower) {
            2
        } else if nl.contains(q_lower) {
            3
        } else {
            4
        };
        (rank, r.path.len(), r.path.as_str())
    }
    rows.sort_by(|a, b| score_row(a, &q_lower).cmp(&score_row(b, &q_lower)));
    rows.truncate(limit);

    // Enrich missing line numbers AND synchronize file path from the same defining row.
    for row in &mut rows {
        if row.line.is_none() {
            match row.kind.as_str() {
                "type" => {
                    if let Some((ln, f)) = conn
                        .query_row(
                            "SELECT t.line, COALESCE(f.rel_path, '')
                             FROM types t LEFT JOIN files f ON t.file_id = f.id
                             WHERE t.path = ?1",
                            [&row.path],
                            |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, String>(1)?)),
                        )
                        .optional()?
                    {
                        row.line = ln;
                        row.file = f;
                    }
                }
                "macro" => {
                    let res = if let Some(ref fl) = file_like {
                        conn.query_row(
                            "SELECT m.line, COALESCE(f.rel_path, '')
                             FROM macros m LEFT JOIN files f ON m.file_id = f.id
                             WHERE m.name = ?1 AND COALESCE(f.rel_path, '') LIKE ?2 ESCAPE '\\'
                             ORDER BY m.load_order DESC LIMIT 1",
                            params![row.name, fl],
                            |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, String>(1)?)),
                        )
                        .optional()?
                    } else {
                        conn.query_row(
                            "SELECT m.line, COALESCE(f.rel_path, '')
                             FROM macros m LEFT JOIN files f ON m.file_id = f.id
                             WHERE m.name = ?1
                             ORDER BY m.load_order DESC LIMIT 1",
                            [&row.name],
                            |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, String>(1)?)),
                        )
                        .optional()?
                    };
                    if let Some((ln, f)) = res {
                        row.line = ln;
                        row.file = f;
                    }
                }
                "proc" => {
                    let owner = row
                        .path
                        .strip_suffix(&format!("/proc/{}", row.name))
                        .unwrap_or("");
                    let res = if let Some(ref fl) = file_like {
                        conn.query_row(
                            "SELECT p.line_start, f.rel_path
                             FROM procs p JOIN files f ON p.file_id = f.id
                             WHERE p.owner_path = ?1 AND p.name = ?2 AND f.rel_path LIKE ?3 ESCAPE '\\'
                             ORDER BY p.override_index DESC, p.load_order DESC LIMIT 1",
                            params![owner, row.name, fl],
                            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
                        )
                        .optional()?
                    } else {
                        conn.query_row(
                            "SELECT p.line_start, f.rel_path
                             FROM procs p JOIN files f ON p.file_id = f.id
                             WHERE p.owner_path = ?1 AND p.name = ?2
                             ORDER BY p.override_index DESC, p.load_order DESC LIMIT 1",
                            params![owner, row.name],
                            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
                        )
                        .optional()?
                    };
                    if let Some((ln, f)) = res {
                        row.line = Some(ln);
                        row.file = f;
                    }
                }
                "var" => {
                    let res = if let Some(ref fl) = file_like {
                        conn.query_row(
                            "SELECT v.line, COALESCE(f.rel_path, ''), v.var_type
                             FROM type_vars v LEFT JOIN files f ON v.file_id = f.id
                             WHERE v.type_path = '' AND v.name = ?1
                               AND COALESCE(f.rel_path, '') LIKE ?2 ESCAPE '\\'
                             ORDER BY v.load_order DESC LIMIT 1",
                            params![row.name, fl],
                            |r| {
                                Ok((
                                    r.get::<_, Option<i64>>(0)?,
                                    r.get::<_, String>(1)?,
                                    r.get::<_, Option<String>>(2)?,
                                ))
                            },
                        )
                        .optional()?
                    } else {
                        conn.query_row(
                            "SELECT v.line, COALESCE(f.rel_path, ''), v.var_type
                             FROM type_vars v LEFT JOIN files f ON v.file_id = f.id
                             WHERE v.type_path = '' AND v.name = ?1
                             ORDER BY v.load_order DESC LIMIT 1",
                            [&row.name],
                            |r| {
                                Ok((
                                    r.get::<_, Option<i64>>(0)?,
                                    r.get::<_, String>(1)?,
                                    r.get::<_, Option<String>>(2)?,
                                ))
                            },
                        )
                        .optional()?
                    };
                    if let Some((ln, f, vt)) = res {
                        row.line = ln;
                        row.file = f;
                        row.var_type =
                            vt.and_then(|s| normalize_var_type_path(conn, &s).or(Some(s)));
                    }
                }
                _ => {}
            }
        }
    }

    if opts.json {
        return pack_json_items(rows, opts.max_tokens);
    }
    if rows.is_empty() {
        return Ok(format!("no matches for '{query}'\n"));
    }

    let total_rows = rows.len();
    let mut budget = TokenBudget::new(opts.max_tokens);
    budget.set_total(total_rows);
    for r in rows {
        let loc = match (r.file.is_empty(), r.line) {
            (false, Some(l)) => format!("{}:{}", r.file, l),
            (false, None) => r.file,
            _ => "(builtins)".to_owned(),
        };
        let line = match &r.var_type {
            Some(vt) => format!("{:<5} {} : {}  [{}]\n", r.kind, r.path, vt, loc),
            None => format!("{:<5} {}  [{}]\n", r.kind, r.path, loc),
        };
        if !budget.try_push_item(&line) {
            break;
        }
    }
    Ok(budget.finish("narrow with --kind type|proc|macro|var or --file <substr>"))
}

#[derive(Serialize, JsonSchema)]
pub struct FileProcItem {
    pub owner: String,
    pub name: String,
    pub is_verb: bool,
    pub params: String,
    pub line_start: i64,
    pub line_end: i64,
    pub loc: i64,
}

#[derive(Serialize, JsonSchema)]
pub struct FileMacroItem {
    pub name: String,
    pub params: Option<String>,
    pub body: String,
    pub line: Option<i64>,
}

#[derive(Serialize, JsonSchema)]
pub struct FileOutline {
    pub file: String,
    pub truncated: bool,
    pub total: usize,
    pub shown: usize,
    pub types: Vec<(String, Option<i64>)>,
    pub procs: Vec<FileProcItem>,
    pub macros: Vec<FileMacroItem>,
}

pub fn cmd_file(conn: &Connection, opts: &QueryOpts, raw_path: &str) -> Result<String> {
    let norm = normalize_rel_path(raw_path);
    let file_row: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, rel_path FROM files WHERE rel_path = ?1",
            [&norm],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    let (file_id, rel_path) = match file_row {
        Some(pair) => pair,
        None => {
            let pat = format!("%/{}", escape_like(norm.trim_start_matches('/')));
            let mut stmt = conn.prepare(
                "SELECT id, rel_path FROM files
                 WHERE rel_path LIKE ?1 ESCAPE '\\'
                 ORDER BY length(rel_path), rel_path
                 LIMIT 10",
            )?;
            let matches: Vec<(i64, String)> = stmt
                .query_map([&pat], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            if matches.len() == 1 {
                matches.into_iter().next().unwrap()
            } else if matches.is_empty() {
                if opts.json {
                    return pack_json_items_with_meta::<()>(
                        Vec::new(),
                        Vec::new(),
                        vec![norm],
                        opts.max_tokens,
                    );
                }
                return Ok(format!("file not in index: {norm}\n"));
            } else {
                let candidates: Vec<String> = matches.into_iter().map(|(_, p)| p).collect();
                if opts.json {
                    return pack_json_items_with_meta::<()>(
                        Vec::new(),
                        vec![AmbiguousEntry {
                            target: norm,
                            candidates,
                        }],
                        Vec::new(),
                        opts.max_tokens,
                    );
                }
                let list = candidates
                    .into_iter()
                    .map(|p| format!("  {p}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                return Ok(format!("ambiguous file '{norm}'; candidates:\n{list}\n"));
            }
        }
    };

    let mut stmt_types =
        conn.prepare("SELECT path, line FROM types WHERE file_id = ?1 ORDER BY line, path")?;
    let types: Vec<(String, Option<i64>)> = stmt_types
        .query_map([file_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;

    let mut stmt_procs = conn.prepare(
        "SELECT owner_path, name, is_verb, params, line_start, line_end
         FROM procs WHERE file_id = ?1 ORDER BY line_start",
    )?;
    let procs: Vec<FileProcItem> = stmt_procs
        .query_map([file_id], |r| {
            let ls: i64 = r.get(4)?;
            let le: i64 = r.get(5)?;
            Ok(FileProcItem {
                owner: r.get(0)?,
                name: r.get(1)?,
                is_verb: r.get::<_, i64>(2)? != 0,
                params: r.get(3)?,
                line_start: ls,
                line_end: le,
                loc: (le - ls + 1).max(1),
            })
        })?
        .collect::<rusqlite::Result<_>>()?;

    let mut stmt_macros = conn
        .prepare("SELECT name, params, body, line FROM macros WHERE file_id = ?1 ORDER BY line")?;
    let macros: Vec<FileMacroItem> = stmt_macros
        .query_map([file_id], |r| {
            Ok(FileMacroItem {
                name: r.get(0)?,
                params: r.get(1)?,
                body: r.get(2)?,
                line: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;

    let total_items = macros.len() + types.len() + procs.len();

    if opts.json {
        if opts.max_tokens == 0 {
            let mut s = serde_json::to_string(&FileOutline {
                file: rel_path,
                truncated: false,
                total: total_items,
                shown: total_items,
                types,
                procs,
                macros,
            })?;
            s.push('\n');
            return Ok(s);
        }
        let empty = FileOutline {
            file: rel_path.clone(),
            truncated: false,
            total: total_items,
            shown: total_items,
            types: Vec::new(),
            procs: Vec::new(),
            macros: Vec::new(),
        };
        let mut used = estimate_tokens(&serde_json::to_string(&empty)?) + 2;
        let mut kept_macros = Vec::new();
        let mut kept_types = Vec::new();
        let mut kept_procs = Vec::new();
        let mut shown = 0usize;
        let mut truncated = false;

        for m in macros {
            let cost = estimate_tokens(&serde_json::to_string(&m)?) + 1;
            if shown > 0 && used + cost > opts.max_tokens {
                truncated = true;
                break;
            }
            used += cost;
            kept_macros.push(m);
            shown += 1;
        }
        if !truncated {
            for t in types {
                let cost = estimate_tokens(&serde_json::to_string(&t)?) + 1;
                if shown > 0 && used + cost > opts.max_tokens {
                    truncated = true;
                    break;
                }
                used += cost;
                kept_types.push(t);
                shown += 1;
            }
        }
        if !truncated {
            for p in procs {
                let cost = estimate_tokens(&serde_json::to_string(&p)?) + 1;
                if shown > 0 && used + cost > opts.max_tokens {
                    truncated = true;
                    break;
                }
                used += cost;
                kept_procs.push(p);
                shown += 1;
            }
        }

        let mut s = serde_json::to_string(&FileOutline {
            file: rel_path,
            truncated,
            total: total_items,
            shown,
            types: kept_types,
            procs: kept_procs,
            macros: kept_macros,
        })?;
        s.push('\n');
        return Ok(s);
    }

    let mut budget = TokenBudget::new(opts.max_tokens);
    budget.set_total(total_items);
    budget.push_header(&format!(
        "file: {rel_path} ({} types, {} procs, {} macros)\n",
        types.len(),
        procs.len(),
        macros.len()
    ));
    for m in macros {
        let p = m.params.map(|s| format!("({s})")).unwrap_or_default();
        let ln = m.line.map(|l| format!(":{l}")).unwrap_or_default();
        let line = format!("  macro {}{p} = {} [{ln}]\n", m.name, m.body);
        if !budget.try_push_item(&line) {
            return Ok(budget.finish("increase --max-tokens to view full file outline"));
        }
    }
    for (tp, ln) in types {
        let ln_str = ln.map(|l| format!(":{l}")).unwrap_or_default();
        let line = format!("  type  {tp}{ln_str}\n");
        if !budget.try_push_item(&line) {
            return Ok(budget.finish("increase --max-tokens to view full file outline"));
        }
    }
    for pr in procs {
        let kind = if pr.is_verb { "verb" } else { "proc" };
        let line = format!(
            "  {kind}  {}/{kind}/{}({})  {}-{} ({} loc)\n",
            display_owner(&pr.owner),
            pr.name,
            pr.params,
            pr.line_start,
            pr.line_end,
            pr.loc
        );
        if !budget.try_push_item(&line) {
            return Ok(budget.finish("increase --max-tokens to view full file outline"));
        }
    }
    Ok(budget.finish("increase --max-tokens to view full file outline"))
}

fn resolve_type_paths(conn: &Connection, target: &str) -> Result<Vec<String>> {
    let trimmed = target.trim();
    if trimmed.starts_with('/') {
        let exact: Option<String> = conn
            .query_row("SELECT path FROM types WHERE path = ?1", [trimmed], |r| {
                r.get(0)
            })
            .optional()?;
        if let Some(p) = exact {
            return Ok(vec![p]);
        }
    }
    // Exact basename or path-suffix match (`.../lidocaine`, `.../sub/item`)
    let mut stmt = conn.prepare(
        "SELECT path FROM types WHERE path LIKE ?1 ESCAPE '\\' ORDER BY length(path), path",
    )?;
    let suffix_pat = format!("%/{}", escape_like(trimmed.trim_start_matches('/')));
    let matches: Vec<String> = stmt
        .query_map([&suffix_pat], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if !matches.is_empty() {
        return Ok(matches);
    }
    // Fallback substring match
    let sub_pat = format!("%{}%", escape_like(trimmed));
    let mut stmt2 = conn.prepare(
        "SELECT path FROM types WHERE lower(path) LIKE lower(?1) ESCAPE '\\' ORDER BY length(path), path LIMIT 20",
    )?;
    let sub_matches: Vec<String> = stmt2
        .query_map([&sub_pat], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(sub_matches)
}

#[derive(Serialize, JsonSchema, Clone)]
pub struct VarEntry {
    pub name: String,
    pub owner: String,
    pub var_type: Option<String>,
    pub const_value: Option<String>,
    pub raw_expr: Option<String>,
    pub file: Option<String>,
    pub line: Option<i64>,
    pub is_decl: bool,
}

#[derive(Serialize, JsonSchema, Clone)]
pub struct TypeProcSummary {
    pub owner: String,
    pub name: String,
    pub is_verb: bool,
    pub params: String,
    pub file: String,
    pub line_start: i64,
    pub line_end: i64,
    pub override_count: usize,
}

#[derive(Serialize, JsonSchema)]
pub struct TypeReport {
    pub path: String,
    pub ancestors: Vec<String>,
    pub defined_at: Option<String>,
    pub override_files: Vec<String>,
    pub vars: Vec<VarEntry>,
    pub procs: Vec<TypeProcSummary>,
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_type(
    conn: &Connection,
    opts: &QueryOpts,
    targets: &[String],
    inherited: bool,
    include_root: bool,
    var_filter: &[String],
    no_vars: bool,
    no_procs: bool,
) -> Result<String> {
    let var_filter_set: Option<HashSet<&str>> = {
        let items: HashSet<&str> = var_filter
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        if items.is_empty() { None } else { Some(items) }
    };

    let mut reports = Vec::new();
    let mut disambig: Vec<AmbiguousEntry> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    let mut seen_paths: HashSet<String> = HashSet::new();
    let mut resolved_paths: Vec<String> = Vec::new();

    let mut subtree_stmt = conn.prepare(
        "SELECT path FROM types WHERE path = ?1 OR path LIKE ?2 ESCAPE '\\' ORDER BY path",
    )?;
    for t in targets {
        let trimmed = t.trim();
        if let Some(prefix) = trimmed.strip_suffix("/*")
            && prefix.starts_with('/')
        {
            let norm_prefix = prefix.trim_end_matches('/');
            let like_pat = format!("{}/%", escape_like(norm_prefix));
            let matches: Vec<String> = subtree_stmt
                .query_map(params![norm_prefix, like_pat], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            if matches.is_empty() {
                missing.push(t.clone());
            } else {
                for p in matches {
                    if seen_paths.insert(p.clone()) {
                        resolved_paths.push(p);
                    }
                }
            }
            continue;
        }
        let matches = resolve_type_paths(conn, t)?;
        if matches.is_empty() {
            missing.push(t.clone());
            continue;
        }
        if matches.len() > 1 {
            disambig.push(AmbiguousEntry {
                target: t.clone(),
                candidates: matches,
            });
            continue;
        }
        let p = matches.into_iter().next().unwrap();
        if seen_paths.insert(p.clone()) {
            resolved_paths.push(p);
        }
    }

    // Prepare statements once and cache per-type parent & own vars for batch wildcard queries.
    let mut parent_stmt = conn.prepare("SELECT parent_path FROM types WHERE path = ?1")?;
    let mut def_stmt = conn.prepare(
        "SELECT f.rel_path || ':' || t.line FROM types t JOIN files f ON t.file_id = f.id WHERE t.path = ?1",
    )?;
    let mut ov_stmt = conn.prepare(
        "SELECT f.rel_path, MIN(src.lo) as first_lo FROM (
            SELECT file_id, 0 AS lo FROM types WHERE path = ?1 AND file_id IS NOT NULL
            UNION ALL
            SELECT file_id, load_order AS lo FROM type_vars WHERE type_path = ?1 AND file_id IS NOT NULL
            UNION ALL
            SELECT decl_file_id AS file_id, 0 AS lo FROM type_vars WHERE type_path = ?1 AND decl_file_id IS NOT NULL AND (file_id IS NULL OR decl_file_id != file_id)
            UNION ALL
            SELECT file_id, load_order AS lo FROM procs WHERE owner_path = ?1
         ) src JOIN files f ON src.file_id = f.id
         GROUP BY f.rel_path
         ORDER BY first_lo, f.load_order",
    )?;
    let mut stmt_v = conn.prepare(
        "SELECT v.name, v.var_type, v.const_value, v.raw_expr, f.rel_path, v.line, v.is_decl
         FROM type_vars v LEFT JOIN files f ON v.file_id = f.id
         WHERE v.type_path = ?1
         ORDER BY v.load_order, v.id",
    )?;
    let mut stmt_p = conn.prepare(
        "SELECT p.name, p.is_verb, p.params, f.rel_path, p.line_start, p.line_end
         FROM procs p JOIN files f ON p.file_id = f.id
         WHERE p.owner_path = ?1
         ORDER BY p.override_index, p.load_order",
    )?;
    let mut parent_cache: HashMap<String, Option<String>> = HashMap::new();
    let mut own_vars_cache: HashMap<String, Vec<VarEntry>> = HashMap::new();

    for path in resolved_paths {
        // Collect ancestor chain [root-most ... self].
        let mut chain = Vec::new();
        let mut cur: Option<String> = Some(path.clone());
        while let Some(c) = cur {
            let parent = if let Some(cached) = parent_cache.get(&c) {
                cached.clone()
            } else {
                let fetched = parent_stmt
                    .query_row([&c], |r| r.get::<_, Option<String>>(0))
                    .optional()?
                    .flatten();
                parent_cache.insert(c.clone(), fetched.clone());
                fetched
            };
            chain.push(c);
            cur = parent;
        }
        chain.reverse();

        let defined_at: Option<String> = def_stmt.query_row([&path], |r| r.get(0)).optional()?;

        // Files touching this type (definition + var declarations/overrides + procs) ordered by load_order.
        let override_files: Vec<String> = ov_stmt
            .query_map([&path], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;

        let scope_paths: Vec<String> = if inherited {
            if include_root || path == "/datum" {
                chain.clone()
            } else {
                chain
                    .iter()
                    .filter(|p| p.as_str() != "/datum")
                    .cloned()
                    .collect()
            }
        } else {
            vec![path.clone()]
        };

        let mut vars_map: BTreeMap<String, VarEntry> = BTreeMap::new();
        if !no_vars {
            for sp in &scope_paths {
                let own_vars = if let Some(cached) = own_vars_cache.get(sp) {
                    cached
                } else {
                    let loaded: Vec<VarEntry> = stmt_v
                        .query_map([sp], |r| {
                            Ok(VarEntry {
                                name: r.get(0)?,
                                owner: sp.clone(),
                                var_type: r.get(1)?,
                                const_value: r.get(2)?,
                                raw_expr: r.get(3)?,
                                file: r.get(4)?,
                                line: r.get(5)?,
                                is_decl: r.get::<_, i64>(6)? != 0,
                            })
                        })?
                        .collect::<rusqlite::Result<_>>()?;
                    own_vars_cache.entry(sp.clone()).or_insert(loaded)
                };
                for entry in own_vars {
                    if var_filter_set
                        .as_ref()
                        .is_none_or(|set| set.contains(entry.name.as_str()))
                    {
                        vars_map.insert(entry.name.clone(), entry.clone());
                    }
                }
            }
        }

        let mut procs_map: BTreeMap<String, TypeProcSummary> = BTreeMap::new();
        if !no_procs {
            for sp in &scope_paths {
                let iter = stmt_p.query_map([sp], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)? != 0,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, i64>(5)?,
                    ))
                })?;
                for item in iter {
                    let (name, is_verb, params_str, file, ls, le) = item?;
                    let cnt = procs_map
                        .get(&name)
                        .map(|prev| prev.override_count + 1)
                        .unwrap_or(1);
                    procs_map.insert(
                        name.clone(),
                        TypeProcSummary {
                            owner: sp.clone(),
                            name,
                            is_verb,
                            params: params_str,
                            file,
                            line_start: ls,
                            line_end: le,
                            override_count: cnt,
                        },
                    );
                }
            }
        }

        reports.push(TypeReport {
            path,
            ancestors: chain,
            defined_at,
            override_files,
            vars: vars_map.into_values().collect(),
            procs: procs_map.into_values().collect(),
        });
    }

    if opts.json {
        return pack_json_items_with_meta(reports, disambig, missing, opts.max_tokens);
    }

    let total_items: usize = reports
        .iter()
        .map(|r| 1 + r.vars.len() + r.procs.len())
        .sum();
    let mut budget = TokenBudget::new(opts.max_tokens);
    budget.set_total(total_items);
    for entry in &disambig {
        let mut msg = format!("multiple types match '{}':\n", entry.target);
        for m in entry.candidates.iter().take(20) {
            msg.push_str(&format!("  {m}\n"));
        }
        budget.push_header(&msg);
    }
    if !missing.is_empty() {
        budget.push_header(&format!("type not found: {}\n", missing.join(", ")));
    }
    for (report_idx, rep) in reports.into_iter().enumerate() {
        let def_file = rep
            .defined_at
            .as_deref()
            .and_then(|d| d.rsplit_once(':').map(|(f, _)| f));
        let mut block = String::new();
        if report_idx > 0 {
            block.push('\n');
        }
        block.push_str(&format!("type {}\n", rep.path));
        if rep.ancestors.len() > 1 {
            block.push_str(&format!("  chain: {}\n", rep.ancestors.join(" -> ")));
        }
        if let Some(def) = &rep.defined_at {
            block.push_str(&format!("  def:   {def}\n"));
        }
        if !rep.override_files.is_empty() {
            block.push_str(&format!("  files: {}\n", rep.override_files.join(" -> ")));
        }
        if !budget.try_push_item(&block) {
            break;
        }
        for (var_idx, v) in rep.vars.into_iter().enumerate() {
            let val_str = match (&v.const_value, &v.raw_expr) {
                (Some(c), Some(raw)) if c != raw => format!("{c}  (expr: {raw})"),
                (Some(c), _) => c.clone(),
                (None, Some(raw)) => raw.clone(),
                (None, None) => "null".to_owned(),
            };
            let loc = match (&v.file, v.line) {
                (Some(f), Some(l)) if def_file == Some(f.as_str()) => format!(":{l}"),
                (Some(f), Some(l)) => format!("{f}:{l}"),
                _ => String::new(),
            };
            let owner_note = if inherited && v.owner != rep.path {
                format!(" via {}", v.owner)
            } else {
                String::new()
            };
            let prefix = if var_idx == 0 { "  vars:\n" } else { "" };
            let line = format!(
                "{prefix}    var {} = {}  [{}{}]\n",
                v.name, val_str, loc, owner_note
            );
            if !budget.try_push_item(&line) {
                return Ok(budget.finish("use --no-vars or --no-procs or increase --max-tokens"));
            }
        }
        for (proc_idx, p) in rep.procs.into_iter().enumerate() {
            let kind = if p.is_verb { "verb" } else { "proc" };
            let ov = if p.override_count > 1 {
                format!(", {} defs", p.override_count)
            } else {
                String::new()
            };
            let loc = if def_file == Some(p.file.as_str()) {
                format!(":{}-{}", p.line_start, p.line_end)
            } else {
                format!("{}:{}-{}", p.file, p.line_start, p.line_end)
            };
            let owner_note = if inherited && p.owner != rep.path {
                format!(" via {}", p.owner)
            } else {
                String::new()
            };
            let prefix = if proc_idx == 0 { "  procs:\n" } else { "" };
            let line = format!(
                "{prefix}    {kind} {}({})  [{}{}{}]\n",
                p.name, p.params, loc, ov, owner_note
            );
            if !budget.try_push_item(&line) {
                return Ok(budget.finish("use --no-vars or --no-procs or increase --max-tokens"));
            }
        }
    }

    Ok(budget.finish("use --no-vars / --no-procs or increase --max-tokens"))
}

fn is_zero(v: &usize) -> bool {
    *v == 0
}

#[derive(Serialize, JsonSchema)]
pub struct ProcOutputItem {
    pub owner: String,
    pub name: String,
    pub is_verb: bool,
    pub params: String,
    pub file: String,
    pub line_start: i64,
    pub line_end: i64,
    pub override_index: i64,
    pub has_parent_call: bool,
    pub parent_def: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    pub code: Option<String>,
    pub macros: Vec<MacroSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vars: Vec<ResolvedVar>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub omitted_macros: usize,
    #[serde(skip)]
    omitted_macro_names: Vec<String>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct ResolvedVar {
    pub symbol: String,
    pub owner_path: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub var_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub const_value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_expr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<i64>,
}

fn normalize_var_type_path(conn: &Connection, raw: &str) -> Option<String> {
    let mut s = raw.trim();
    loop {
        let rest = s
            .strip_prefix("static/")
            .or_else(|| s.strip_prefix("global/"))
            .or_else(|| s.strip_prefix("const/"))
            .or_else(|| s.strip_prefix("tmp/"))
            .or_else(|| s.strip_prefix("final/"));
        match rest {
            Some(r) => s = r,
            None => break,
        }
    }
    let trimmed = s.trim_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let candidate = format!("/{trimmed}");
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM types WHERE path = ?1 LIMIT 1",
            [&candidate],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    if exists.is_some() {
        Some(candidate)
    } else {
        None
    }
}

fn is_empty_default_var(const_value: Option<&str>, raw_expr: Option<&str>) -> bool {
    let cv = const_value.map(str::trim).filter(|s| !s.is_empty());
    let re = raw_expr.map(str::trim).filter(|s| !s.is_empty());
    let eff = match (cv, re) {
        (Some(c), _) => c,
        (None, Some(r)) => r,
        (None, None) => return true,
    };
    matches!(eff, "null" | "list()" | "\"\"" | "''")
}

fn format_var_value_part(v: &ResolvedVar) -> String {
    let cv = v
        .const_value
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let re = v
        .raw_expr
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match (cv, re) {
        (Some(c), Some(r)) if c != r => format!("{c}  (default, expr: {r})"),
        (Some(c), _) => format!("{c}  (default)"),
        (None, Some(r)) => format!("{r}  (default)"),
        (None, None) => "(default: unset)".to_owned(),
    }
}

fn format_var_footer_line(v: &ResolvedVar) -> String {
    let val = format_var_value_part(v);
    if v.const_value.is_some() || v.raw_expr.is_some() {
        format!("  {} = {val}\n", v.symbol)
    } else {
        format!("  {}  {val}\n", v.symbol)
    }
}

fn resolve_type_member_var(
    conn: &Connection,
    owner_path: &str,
    member: &str,
    symbol: String,
) -> Result<Option<ResolvedVar>> {
    let mut cur = owner_path.to_owned();
    let mut visited = HashSet::new();
    while !cur.is_empty() && visited.insert(cur.clone()) {
        let row: Option<ResolvedVar> = conn
            .query_row(
                "SELECT v.var_type, v.const_value, v.raw_expr, f.rel_path, v.line
                 FROM type_vars v LEFT JOIN files f ON v.file_id = f.id
                 WHERE v.type_path = ?1 AND v.name = ?2
                 ORDER BY v.load_order DESC
                 LIMIT 1",
                params![cur, member],
                |r| {
                    Ok(ResolvedVar {
                        symbol: symbol.clone(),
                        owner_path: cur.clone(),
                        name: member.to_owned(),
                        var_type: r.get(0)?,
                        const_value: r.get(1)?,
                        raw_expr: r.get(2)?,
                        file: r.get(3)?,
                        line: r.get(4)?,
                    })
                },
            )
            .optional()?;
        if let Some(rv) = row {
            return Ok(Some(rv));
        }
        let parent: Option<String> = conn
            .query_row(
                "SELECT parent_path FROM types WHERE path = ?1",
                [&cur],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        match parent {
            Some(p) if !p.is_empty() => cur = p,
            _ => break,
        }
    }
    Ok(None)
}

fn resolve_global_var_decl(conn: &Connection, name: &str) -> Result<Option<ResolvedVar>> {
    let row: Option<ResolvedVar> = conn
        .query_row(
            "SELECT v.var_type, v.const_value, v.raw_expr, f.rel_path, v.line
             FROM type_vars v LEFT JOIN files f ON v.file_id = f.id
             WHERE v.type_path = '' AND v.name = ?1
             ORDER BY v.load_order DESC
             LIMIT 1",
            [name],
            |r| {
                Ok(ResolvedVar {
                    symbol: name.to_owned(),
                    owner_path: String::new(),
                    name: name.to_owned(),
                    var_type: r.get(0)?,
                    const_value: r.get(1)?,
                    raw_expr: r.get(2)?,
                    file: r.get(3)?,
                    line: r.get(4)?,
                })
            },
        )
        .optional()?;
    Ok(row.map(|mut rv| {
        rv.var_type = rv
            .var_type
            .and_then(|s| normalize_var_type_path(conn, &s).or(Some(s)));
        rv
    }))
}

fn resolve_dotted_global_var(
    conn: &Connection,
    base: &str,
    member: &str,
) -> Result<Option<ResolvedVar>> {
    let raw_vt: Option<String> = conn
        .query_row(
            "SELECT var_type FROM type_vars
             WHERE type_path = '' AND name = ?1
             ORDER BY load_order DESC
             LIMIT 1",
            [base],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let Some(vt) = raw_vt else {
        return Ok(None);
    };
    let Some(type_path) = normalize_var_type_path(conn, &vt) else {
        return Ok(None);
    };
    resolve_type_member_var(conn, &type_path, member, format!("{base}.{member}"))
}

fn collect_footer_vars_from_texts<'a>(
    conn: &Connection,
    texts: impl IntoIterator<Item = &'a str>,
    seen: &mut HashSet<(String, String)>,
) -> Result<Vec<ResolvedVar>> {
    let mut out = Vec::new();
    for text in texts {
        for (base, member) in extract_candidate_dotted_vars(text) {
            if !seen.insert((base.clone(), member.clone())) {
                continue;
            }
            if let Some(rv) = resolve_dotted_global_var(conn, &base, &member)?
                && !is_empty_default_var(rv.const_value.as_deref(), rv.raw_expr.as_deref())
            {
                out.push(rv);
            }
        }
    }
    Ok(out)
}

#[derive(Serialize, JsonSchema, Clone)]
pub struct MacroSummary {
    pub name: String,
    pub params: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub file: Option<String>,
    pub line: Option<i64>,
}

#[derive(Clone)]
struct CachedMacro {
    name: String,
    params: Option<String>,
    body: String,
    file: Option<String>,
    line: Option<i64>,
}

#[derive(Clone)]
struct ProcRow {
    owner: String,
    name: String,
    is_verb: bool,
    params: String,
    file: String,
    line_start: i64,
    line_end: i64,
    override_index: i64,
    has_parent_call: bool,
}

fn find_ancestor_proc(
    conn: &Connection,
    start_owner: &str,
    proc_name: &str,
) -> Result<Option<ProcRow>> {
    let mut cur: Option<String> = conn
        .query_row(
            "SELECT parent_path FROM types WHERE path = ?1",
            [start_owner],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    while let Some(anc) = cur {
        let found: Option<ProcRow> = conn
            .query_row(
                "SELECT p.owner_path, p.name, p.is_verb, p.params, f.rel_path, p.line_start, p.line_end, p.override_index, p.has_parent_call
                 FROM procs p JOIN files f ON p.file_id = f.id
                 WHERE p.owner_path = ?1 AND p.name = ?2
                 ORDER BY p.override_index DESC LIMIT 1",
                params![anc, proc_name],
                |r| {
                    Ok(ProcRow {
                        owner: r.get(0)?,
                        name: r.get(1)?,
                        is_verb: r.get::<_, i64>(2)? != 0,
                        params: r.get(3)?,
                        file: r.get(4)?,
                        line_start: r.get(5)?,
                        line_end: r.get(6)?,
                        override_index: r.get(7)?,
                        has_parent_call: r.get::<_, i64>(8)? != 0,
                    })
                },
            )
            .optional()?;
        if found.is_some() {
            return Ok(found);
        }
        cur = conn
            .query_row(
                "SELECT parent_path FROM types WHERE path = ?1",
                [&anc],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
    }
    Ok(None)
}

fn find_immediate_parent_proc(conn: &Connection, pr: &ProcRow) -> Result<Option<ProcRow>> {
    // 1. Same owner earlier override (lower override_index).
    let same_owner: Option<ProcRow> = conn
        .query_row(
            "SELECT p.owner_path, p.name, p.is_verb, p.params, f.rel_path, p.line_start, p.line_end, p.override_index, p.has_parent_call
             FROM procs p JOIN files f ON p.file_id = f.id
             WHERE p.owner_path = ?1 AND p.name = ?2 AND p.override_index < ?3
             ORDER BY p.override_index DESC LIMIT 1",
            params![pr.owner, pr.name, pr.override_index],
            |r| {
                Ok(ProcRow {
                    owner: r.get(0)?,
                    name: r.get(1)?,
                    is_verb: r.get::<_, i64>(2)? != 0,
                    params: r.get(3)?,
                    file: r.get(4)?,
                    line_start: r.get(5)?,
                    line_end: r.get(6)?,
                    override_index: r.get(7)?,
                    has_parent_call: r.get::<_, i64>(8)? != 0,
                })
            },
        )
        .optional()?;
    if same_owner.is_some() {
        return Ok(same_owner);
    }

    // 2. Walk ancestor types.
    find_ancestor_proc(conn, &pr.owner, &pr.name)
}

const SMART_FN_MACRO_MAX_CHARS: usize = 40;
pub const MAX_NESTED_MACRO_DEPTH: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MacroDisposition {
    Full,
    SignatureOnly,
    Omit,
}

fn classify_macro(m: &CachedMacro, mode: MacroMode, proc_file: &str) -> MacroDisposition {
    match mode {
        MacroMode::None => MacroDisposition::Omit,
        MacroMode::All => MacroDisposition::Full,
        MacroMode::Smart => {
            if m.file.as_deref() == Some(proc_file) {
                return MacroDisposition::Full;
            }
            if m.params.is_some() {
                if m.body.chars().count() < SMART_FN_MACRO_MAX_CHARS {
                    return MacroDisposition::Full;
                } else {
                    return MacroDisposition::SignatureOnly;
                }
            }
            if is_pure_string_macro_body(&m.body) || is_bitmask_macro_body(&m.body) {
                return MacroDisposition::Omit;
            }
            MacroDisposition::Full
        }
    }
}

fn macro_param_names(params: Option<&str>) -> HashSet<&str> {
    let Some(raw) = params else {
        return HashSet::new();
    };
    raw.split(',')
        .map(|p| p.trim().trim_end_matches("...").trim())
        .filter(|p| !p.is_empty())
        .collect()
}

fn load_macros_into_cache(
    conn: &Connection,
    candidates: &[(String, bool)],
    cache: &mut HashMap<String, Option<CachedMacro>>,
) -> Result<usize> {
    let mut missing: Vec<String> = Vec::new();
    let mut seen_missing: HashSet<String> = HashSet::new();
    for (name, _) in candidates {
        if !cache.contains_key(name) && seen_missing.insert(name.clone()) {
            missing.push(name.clone());
        }
    }

    let mut loaded = 0usize;
    if !missing.is_empty() {
        for chunk in missing.chunks(200) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT m.name, m.params, m.body, f.rel_path, m.line
                 FROM macros m LEFT JOIN files f ON m.file_id = f.id
                 WHERE m.name IN ({placeholders})
                 ORDER BY m.load_order"
            );
            let mut stmt = conn.prepare(&sql)?;
            let bind_vals: Vec<Value> = chunk.iter().cloned().map(Value::from).collect();
            let iter = stmt.query_map(rusqlite::params_from_iter(bind_vals), |r| {
                Ok(CachedMacro {
                    name: r.get(0)?,
                    params: r.get(1)?,
                    body: r.get(2)?,
                    file: r.get(3)?,
                    line: r.get(4)?,
                })
            })?;
            for item in iter {
                let ms = item?;
                loaded += 1;
                cache.insert(ms.name.clone(), Some(ms));
            }
            for name in chunk {
                cache.entry(name.clone()).or_insert(None);
            }
        }
    }
    Ok(loaded)
}

#[allow(clippy::too_many_arguments)]
fn resolve_macros_recursive(
    conn: &Connection,
    candidates: &[(String, bool)],
    macro_mode: MacroMode,
    proc_file: &str,
    depth: usize,
    max_depth: usize,
    cache: &mut HashMap<String, Option<CachedMacro>>,
    seen: &mut HashSet<String>,
    out: &mut Vec<MacroSummary>,
    omitted: &mut Vec<String>,
) -> Result<usize> {
    if candidates.is_empty() {
        return Ok(0);
    }
    let mut loaded = load_macros_into_cache(conn, candidates, cache)?;

    for (name, followed_by_paren) in candidates {
        let Some(cached) = cache.get(name).and_then(|opt| opt.as_ref()).cloned() else {
            continue;
        };
        let is_fn = cached.params.is_some();
        if is_fn != *followed_by_paren || !seen.insert(cached.name.clone()) {
            continue;
        }
        match classify_macro(&cached, macro_mode, proc_file) {
            MacroDisposition::Omit => {
                omitted.push(cached.name);
            }
            MacroDisposition::SignatureOnly => {
                out.push(MacroSummary {
                    name: cached.name,
                    params: cached.params,
                    body: None,
                    file: cached.file,
                    line: cached.line,
                });
            }
            MacroDisposition::Full => {
                let body_for_nested = cached.body.clone();
                let params_for_nested = cached.params.clone();
                out.push(MacroSummary {
                    name: cached.name,
                    params: cached.params,
                    body: Some(cached.body),
                    file: cached.file,
                    line: cached.line,
                });
                if depth < max_depth {
                    let param_names = macro_param_names(params_for_nested.as_deref());
                    let nested: Vec<(String, bool)> =
                        extract_candidate_macro_idents(&body_for_nested)
                            .into_iter()
                            .filter(|(ident, _)| {
                                !param_names.contains(ident.as_str())
                                    && !seen.contains(ident.as_str())
                            })
                            .collect();
                    loaded += resolve_macros_recursive(
                        conn,
                        &nested,
                        macro_mode,
                        proc_file,
                        depth + 1,
                        max_depth,
                        cache,
                        seen,
                        out,
                        omitted,
                    )?;
                }
            }
        }
    }
    Ok(loaded)
}

fn fetch_macros_on_demand(
    conn: &Connection,
    candidates: &[(String, bool)],
    macro_mode: MacroMode,
    proc_file: &str,
    cache: &mut HashMap<String, Option<CachedMacro>>,
) -> Result<(Vec<MacroSummary>, Vec<String>, usize)> {
    if macro_mode == MacroMode::None {
        return Ok((Vec::new(), Vec::new(), 0));
    }
    let mut used = Vec::new();
    let mut omitted = Vec::new();
    let mut seen = HashSet::new();
    let loaded = resolve_macros_recursive(
        conn,
        candidates,
        macro_mode,
        proc_file,
        0,
        MAX_NESTED_MACRO_DEPTH,
        cache,
        &mut seen,
        &mut used,
        &mut omitted,
    )?;
    Ok((used, omitted, loaded))
}

fn format_omitted_macros_hint(omitted_count: usize, has_sig_only: bool) -> Option<String> {
    if omitted_count > 0 {
        let noun = if omitted_count == 1 {
            "macro"
        } else {
            "macros"
        };
        Some(format!(
            "  [{omitted_count} {noun} omitted (strings/bitmasks); use `dm-index macro <NAME>`]\n"
        ))
    } else if has_sig_only {
        Some("  [... omitted; use `dm-index macro <NAME>`]\n".to_owned())
    } else {
        None
    }
}

fn format_macro_line(m: &MacroSummary) -> String {
    let p = m
        .params
        .as_deref()
        .map(|s| format!("({s})"))
        .unwrap_or_default();
    match &m.body {
        Some(body) => format!("  {}{p} = {body}\n", m.name),
        None => format!("  {}{p} = ...\n", m.name),
    }
}

#[derive(Debug, Default)]
#[allow(dead_code)]
struct ProcExecStats {
    macros_loaded: usize,
    procs_sliced: usize,
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_proc(
    conn: &Connection,
    opts: &QueryOpts,
    targets: &[String],
    owner_filter: Option<&str>,
    file_filter: Option<&str>,
    code: bool,
    include_hash: bool,
    with_parents: bool,
    macro_mode: MacroMode,
    keep_comments: bool,
    no_fold: bool,
) -> Result<String> {
    let (out, _stats) = cmd_proc_inner(
        conn,
        opts,
        targets,
        owner_filter,
        file_filter,
        code,
        include_hash,
        with_parents,
        macro_mode,
        keep_comments,
        no_fold,
    )?;
    Ok(out)
}

enum OwnerFilter {
    Exact(String),
    Subtree(String),
    Substring(String),
}

impl OwnerFilter {
    fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        if let Some(prefix) = trimmed.strip_suffix("/*")
            && prefix.starts_with('/')
        {
            return Self::Subtree(prefix.trim_end_matches('/').to_owned());
        }
        if trimmed.starts_with('/') {
            return Self::Exact(trimmed.trim_end_matches('/').to_owned());
        }
        Self::Substring(trimmed.to_lowercase())
    }

    fn matches(&self, owner: &str) -> bool {
        match self {
            Self::Exact(exact) => owner == exact,
            Self::Subtree(prefix) => {
                owner == prefix
                    || (owner.starts_with(prefix.as_str())
                        && owner.as_bytes().get(prefix.len()) == Some(&b'/'))
            }
            Self::Substring(sub) => owner.to_lowercase().contains(sub),
        }
    }

    fn exact_path(&self) -> Option<&str> {
        match self {
            Self::Exact(exact) => Some(exact.as_str()),
            _ => None,
        }
    }
}

struct InheritedProcHint {
    requested_owner: String,
    resolved: ProcRow,
}

#[allow(clippy::too_many_arguments)]
fn cmd_proc_inner(
    conn: &Connection,
    opts: &QueryOpts,
    targets: &[String],
    owner_filter: Option<&str>,
    file_filter: Option<&str>,
    code: bool,
    include_hash: bool,
    with_parents: bool,
    macro_mode: MacroMode,
    keep_comments: bool,
    no_fold: bool,
) -> Result<(String, ProcExecStats)> {
    let mut stats = ProcExecStats::default();
    let owner_matcher = owner_filter.map(OwnerFilter::parse);
    let file_sub = file_filter.map(normalize_rel_path);

    let mut rows: Vec<ProcRow> = Vec::new();
    let mut seen: HashSet<(String, String, String, i64)> = HashSet::new();
    let mut inherited_hints: Vec<InheritedProcHint> = Vec::new();
    let mut seen_hints: HashSet<(String, String)> = HashSet::new();

    for target in targets {
        let trimmed = target.trim();
        let (explicit_owner, proc_name) = if let Some((o, n)) = trimmed.rsplit_once("/proc/") {
            (Some(o.to_owned()), n.to_owned())
        } else if let Some((o, n)) = trimmed.rsplit_once("/verb/") {
            (Some(o.to_owned()), n.to_owned())
        } else if trimmed.starts_with('/')
            && let Some((o, n)) = trimmed.rsplit_once('/')
            && !n.is_empty()
        {
            (Some(o.to_owned()), n.to_owned())
        } else {
            (None, trimmed.to_owned())
        };

        let mut stmt = conn.prepare(
            "SELECT p.owner_path, p.name, p.is_verb, p.params, f.rel_path, p.line_start, p.line_end, p.override_index, p.has_parent_call
             FROM procs p JOIN files f ON p.file_id = f.id
             WHERE p.name = ?1
             ORDER BY p.owner_path, p.override_index DESC, p.load_order DESC",
        )?;
        let iter = stmt.query_map([&proc_name], |r| {
            Ok(ProcRow {
                owner: r.get(0)?,
                name: r.get(1)?,
                is_verb: r.get::<_, i64>(2)? != 0,
                params: r.get(3)?,
                file: r.get(4)?,
                line_start: r.get(5)?,
                line_end: r.get(6)?,
                override_index: r.get(7)?,
                has_parent_call: r.get::<_, i64>(8)? != 0,
            })
        })?;
        let mut matched_target = false;
        for item in iter {
            let pr = item?;
            if let Some(ref eo) = explicit_owner
                && pr.owner != *eo
            {
                continue;
            }
            if let Some(ref om) = owner_matcher
                && !om.matches(&pr.owner)
            {
                continue;
            }
            if let Some(ref fs) = file_sub
                && !pr.file.contains(fs)
            {
                continue;
            }
            matched_target = true;
            if seen.insert((
                pr.owner.clone(),
                pr.name.clone(),
                pr.file.clone(),
                pr.line_start,
            )) {
                rows.push(pr);
            }
        }
        if !matched_target {
            let exact_owner = explicit_owner
                .as_deref()
                .or_else(|| owner_matcher.as_ref().and_then(OwnerFilter::exact_path));
            if let Some(eo) = exact_owner
                && !eo.is_empty()
                && seen_hints.insert((eo.to_owned(), proc_name.clone()))
                && let Some(anc) = find_ancestor_proc(conn, eo, &proc_name)?
                && file_sub.as_ref().is_none_or(|fs| anc.file.contains(fs))
            {
                inherited_hints.push(InheritedProcHint {
                    requested_owner: eo.to_owned(),
                    resolved: anc,
                });
            }
        }
    }

    if rows.is_empty() {
        if opts.json {
            let out = pack_json_items_with_meta::<ProcOutputItem>(
                Vec::new(),
                Vec::new(),
                targets.to_vec(),
                opts.max_tokens,
            )?;
            return Ok((out, stats));
        }
        if !inherited_hints.is_empty() {
            let mut msg = String::new();
            for h in &inherited_hints {
                let kind = if h.resolved.is_verb { "verb" } else { "proc" };
                msg.push_str(&format!(
                    "inherited: {}/{kind}/{} -> {}/{kind}/{} [{}:{}-{}]\n",
                    h.requested_owner,
                    h.resolved.name,
                    display_owner(&h.resolved.owner),
                    h.resolved.name,
                    h.resolved.file,
                    h.resolved.line_start,
                    h.resolved.line_end
                ));
            }
            return Ok((msg, stats));
        }
        return Ok((
            format!("no procs found for {}\n", targets.join(", ")),
            stats,
        ));
    }

    // If --with-parents, walk parent chain for each matched proc (latest override first).
    if with_parents {
        let mut expanded = Vec::new();
        let mut exp_seen = HashSet::new();
        for pr in rows {
            let mut chain = Vec::new();
            let mut cur = Some(pr);
            let mut guard = 0usize;
            while let Some(node) = cur {
                let next = if node.has_parent_call && guard < 16 {
                    guard += 1;
                    find_immediate_parent_proc(conn, &node)?
                } else {
                    None
                };
                chain.push(node);
                cur = next;
            }
            for item in chain {
                let k = (
                    item.owner.clone(),
                    item.name.clone(),
                    item.file.clone(),
                    item.line_start,
                );
                if exp_seen.insert(k) {
                    expanded.push(item);
                }
            }
        }
        rows = expanded;
    }

    let want_code = code || with_parents;
    let total_rows = rows.len();
    let mut macro_cache: HashMap<String, Option<CachedMacro>> = HashMap::new();
    let mut file_cache: HashMap<String, Vec<String>> = HashMap::new();

    if opts.json {
        let mut outputs = Vec::new();
        let mut used = 40usize;
        let mut truncated = false;
        for pr in rows {
            let item = build_proc_output_item(
                conn,
                opts,
                pr,
                want_code,
                include_hash,
                macro_mode,
                keep_comments,
                no_fold,
                &mut macro_cache,
                &mut file_cache,
                &mut stats,
            )?;
            if opts.max_tokens > 0 {
                let cost = estimate_tokens(&serde_json::to_string(&item)?) + 1;
                if !outputs.is_empty() && used + cost > opts.max_tokens {
                    truncated = true;
                    break;
                }
                used += cost;
            }
            outputs.push(item);
        }
        let env = JsonEnvelope {
            truncated,
            total: total_rows,
            shown: outputs.len(),
            items: outputs,
            ambiguous: Vec::new(),
            missing: Vec::new(),
        };
        let mut s = serde_json::to_string(&env)?;
        s.push('\n');
        return Ok((s, stats));
    }

    let mut budget = TokenBudget::new(opts.max_tokens);
    budget.set_total(total_rows);
    for h in &inherited_hints {
        let kind = if h.resolved.is_verb { "verb" } else { "proc" };
        budget.push_header(&format!(
            "inherited: {}/{kind}/{} -> {}/{kind}/{} [{}:{}-{}]\n",
            h.requested_owner,
            h.resolved.name,
            display_owner(&h.resolved.owner),
            h.resolved.name,
            h.resolved.file,
            h.resolved.line_start,
            h.resolved.line_end
        ));
    }
    let mut merged_macros: Vec<MacroSummary> = Vec::new();
    let mut merged_macro_idx: HashMap<String, usize> = HashMap::new();
    let mut merged_omitted: HashSet<String> = HashSet::new();
    let mut merged_vars: Vec<ResolvedVar> = Vec::new();
    let mut merged_var_seen: HashSet<String> = HashSet::new();
    let mut reserved_macro_tokens = 0usize;

    for pr in rows {
        let item = build_proc_output_item(
            conn,
            opts,
            pr,
            want_code,
            include_hash,
            macro_mode,
            keep_comments,
            no_fold,
            &mut macro_cache,
            &mut file_cache,
            &mut stats,
        )?;
        let kind = if item.is_verb { "verb" } else { "proc" };
        let ov_tag = if item.override_index > 0 {
            format!(" [override #{}]", item.override_index)
        } else {
            String::new()
        };
        let hash_tag = item
            .hash
            .as_deref()
            .map(|h| format!("  [{h}]"))
            .unwrap_or_default();
        let header_prefix = if item.code.is_some() { "=== " } else { "" };
        let mut block = format!(
            "{header_prefix}{}/{kind}/{}({})  [{}:{}-{}]{ov_tag}{hash_tag}\n",
            display_owner(&item.owner),
            item.name,
            item.params,
            item.file,
            item.line_start,
            item.line_end,
        );
        if let Some(pdef) = &item.parent_def {
            block.push_str(&format!("  ..() -> {pdef}\n"));
        }
        if let Some(code_str) = &item.code {
            block.push('\n');
            block.push_str(code_str);
            if !code_str.ends_with('\n') {
                block.push('\n');
            }
            block.push('\n');
        }

        let had_section = !merged_macros.is_empty() || !merged_omitted.is_empty();
        let old_hint_cost = format_omitted_macros_hint(
            merged_omitted.len(),
            merged_macros.iter().any(|m| m.body.is_none()),
        )
        .map(|s| estimate_tokens(&s))
        .unwrap_or(0);

        let mut extra_macro_tokens = 0usize;
        let mut adds_sig_only = false;
        let mut new_omitted_count = 0usize;
        if !item.macros.is_empty() || !item.omitted_macro_names.is_empty() {
            if !had_section {
                extra_macro_tokens += estimate_tokens("[macros]\n");
            }
            for m in &item.macros {
                match merged_macro_idx.get(&m.name) {
                    None => {
                        extra_macro_tokens += estimate_tokens(&format_macro_line(m));
                        if m.body.is_none() {
                            adds_sig_only = true;
                        }
                    }
                    Some(&idx) if merged_macros[idx].body.is_none() && m.body.is_some() => {
                        let old_cost = estimate_tokens(&format_macro_line(&merged_macros[idx]));
                        let new_cost = estimate_tokens(&format_macro_line(m));
                        extra_macro_tokens += new_cost.saturating_sub(old_cost);
                    }
                    Some(_) => {}
                }
            }
            for name in &item.omitted_macro_names {
                if !merged_macro_idx.contains_key(name) && !merged_omitted.contains(name) {
                    new_omitted_count += 1;
                }
            }
            let new_hint_cost = format_omitted_macros_hint(
                merged_omitted.len() + new_omitted_count,
                merged_macros.iter().any(|m| m.body.is_none()) || adds_sig_only,
            )
            .map(|s| estimate_tokens(&s))
            .unwrap_or(0);
            extra_macro_tokens += new_hint_cost.saturating_sub(old_hint_cost);
        }
        if !item.vars.is_empty() {
            if merged_vars.is_empty() {
                extra_macro_tokens += estimate_tokens("[vars]\n");
            }
            for v in &item.vars {
                if !merged_var_seen.contains(&v.symbol) {
                    extra_macro_tokens += estimate_tokens(&format_var_footer_line(v));
                }
            }
        }

        if opts.max_tokens > 0
            && budget.shown > 0
            && budget.used_tokens
                + reserved_macro_tokens
                + estimate_tokens(&block)
                + extra_macro_tokens
                > opts.max_tokens
        {
            budget.truncated = true;
            break;
        }
        if !budget.try_push_item(&block) {
            break;
        }
        for m in item.macros {
            merged_omitted.remove(&m.name);
            match merged_macro_idx.get(&m.name).copied() {
                None => {
                    let idx = merged_macros.len();
                    merged_macro_idx.insert(m.name.clone(), idx);
                    merged_macros.push(m);
                }
                Some(idx) if merged_macros[idx].body.is_none() && m.body.is_some() => {
                    merged_macros[idx] = m;
                }
                Some(_) => {}
            }
        }
        for name in item.omitted_macro_names {
            if !merged_macro_idx.contains_key(&name) {
                merged_omitted.insert(name);
            }
        }
        for v in item.vars {
            if merged_var_seen.insert(v.symbol.clone()) {
                merged_vars.push(v);
            }
        }
        reserved_macro_tokens += extra_macro_tokens;
    }

    if !merged_macros.is_empty() || !merged_omitted.is_empty() {
        budget.push_raw("[macros]\n");
        for m in &merged_macros {
            budget.push_raw(&format_macro_line(m));
        }
        if let Some(hint) = format_omitted_macros_hint(
            merged_omitted.len(),
            merged_macros.iter().any(|m| m.body.is_none()),
        ) {
            budget.push_raw(&hint);
        }
    }
    if !merged_vars.is_empty() {
        budget.push_raw("[vars]\n");
        for v in &merged_vars {
            budget.push_raw(&format_var_footer_line(v));
        }
    }

    Ok((
        budget.finish("narrow with --owner <path> or --file <substr>, or omit --code"),
        stats,
    ))
}

#[allow(clippy::too_many_arguments)]
fn build_proc_output_item(
    conn: &Connection,
    opts: &QueryOpts,
    pr: ProcRow,
    want_code: bool,
    include_hash: bool,
    macro_mode: MacroMode,
    keep_comments: bool,
    no_fold: bool,
    macro_cache: &mut HashMap<String, Option<CachedMacro>>,
    file_cache: &mut HashMap<String, Vec<String>>,
    stats: &mut ProcExecStats,
) -> Result<ProcOutputItem> {
    let parent_def = if pr.has_parent_call {
        find_immediate_parent_proc(conn, &pr)?.map(|p| {
            let kind = if p.is_verb { "verb" } else { "proc" };
            format!(
                "{}/{kind}/{} [{}:{}-{}]",
                display_owner(&p.owner),
                p.name,
                p.file,
                p.line_start,
                p.line_end
            )
        })
    } else {
        None
    };

    let mut effective_line_end = pr.line_end;
    let (hash, sliced, macros_used, omitted_names) = if want_code || include_hash {
        if !file_cache.contains_key(&pr.file)
            && let Ok(lines) = read_source_lines(opts.root, &pr.file)
        {
            file_cache.insert(pr.file.clone(), lines);
        }
        if let Some(lines) = file_cache.get(&pr.file) {
            stats.procs_sliced += 1;
            let expanded_end =
                expand_unclosed_call_end_line(lines, pr.line_start as usize, pr.line_end as usize);
            effective_line_end = expanded_end as i64;
            let code_str = slice_proc_code(
                lines,
                pr.line_start as usize,
                expanded_end,
                keep_comments,
                no_fold,
                opts.fold_macros,
            );
            let proc_hash = include_hash.then(|| hash_proc_code(&code_str));
            if want_code {
                let (used, omitted) = if macro_mode != MacroMode::None {
                    let candidates = extract_candidate_macro_idents(&code_str);
                    let (u, o, loaded) = fetch_macros_on_demand(
                        conn,
                        &candidates,
                        macro_mode,
                        &pr.file,
                        macro_cache,
                    )?;
                    stats.macros_loaded += loaded;
                    (u, o)
                } else {
                    (Vec::new(), Vec::new())
                };
                (proc_hash, Some(code_str), used, omitted)
            } else {
                (proc_hash, None, Vec::new(), Vec::new())
            }
        } else {
            (None, None, Vec::new(), Vec::new())
        }
    } else {
        (None, None, Vec::new(), Vec::new())
    };

    let vars_used = if let Some(ref code_str) = sliced {
        let mut seen_vars = HashSet::new();
        let mut texts: Vec<&str> = vec![code_str.as_str()];
        for m in &macros_used {
            if let Some(body) = m.body.as_deref() {
                texts.push(body);
            }
        }
        collect_footer_vars_from_texts(conn, texts, &mut seen_vars)?
    } else {
        Vec::new()
    };

    let omitted_macros = omitted_names.len();
    Ok(ProcOutputItem {
        owner: pr.owner,
        name: pr.name,
        is_verb: pr.is_verb,
        params: pr.params,
        file: pr.file,
        line_start: pr.line_start,
        line_end: effective_line_end,
        override_index: pr.override_index,
        has_parent_call: pr.has_parent_call,
        parent_def,
        hash,
        code: sliced,
        macros: macros_used,
        vars: vars_used,
        omitted_macros,
        omitted_macro_names: omitted_names,
    })
}

#[derive(Serialize, JsonSchema)]
pub struct MacroOut {
    pub name: String,
    pub params: Option<String>,
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eval_value: Option<MacroEvalValue>,
    pub file: Option<String>,
    pub line: Option<i64>,
}

#[derive(Serialize, JsonSchema)]
pub struct MacroJsonEnvelope {
    pub truncated: bool,
    pub total: usize,
    pub shown: usize,
    pub items: Vec<MacroOut>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expanded: Vec<MacroSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vars: Vec<ResolvedVar>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
}

pub fn cmd_macro(
    conn: &Connection,
    opts: &QueryOpts,
    names: &[String],
    depth: usize,
) -> Result<String> {
    let mut out = Vec::new();
    let mut missing = Vec::new();
    let mut seen_ids: HashSet<i64> = HashSet::new();
    let mut stmt_exact = conn.prepare(
        "SELECT m.id, m.name, m.params, m.body, f.rel_path, m.line
         FROM macros m LEFT JOIN files f ON m.file_id = f.id
         WHERE m.name = ?1
         ORDER BY m.load_order",
    )?;
    let mut stmt_like = conn.prepare(
        "SELECT m.id, m.name, m.params, m.body, f.rel_path, m.line
         FROM macros m LEFT JOIN files f ON m.file_id = f.id
         WHERE m.name LIKE ?1 ESCAPE '\\'
         ORDER BY m.name, m.load_order",
    )?;
    for n in names {
        let trimmed = n.trim();
        let rows: Vec<(i64, MacroOut)> = if trimmed.contains('*') {
            let pat = trimmed
                .split('*')
                .map(escape_like)
                .collect::<Vec<_>>()
                .join("%");
            stmt_like
                .query_map([pat], |r| {
                    Ok((
                        r.get(0)?,
                        MacroOut {
                            name: r.get(1)?,
                            params: r.get(2)?,
                            body: r.get(3)?,
                            eval_value: None,
                            file: r.get(4)?,
                            line: r.get(5)?,
                        },
                    ))
                })?
                .collect::<rusqlite::Result<_>>()?
        } else {
            stmt_exact
                .query_map([trimmed], |r| {
                    Ok((
                        r.get(0)?,
                        MacroOut {
                            name: r.get(1)?,
                            params: r.get(2)?,
                            body: r.get(3)?,
                            eval_value: None,
                            file: r.get(4)?,
                            line: r.get(5)?,
                        },
                    ))
                })?
                .collect::<rusqlite::Result<_>>()?
        };
        if rows.is_empty() {
            missing.push(n.clone());
        } else {
            for (id, item) in rows {
                if seen_ids.insert(id) {
                    out.push(item);
                }
            }
        }
    }

    // Statically evaluate object-like macros with a memoized SQLite lookup.
    if !out.is_empty() {
        let mut stmt_lookup = conn.prepare(
            "SELECT body FROM macros WHERE name = ?1 AND params IS NULL ORDER BY load_order DESC LIMIT 1",
        )?;
        let mut body_cache: HashMap<String, Option<String>> = HashMap::new();
        let mut lookup = |macro_name: &str| -> Option<String> {
            if let Some(cached) = body_cache.get(macro_name) {
                return cached.clone();
            }
            let fetched = stmt_lookup
                .query_row([macro_name], |r| r.get::<_, String>(0))
                .optional()
                .ok()
                .flatten();
            body_cache.insert(macro_name.to_owned(), fetched.clone());
            fetched
        };
        for m in &mut out {
            if m.params.is_none() {
                m.eval_value = eval_macro_expr(&m.body, &mut lookup);
            }
        }
    }

    let mut expanded = Vec::new();
    if depth > 0 && !out.is_empty() {
        let mut seen: HashSet<String> = out.iter().map(|m| m.name.clone()).collect();
        let mut nested_candidates = Vec::new();
        for m in &out {
            let param_names = macro_param_names(m.params.as_deref());
            for (ident, is_call) in extract_candidate_macro_idents(&m.body) {
                if !param_names.contains(ident.as_str()) && !seen.contains(ident.as_str()) {
                    nested_candidates.push((ident, is_call));
                }
            }
        }
        if !nested_candidates.is_empty() {
            let mut cache = HashMap::new();
            let mut omitted = Vec::new();
            resolve_macros_recursive(
                conn,
                &nested_candidates,
                MacroMode::All,
                "",
                1,
                depth,
                &mut cache,
                &mut seen,
                &mut expanded,
                &mut omitted,
            )?;
        }
    }

    let mut vars = Vec::new();
    if !out.is_empty() {
        let mut seen_vars = HashSet::new();
        let mut texts: Vec<&str> = out.iter().map(|m| m.body.as_str()).collect();
        for m in &expanded {
            if let Some(body) = m.body.as_deref() {
                texts.push(body);
            }
        }
        vars = collect_footer_vars_from_texts(conn, texts, &mut seen_vars)?;
    }

    if opts.json {
        let total = out.len();
        let mut s = if opts.max_tokens == 0 {
            serde_json::to_string(&MacroJsonEnvelope {
                truncated: false,
                total,
                shown: total,
                items: out,
                expanded,
                vars,
                missing,
            })?
        } else {
            let empty_env = MacroJsonEnvelope {
                truncated: false,
                total,
                shown: total,
                items: Vec::new(),
                expanded: Vec::new(),
                vars: Vec::new(),
                missing: missing.clone(),
            };
            let overhead = estimate_tokens(&serde_json::to_string(&empty_env)?) + 2;
            let mut kept_items = Vec::new();
            let mut used = overhead;
            let mut truncated = false;
            for item in out {
                let ser = serde_json::to_string(&item)?;
                let cost = estimate_tokens(&ser) + 1;
                if !kept_items.is_empty() && used + cost > opts.max_tokens {
                    truncated = true;
                    break;
                }
                used += cost;
                kept_items.push(item);
            }
            let mut kept_expanded = Vec::new();
            if !truncated {
                for exp in expanded {
                    let ser = serde_json::to_string(&exp)?;
                    let cost = estimate_tokens(&ser) + 1;
                    if used + cost > opts.max_tokens {
                        truncated = true;
                        break;
                    }
                    used += cost;
                    kept_expanded.push(exp);
                }
            }
            let mut kept_vars = Vec::new();
            if !truncated {
                for rv in vars {
                    let ser = serde_json::to_string(&rv)?;
                    let cost = estimate_tokens(&ser) + 1;
                    if used + cost > opts.max_tokens {
                        truncated = true;
                        break;
                    }
                    used += cost;
                    kept_vars.push(rv);
                }
            }
            serde_json::to_string(&MacroJsonEnvelope {
                truncated,
                total,
                shown: kept_items.len(),
                items: kept_items,
                expanded: kept_expanded,
                vars: kept_vars,
                missing,
            })?
        };
        s.push('\n');
        return Ok(s);
    }

    let total_out = out.len();
    let mut budget = TokenBudget::new(opts.max_tokens);
    budget.set_total(total_out);
    for m in out {
        let p = m.params.map(|s| format!("({s})")).unwrap_or_default();
        let loc = match (m.file, m.line) {
            (Some(f), Some(l)) => format!("{f}:{l}"),
            _ => "(unknown)".to_owned(),
        };
        let eval_note = match &m.eval_value {
            Some(v) => {
                let formatted = v.to_string();
                if m.body.trim() == formatted {
                    String::new()
                } else {
                    format!("  (= {formatted})")
                }
            }
            None => String::new(),
        };
        let line = format!("{}{p} = {}{eval_note}  [{loc}]\n", m.name, m.body);
        if !budget.try_push_item(&line) {
            break;
        }
    }
    if !missing.is_empty() {
        budget.push_raw(&format!("not found: {}\n", missing.join(", ")));
    }
    if !expanded.is_empty() {
        let mut header_pushed = false;
        let header = "\n[macros]\n";
        let header_cost = estimate_tokens(header);
        for m in &expanded {
            let line = format_macro_line(m);
            let cost = estimate_tokens(&line);
            let needed = if header_pushed {
                cost
            } else {
                header_cost + cost
            };
            if opts.max_tokens > 0 && budget.used_tokens + needed > opts.max_tokens {
                break;
            }
            if !header_pushed {
                budget.push_raw(header);
                header_pushed = true;
            }
            budget.push_raw(&line);
        }
    }
    if !vars.is_empty() {
        let mut header_pushed = false;
        let header = if !expanded.is_empty() {
            "[vars]\n"
        } else {
            "\n[vars]\n"
        };
        let header_cost = estimate_tokens(header);
        for v in &vars {
            let line = format_var_footer_line(v);
            let cost = estimate_tokens(&line);
            let needed = if header_pushed {
                cost
            } else {
                header_cost + cost
            };
            if opts.max_tokens > 0 && budget.used_tokens + needed > opts.max_tokens {
                break;
            }
            if !header_pushed {
                budget.push_raw(header);
                header_pushed = true;
            }
            budget.push_raw(&line);
        }
    }
    Ok(budget.finish("increase --max-tokens or query fewer macros"))
}

#[derive(Serialize, JsonSchema)]
#[allow(dead_code)]
pub enum GetVarKind {
    #[serde(rename = "var")]
    Var,
}

#[derive(Serialize, JsonSchema)]
pub struct GetVarItem {
    pub kind: GetVarKind,
    #[serde(flatten)]
    pub var: ResolvedVar,
}

#[derive(Serialize, JsonSchema)]
#[serde(untagged)]
#[allow(dead_code)]
pub enum GetOutputItem {
    Var(GetVarItem),
    Type(JsonEnvelope<TypeReport>),
    Proc(JsonEnvelope<ProcOutputItem>),
    Macro(MacroJsonEnvelope),
}

#[derive(Serialize, JsonSchema)]
pub struct GetJsonSchema {
    pub items: Vec<GetOutputItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
}

pub fn cmd_get(conn: &Connection, opts: &QueryOpts, symbols: &[String]) -> Result<String> {
    #[derive(Serialize)]
    struct GetJsonEnvelope {
        items: Vec<serde_json::Value>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        missing: Vec<String>,
    }

    let mut text_blocks: Vec<String> = Vec::new();
    let mut json_items: Vec<serde_json::Value> = Vec::new();
    let mut missing: Vec<String> = Vec::new();

    let single_opts = QueryOpts {
        root: opts.root,
        json: opts.json,
        max_tokens: opts.max_tokens,
        fold_macros: opts.fold_macros,
    };

    for raw in symbols {
        let sym = raw.trim();
        if sym.is_empty() {
            continue;
        }

        // 1. Dotted expression: `IDENT.member` or `/type/path.member`.
        if let Some((base, member)) = sym.rsplit_once('.')
            && !base.is_empty()
            && !member.is_empty()
        {
            let resolved_var = if base.starts_with('/') {
                resolve_type_member_var(conn, base, member, sym.to_owned())?
            } else {
                resolve_dotted_global_var(conn, base, member)?
            };
            if let Some(rv) = resolved_var {
                if opts.json {
                    let mut val = serde_json::to_value(&rv)?;
                    val["kind"] = serde_json::json!("var");
                    json_items.push(val);
                } else {
                    let loc = match (rv.file.as_deref(), rv.line) {
                        (Some(f), Some(l)) => format!("{f}:{l}"),
                        _ => "(unknown)".to_owned(),
                    };
                    let val_part = format_var_value_part(&rv);
                    let owner_part = if rv.owner_path.is_empty() {
                        String::new()
                    } else {
                        format!("{}, ", rv.owner_path)
                    };
                    if rv.const_value.is_some() || rv.raw_expr.is_some() {
                        text_blocks.push(format!(
                            "var {} = {}  [{owner_part}{loc}]\n",
                            rv.symbol, val_part
                        ));
                    } else {
                        text_blocks.push(format!(
                            "var {}  {}  [{owner_part}{loc}]\n",
                            rv.symbol, val_part
                        ));
                    }
                }
                continue;
            }
            // Fallback: check if `member` is a proc/verb on the target type.
            let target_type = if base.starts_with('/') {
                Some(base.to_owned())
            } else {
                resolve_global_var_decl(conn, base)?
                    .and_then(|v| v.var_type)
                    .and_then(|vt| normalize_var_type_path(conn, &vt))
            };
            if let Some(tt) = target_type {
                let proc_target = format!("{tt}/proc/{member}");
                let res = cmd_proc(
                    conn,
                    &single_opts,
                    &[proc_target],
                    None,
                    None,
                    true,
                    false,
                    true,
                    MacroMode::Smart,
                    false,
                    false,
                )?;
                let found_proc = if opts.json {
                    let v: serde_json::Value = serde_json::from_str(&res)?;
                    if v["total"].as_u64().unwrap_or(0) > 0 {
                        json_items.push(v);
                        true
                    } else {
                        false
                    }
                } else if !res.starts_with("no proc matching") {
                    text_blocks.push(res);
                    true
                } else {
                    false
                };
                if found_proc {
                    continue;
                }
            }
            missing.push(sym.to_owned());
            continue;
        }

        // 2. Absolute DM path: `/type/path` or `/type/path/proc/name`.
        if sym.starts_with('/') {
            if sym.contains("/proc/") || sym.contains("/verb/") {
                let res = cmd_proc(
                    conn,
                    &single_opts,
                    &[sym.to_owned()],
                    None,
                    None,
                    true,
                    false,
                    true,
                    MacroMode::Smart,
                    false,
                    false,
                )?;
                if opts.json {
                    let v: serde_json::Value = serde_json::from_str(&res)?;
                    if v["total"].as_u64().unwrap_or(0) > 0 {
                        json_items.push(v);
                    } else {
                        missing.push(sym.to_owned());
                    }
                } else if res.starts_with("no proc matching") {
                    missing.push(sym.to_owned());
                } else {
                    text_blocks.push(res);
                }
            } else {
                let res = cmd_type(
                    conn,
                    &single_opts,
                    &[sym.to_owned()],
                    false,
                    false,
                    &[],
                    false,
                    false,
                )?;
                if opts.json {
                    let v: serde_json::Value = serde_json::from_str(&res)?;
                    if v["total"].as_u64().unwrap_or(0) > 0 {
                        json_items.push(v);
                    } else {
                        missing.push(sym.to_owned());
                    }
                } else if res.starts_with("type not found:") {
                    missing.push(sym.to_owned());
                } else {
                    text_blocks.push(res);
                }
            }
            continue;
        }

        // 3. Bare identifier: check exact macro, then exact top-level global var.
        let has_macro: Option<i64> = conn
            .query_row("SELECT 1 FROM macros WHERE name = ?1 LIMIT 1", [sym], |r| {
                r.get(0)
            })
            .optional()?;
        if has_macro.is_some() {
            let res = cmd_macro(
                conn,
                &single_opts,
                &[sym.to_owned()],
                MAX_NESTED_MACRO_DEPTH,
            )?;
            if opts.json {
                json_items.push(serde_json::from_str(&res)?);
            } else {
                text_blocks.push(res);
            }
            continue;
        }

        if let Some(rv) = resolve_global_var_decl(conn, sym)? {
            if opts.json {
                let mut val = serde_json::to_value(&rv)?;
                val["kind"] = serde_json::json!("var");
                json_items.push(val);
            } else {
                let loc = match (rv.file.as_deref(), rv.line) {
                    (Some(f), Some(l)) => format!("{f}:{l}"),
                    _ => "(unknown)".to_owned(),
                };
                match &rv.var_type {
                    Some(vt) => text_blocks.push(format!("var {} : {}  [{loc}]\n", rv.name, vt)),
                    None => {
                        let val_part = format_var_value_part(&rv);
                        text_blocks.push(format!("var {} = {}  [{loc}]\n", rv.name, val_part));
                    }
                }
            }
            continue;
        }

        missing.push(sym.to_owned());
    }

    if opts.json {
        let mut s = serde_json::to_string(&GetJsonEnvelope {
            items: json_items,
            missing,
        })?;
        s.push('\n');
        return Ok(s);
    }

    let mut out = text_blocks.join("\n");
    for m in missing {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&format!("not found: {m}  (try `dm-index find {m}`)\n"));
    }
    Ok(out)
}

struct QualifiedRefTarget {
    owner: String,
    member: String,
    is_global: bool,
    kinds: Vec<RefKind>,
    hierarchy_ancestors: HashSet<String>,
}

fn type_exists(conn: &Connection, path: &str) -> Result<bool> {
    let found: Option<i64> = conn
        .query_row("SELECT 1 FROM types WHERE path = ?1 LIMIT 1", [path], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(found.is_some())
}

fn parse_qualified_ref_target(
    conn: &Connection,
    sym: &str,
    explicit_kind: Option<RefKind>,
) -> Result<Option<QualifiedRefTarget>> {
    if matches!(explicit_kind, Some(RefKind::Type | RefKind::Macro)) || !sym.starts_with('/') {
        return Ok(None);
    }

    let (owner, member, hint_kind) = if let Some((o, m)) = sym
        .rsplit_once("/proc/")
        .or_else(|| sym.rsplit_once("/verb/"))
    {
        if explicit_kind == Some(RefKind::Var) || m.is_empty() || m.contains('/') {
            return Ok(None);
        }
        (o, m, Some(RefKind::Proc))
    } else if let Some((o, m)) = sym.rsplit_once("/var/") {
        if explicit_kind == Some(RefKind::Proc) || m.is_empty() || m.contains('/') {
            return Ok(None);
        }
        (o, m, Some(RefKind::Var))
    } else if let Some((o, m)) = sym.rsplit_once('.') {
        if !o.starts_with('/') || m.is_empty() || m.contains('/') {
            return Ok(None);
        }
        (o, m, None)
    } else {
        if type_exists(conn, sym)? {
            return Ok(None);
        }
        let Some((o, m)) = sym.rsplit_once('/') else {
            return Ok(None);
        };
        if o.is_empty() || m.is_empty() {
            return Ok(None);
        }
        (o, m, None)
    };

    let effective_kind = explicit_kind.or(hint_kind);
    let check_var = effective_kind != Some(RefKind::Proc);
    let check_proc = effective_kind != Some(RefKind::Var);

    if owner.is_empty() {
        let has_var = check_var
            && conn
                .query_row(
                    "SELECT 1 FROM type_vars WHERE type_path = '' AND name = ?1 LIMIT 1",
                    [member],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?
                .is_some();
        let has_proc = check_proc
            && conn
                .query_row(
                    "SELECT 1 FROM procs WHERE owner_path = '' AND name = ?1 LIMIT 1",
                    [member],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?
                .is_some();
        if !has_var && !has_proc {
            return Ok(None);
        }
        let mut kinds = Vec::new();
        if has_var {
            kinds.push(RefKind::Var);
        }
        if has_proc {
            kinds.push(RefKind::Proc);
        }
        return Ok(Some(QualifiedRefTarget {
            owner: String::new(),
            member: member.to_owned(),
            is_global: true,
            kinds,
            hierarchy_ancestors: HashSet::new(),
        }));
    }

    if !type_exists(conn, owner)? {
        return Ok(None);
    }

    // Collect ancestors starting at `owner` up through `types.parent_path`.
    let mut ancestors: Vec<String> = Vec::new();
    let mut visited: HashSet<String> = HashSet::new();
    let mut cur = owner.to_owned();
    let mut parent_stmt = conn.prepare("SELECT parent_path FROM types WHERE path = ?1")?;
    while !cur.is_empty() && visited.insert(cur.clone()) {
        ancestors.push(cur.clone());
        let parent: Option<String> = parent_stmt
            .query_row([&cur], |r| r.get(0))
            .optional()?
            .flatten();
        match parent {
            Some(p) if !p.is_empty() => cur = p,
            _ => break,
        }
    }

    let mut highest_var_idx: Option<usize> = None;
    let mut highest_proc_idx: Option<usize> = None;
    if check_var {
        let mut var_stmt =
            conn.prepare("SELECT 1 FROM type_vars WHERE type_path = ?1 AND name = ?2 LIMIT 1")?;
        for (idx, anc) in ancestors.iter().enumerate() {
            if var_stmt
                .query_row(params![anc, member], |r| r.get::<_, i64>(0))
                .optional()?
                .is_some()
            {
                highest_var_idx = Some(idx);
            }
        }
    }
    if check_proc {
        let mut proc_stmt =
            conn.prepare("SELECT 1 FROM procs WHERE owner_path = ?1 AND name = ?2 LIMIT 1")?;
        for (idx, anc) in ancestors.iter().enumerate() {
            if proc_stmt
                .query_row(params![anc, member], |r| r.get::<_, i64>(0))
                .optional()?
                .is_some()
            {
                highest_proc_idx = Some(idx);
            }
        }
    }

    let has_var = highest_var_idx.is_some();
    let has_proc = highest_proc_idx.is_some();
    if !has_var && !has_proc {
        return Ok(None);
    }

    let mut kinds = Vec::new();
    if let Some(k) = effective_kind {
        kinds.push(k);
    } else {
        if has_var {
            kinds.push(RefKind::Var);
        }
        if has_proc {
            kinds.push(RefKind::Proc);
        }
    }

    let max_idx = match (
        kinds.contains(&RefKind::Var),
        kinds.contains(&RefKind::Proc),
    ) {
        (true, true) => highest_var_idx.max(highest_proc_idx).unwrap_or(0),
        (true, false) => highest_var_idx.unwrap_or(0),
        (false, true) => highest_proc_idx.unwrap_or(0),
        (false, false) => 0,
    };
    let hierarchy_ancestors: HashSet<String> = ancestors.into_iter().take(max_idx + 1).collect();

    Ok(Some(QualifiedRefTarget {
        owner: owner.to_owned(),
        member: member.to_owned(),
        is_global: false,
        kinds,
        hierarchy_ancestors,
    }))
}

fn collect_subtree_types(conn: &Connection, root_path: &str) -> Result<HashSet<String>> {
    let mut subtree: HashSet<String> = HashSet::new();
    let mut stack: Vec<String> = vec![root_path.to_owned()];
    let mut stmt = conn.prepare("SELECT path FROM types WHERE parent_path = ?1")?;
    while let Some(cur) = stack.pop() {
        if !subtree.insert(cur.clone()) {
            continue;
        }
        let children: Vec<String> = stmt
            .query_map([&cur], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        stack.extend(children);
    }
    Ok(subtree)
}

#[allow(clippy::type_complexity)]
fn collect_co_ref_contexts(
    conn: &Connection,
    owner: &str,
    subtree_types: &HashSet<String>,
) -> Result<(HashSet<(Option<String>, String)>, HashSet<i64>)> {
    let mut co_ref_procs: HashSet<(Option<String>, String)> = HashSet::new();
    let mut co_ref_files: HashSet<i64> = HashSet::new();

    if let Some(fid) = conn
        .query_row("SELECT file_id FROM types WHERE path = ?1", [owner], |r| {
            r.get::<_, Option<i64>>(0)
        })
        .optional()?
        .flatten()
    {
        co_ref_files.insert(fid);
    }

    let (sql, bind_vals): (String, Vec<Value>) = if subtree_types.len() <= 400 {
        let placeholders = std::iter::repeat_n("?", subtree_types.len())
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT from_owner, from_proc, file_id FROM refs WHERE kind = 'type' AND symbol IN ({placeholders})"
        );
        let vals = subtree_types
            .iter()
            .map(|s| Value::from(s.clone()))
            .collect();
        (sql, vals)
    } else {
        (
            "SELECT from_owner, from_proc, file_id FROM refs WHERE kind = 'type' AND symbol = ?1"
                .to_owned(),
            vec![Value::from(owner.to_owned())],
        )
    };

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(bind_vals), |r| {
        Ok((
            r.get::<_, Option<String>>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    for row in rows {
        let (from_owner, from_proc, file_id) = row?;
        if let Some(proc_name) = from_proc {
            co_ref_procs.insert((from_owner, proc_name));
        }
        co_ref_files.insert(file_id);
    }
    Ok((co_ref_procs, co_ref_files))
}

fn compact_var_override_value(const_value: Option<&str>, raw_expr: Option<&str>) -> Option<String> {
    const_value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| raw_expr.map(str::trim).filter(|s| !s.is_empty()))
        .map(str::to_owned)
}

#[derive(Serialize, JsonSchema)]
pub struct RefOut {
    pub symbol: String,
    pub kind: String,
    pub file: String,
    pub line: i64,
    pub from_owner: Option<String>,
    pub from_proc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
}

pub fn cmd_refs(
    conn: &Connection,
    opts: &QueryOpts,
    symbol: &str,
    kind: Option<RefKind>,
    file_filter: Option<&str>,
    snippet: bool,
) -> Result<String> {
    let sym = symbol.trim();
    let norm_file_filter = file_filter.map(normalize_rel_path);
    let file_like = norm_file_filter
        .as_deref()
        .map(|f| format!("%{}%", escape_like(f)));

    let populate_snippets = |rows: &mut [RefOut]| {
        if !snippet {
            return;
        }
        let mut file_cache: HashMap<String, Option<String>> = HashMap::new();
        for r in rows.iter_mut() {
            if r.line <= 0 || r.file.is_empty() {
                continue;
            }
            let content = file_cache
                .entry(r.file.clone())
                .or_insert_with(|| fs::read_to_string(opts.root.join(&r.file)).ok());
            if let Some(src) = content.as_deref() {
                r.snippet = extract_ref_snippet_from_source(src, r.line as usize);
            }
        }
    };

    let Some(target) = parse_qualified_ref_target(conn, sym, kind)? else {
        let kind_str = kind.map(RefKind::as_str);
        let mut sql = String::from(
            "SELECT r.symbol, r.kind, f.rel_path, r.line, r.from_owner, r.from_proc
             FROM refs r JOIN files f ON r.file_id = f.id
             WHERE r.symbol = ?",
        );
        let mut bind_vals: Vec<Value> = vec![Value::from(sym.to_owned())];
        if let Some(ks) = kind_str {
            sql.push_str(" AND r.kind = ?");
            bind_vals.push(Value::from(ks.to_owned()));
        }
        if let Some(fl) = file_like {
            sql.push_str(" AND f.rel_path LIKE ? ESCAPE '\\'");
            bind_vals.push(Value::from(fl));
        }
        sql.push_str(" ORDER BY f.rel_path, r.line");

        let mut stmt = conn.prepare(&sql)?;
        let mut rows: Vec<RefOut> = stmt
            .query_map(rusqlite::params_from_iter(bind_vals), |r| {
                Ok(RefOut {
                    symbol: r.get(0)?,
                    kind: r.get(1)?,
                    file: r.get(2)?,
                    line: r.get(3)?,
                    from_owner: r.get(4)?,
                    from_proc: r.get(5)?,
                    tier: None,
                    value: None,
                    snippet: None,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        populate_snippets(&mut rows);

        if opts.json {
            return pack_json_items(rows, opts.max_tokens);
        }
        if rows.is_empty() {
            return Ok(format!("no refs found for '{sym}'\n"));
        }

        let total_refs = rows.len();
        let mut budget = TokenBudget::new(opts.max_tokens);
        budget.set_total(total_refs);
        for r in rows {
            let loc = format!("[{}:{}]", r.file, r.line);
            let snip = r
                .snippet
                .as_deref()
                .map(|s| format!("  {s}"))
                .unwrap_or_default();
            let line = match (&r.from_owner, &r.from_proc) {
                (Some(o), Some(p)) if !o.is_empty() => format!("{o}/{p}  {loc}{snip}\n"),
                (_, Some(p)) => format!("{p}  {loc}{snip}\n"),
                (Some(o), None) if !o.is_empty() => format!("{o}  {loc}{snip}\n"),
                _ => format!("{loc}{snip}\n"),
            };
            if !budget.try_push_item(&line) {
                break;
            }
        }
        return Ok(budget.finish("narrow with --kind type|proc|macro|var or --file <substr>"));
    };

    let kind_label = match target.kinds.as_slice() {
        [k] => k.as_str(),
        _ => "var/proc",
    };
    let show_kind_tag = target.kinds.len() > 1;

    let kind_placeholders = std::iter::repeat_n("?", target.kinds.len())
        .collect::<Vec<_>>()
        .join(", ");
    let mut sql = format!(
        "SELECT r.symbol, r.kind, f.rel_path, r.line, r.from_owner, r.from_proc, r.file_id
         FROM refs r JOIN files f ON r.file_id = f.id
         WHERE r.symbol = ? AND r.kind IN ({kind_placeholders})"
    );
    let mut bind_vals: Vec<Value> = vec![Value::from(target.member.clone())];
    for k in &target.kinds {
        bind_vals.push(Value::from(k.as_str().to_owned()));
    }
    if let Some(fl) = file_like {
        sql.push_str(" AND f.rel_path LIKE ? ESCAPE '\\'");
        bind_vals.push(Value::from(fl));
    }
    sql.push_str(" ORDER BY f.rel_path, r.line");

    let mut stmt = conn.prepare(&sql)?;
    let raw_rows: Vec<(RefOut, i64)> = stmt
        .query_map(rusqlite::params_from_iter(bind_vals), |r| {
            Ok((
                RefOut {
                    symbol: r.get(0)?,
                    kind: r.get(1)?,
                    file: r.get(2)?,
                    line: r.get(3)?,
                    from_owner: r.get(4)?,
                    from_proc: r.get(5)?,
                    tier: None,
                    value: None,
                    snippet: None,
                },
                r.get(6)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;

    let format_ref_line = |r: &RefOut| -> String {
        let loc = format!("[{}:{}]", r.file, r.line);
        let ktag = if show_kind_tag {
            format!(" ({})", r.kind)
        } else {
            String::new()
        };
        let snip = r
            .snippet
            .as_deref()
            .map(|s| format!("  {s}"))
            .unwrap_or_default();
        match (&r.from_owner, &r.from_proc) {
            (Some(o), Some(p)) if !o.is_empty() => format!("{o}/{p}{ktag}  {loc}{snip}\n"),
            (_, Some(p)) => format!("{p}{ktag}  {loc}{snip}\n"),
            (Some(o), None) if !o.is_empty() => format!("{o}{ktag}  {loc}{snip}\n"),
            _ => format!("{loc}{ktag}{snip}\n"),
        }
    };

    if target.is_global {
        let mut rows: Vec<RefOut> = raw_rows.into_iter().map(|(r, _)| r).collect();
        populate_snippets(&mut rows);
        if opts.json {
            return pack_json_items(rows, opts.max_tokens);
        }
        if rows.is_empty() {
            return Ok(format!(
                "no refs found for '{sym}' (checked bare {kind_label} '{}')\n",
                target.member
            ));
        }
        let mut budget = TokenBudget::new(opts.max_tokens);
        budget.set_total(rows.len());
        budget.push_header(&format!(
            "[resolved {sym} -> global {kind_label} '{}']\n",
            target.member
        ));
        for r in &rows {
            if !budget.try_push_item(&format_ref_line(r)) {
                break;
            }
        }
        return Ok(budget.finish("narrow with --file <substr> or increase --max-tokens"));
    }

    let subtree_types = collect_subtree_types(conn, &target.owner)?;
    let (co_ref_procs, co_ref_files) =
        collect_co_ref_contexts(conn, &target.owner, &subtree_types)?;

    // Collect subtype var overrides when querying var references.
    let mut override_rows: Vec<RefOut> = Vec::new();
    if target.kinds.contains(&RefKind::Var) {
        let mut ov_stmt = conn.prepare(
            "SELECT v.type_path, v.const_value, v.raw_expr, f.rel_path, v.line
             FROM type_vars v LEFT JOIN files f ON v.file_id = f.id
             WHERE v.name = ?1
             ORDER BY v.type_path, v.load_order DESC",
        )?;
        let mut seen_ov_types: HashSet<String> = HashSet::new();
        let iter = ov_stmt.query_map([&target.member], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<i64>>(4)?,
            ))
        })?;
        for item in iter {
            let (tp, cv, re, file, line) = item?;
            if tp == target.owner
                || !subtree_types.contains(&tp)
                || !seen_ov_types.insert(tp.clone())
            {
                continue;
            }
            if let Some(ref ff) = norm_file_filter
                && !file.as_deref().is_some_and(|f| f.contains(ff.as_str()))
            {
                continue;
            }
            let value = compact_var_override_value(cv.as_deref(), re.as_deref());
            override_rows.push(RefOut {
                symbol: target.member.clone(),
                kind: "var".to_owned(),
                file: file.unwrap_or_default(),
                line: line.unwrap_or(0),
                from_owner: Some(tp),
                from_proc: None,
                tier: Some("override"),
                value,
                snippet: None,
            });
        }
    }

    let mut hierarchy_rows: Vec<RefOut> = Vec::new();
    let mut co_ref_proc_rows: Vec<RefOut> = Vec::new();
    let mut co_ref_file_rows: Vec<RefOut> = Vec::new();
    let mut other_rows: Vec<RefOut> = Vec::new();

    for (mut r, file_id) in raw_rows {
        let in_hierarchy = r.from_owner.as_deref().is_some_and(|o| {
            !o.is_empty() && (subtree_types.contains(o) || target.hierarchy_ancestors.contains(o))
        });
        if in_hierarchy {
            r.tier = Some("hierarchy");
            hierarchy_rows.push(r);
            continue;
        }
        let in_co_ref_proc = r
            .from_proc
            .as_deref()
            .is_some_and(|p| co_ref_procs.contains(&(r.from_owner.clone(), p.to_owned())));
        if in_co_ref_proc {
            r.tier = Some("co_ref");
            co_ref_proc_rows.push(r);
        } else if co_ref_files.contains(&file_id) {
            r.tier = Some("co_ref");
            co_ref_file_rows.push(r);
        } else {
            r.tier = Some("other");
            other_rows.push(r);
        }
    }
    co_ref_proc_rows.append(&mut co_ref_file_rows);
    let mut co_ref_rows = co_ref_proc_rows;

    populate_snippets(&mut hierarchy_rows);
    populate_snippets(&mut override_rows);
    populate_snippets(&mut co_ref_rows);
    populate_snippets(&mut other_rows);

    let h_count = hierarchy_rows.len();
    let ov_count = override_rows.len();
    let c_count = co_ref_rows.len();
    let o_count = other_rows.len();
    let total_items = h_count + ov_count + c_count + o_count;

    if opts.json {
        let mut all = Vec::with_capacity(total_items);
        all.extend(hierarchy_rows);
        all.extend(override_rows);
        all.extend(co_ref_rows);
        all.extend(other_rows);
        return pack_json_items(all, opts.max_tokens);
    }

    if total_items == 0 {
        return Ok(format!(
            "no refs found for '{sym}' (checked bare {kind_label} '{}')\n",
            target.member
        ));
    }

    let mut budget = TokenBudget::new(opts.max_tokens);
    budget.set_total(total_items);
    let ov_suffix = if ov_count > 0 {
        format!("; overrides: {ov_count}")
    } else {
        String::new()
    };
    budget.push_header(&format!(
        "[resolved {sym} -> {kind_label} '{}' (hierarchy: {h_count}, co-ref: {c_count}, other: {o_count}{ov_suffix})]\n",
        target.member
    ));

    let format_override_line = |r: &RefOut| -> String {
        let tp = r.from_owner.as_deref().unwrap_or("");
        let loc = if r.file.is_empty() {
            String::new()
        } else if r.line > 0 {
            format!("  [{}:{}]", r.file, r.line)
        } else {
            format!("  [{}]", r.file)
        };
        match &r.value {
            Some(v) => format!("{tp}  {} = {v}{loc}\n", r.symbol),
            None => {
                let snip = r
                    .snippet
                    .as_deref()
                    .map(|s| format!("  {s}"))
                    .unwrap_or_default();
                format!("{tp}  {}{loc}{snip}\n", r.symbol)
            }
        }
    };

    let sections: [(&str, Vec<RefOut>, bool); 4] = [
        ("[hierarchy]\n", hierarchy_rows, false),
        ("[overrides]\n", override_rows, true),
        ("[co-ref]\n", co_ref_rows, false),
        ("[other]\n", other_rows, false),
    ];

    let mut stopped = false;
    for (header, items, is_override) in sections {
        if items.is_empty() {
            continue;
        }
        let mut emitted_header = false;
        for item in &items {
            let line = if is_override {
                format_override_line(item)
            } else {
                format_ref_line(item)
            };
            let block = if !emitted_header {
                emitted_header = true;
                format!("{header}{line}")
            } else {
                line
            };
            if !budget.try_push_item(&block) {
                stopped = true;
                break;
            }
        }
        if stopped {
            break;
        }
    }

    Ok(budget.finish("narrow with --file <substr> or increase --max-tokens"))
}

#[derive(Serialize, JsonSchema)]
pub struct ChildOut {
    pub path: String,
    pub depth: usize,
    pub file: Option<String>,
    pub line: Option<i64>,
}

pub fn cmd_children(
    conn: &Connection,
    opts: &QueryOpts,
    type_path: &str,
    max_depth: Option<usize>,
) -> Result<String> {
    let resolved = resolve_type_paths(conn, type_path)?;
    if resolved.is_empty() {
        if opts.json {
            return pack_json_items_with_meta::<()>(
                Vec::new(),
                Vec::new(),
                vec![type_path.to_owned()],
                opts.max_tokens,
            );
        }
        return Ok(format!("type not found: {type_path}\n"));
    }
    if resolved.len() > 1 {
        if opts.json {
            return pack_json_items_with_meta::<()>(
                Vec::new(),
                vec![AmbiguousEntry {
                    target: type_path.to_owned(),
                    candidates: resolved,
                }],
                Vec::new(),
                opts.max_tokens,
            );
        }
        return Ok(format!(
            "ambiguous type '{type_path}'; specify full path:\n  {}\n",
            resolved.join("\n  ")
        ));
    }
    let root_path = resolved.into_iter().next().unwrap();

    let mut stmt = conn.prepare(
        "SELECT t.path, f.rel_path, t.line
         FROM types t LEFT JOIN files f ON t.file_id = f.id
         WHERE t.parent_path = ?1
         ORDER BY t.path",
    )?;

    let mut out = Vec::new();
    let mut stack: Vec<(String, usize, Option<String>, Option<i64>)> =
        vec![(root_path.clone(), 0, None, None)];
    let mut visited: HashSet<String> = HashSet::new();
    visited.insert(root_path.clone());

    // Strict preorder DFS preserving alphabetical sibling order.
    while let Some((cur, depth, cf, cl)) = stack.pop() {
        if depth > 0 {
            out.push(ChildOut {
                path: cur.clone(),
                depth,
                file: cf,
                line: cl,
            });
        }
        if let Some(md) = max_depth
            && depth >= md
        {
            continue;
        }
        let children: Vec<(String, Option<String>, Option<i64>)> = stmt
            .query_map([&cur], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (cp, ch_f, ch_l) in children.into_iter().rev() {
            if visited.insert(cp.clone()) {
                stack.push((cp, depth + 1, ch_f, ch_l));
            }
        }
    }

    if opts.json {
        return pack_json_items(out, opts.max_tokens);
    }

    let mut budget = TokenBudget::new(opts.max_tokens);
    budget.set_total(out.len());
    budget.push_header(&format!(
        "children of {root_path} ({} subtypes)\n",
        out.len()
    ));
    for c in out {
        let indent = "  ".repeat(c.depth);
        let loc = match (c.file, c.line) {
            (Some(f), Some(l)) => format!("  [{f}:{l}]"),
            _ => String::new(),
        };
        let line = format!("{indent}{}{loc}\n", c.path);
        if !budget.try_push_item(&line) {
            break;
        }
    }
    Ok(budget.finish("narrow with --depth <N> or increase --max-tokens"))
}

fn format_tsv_cell(val: ValueRef<'_>) -> String {
    match val {
        ValueRef::Null => "null".to_owned(),
        ValueRef::Integer(i) => i.to_string(),
        ValueRef::Real(f) => f.to_string(),
        ValueRef::Text(b) => {
            let s = String::from_utf8_lossy(b);
            s.replace('\t', "\\t")
                .replace('\r', "\\r")
                .replace('\n', "\\n")
        }
        ValueRef::Blob(b) => format!("<blob:{}B>", b.len()),
    }
}

fn value_ref_to_json(val: ValueRef<'_>) -> serde_json::Value {
    match val {
        ValueRef::Null => serde_json::Value::Null,
        ValueRef::Integer(i) => serde_json::Value::from(i),
        ValueRef::Real(f) => serde_json::Number::from_f64(f)
            .map(serde_json::Value::Number)
            .unwrap_or(serde_json::Value::Null),
        ValueRef::Text(b) => serde_json::Value::String(String::from_utf8_lossy(b).into_owned()),
        ValueRef::Blob(b) => serde_json::Value::String(format!("<blob:{}B>", b.len())),
    }
}

#[derive(Serialize, JsonSchema)]
pub struct SchemaItem {
    pub kind: String,
    pub name: String,
    pub sql: String,
}

pub fn cmd_sql(
    conn: &Connection,
    opts: &QueryOpts,
    query: Option<&str>,
    schema: bool,
) -> Result<String> {
    if schema {
        let mut stmt = conn.prepare(
            "SELECT type, name, sql
             FROM sqlite_master
             WHERE sql IS NOT NULL
               AND name NOT LIKE 'sqlite_%'
               AND name NOT LIKE 'symbols_fts_%'
             ORDER BY CASE type WHEN 'table' THEN 0 ELSE 1 END, name",
        )?;
        let items: Vec<SchemaItem> = stmt
            .query_map([], |r| {
                Ok(SchemaItem {
                    kind: r.get(0)?,
                    name: r.get(1)?,
                    sql: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        if opts.json {
            return pack_json_items(items, opts.max_tokens);
        }
        let mut budget = TokenBudget::new(opts.max_tokens);
        budget.set_total(items.len());
        for item in items {
            let block = format!("{};\n", item.sql.trim());
            if !budget.try_push_item(&block) {
                break;
            }
        }
        return Ok(budget.finish("increase --max-tokens to view full schema"));
    }

    let raw_sql = query.unwrap_or("").trim();
    if raw_sql.is_empty() {
        return Err(anyhow!("SQL query must not be empty (or pass --schema)"));
    }

    let mut stmt = conn.prepare(raw_sql)?;
    if !stmt.readonly() {
        return Err(anyhow!("only read-only SQL queries are allowed"));
    }
    let col_names: Vec<String> = stmt
        .column_names()
        .into_iter()
        .map(ToOwned::to_owned)
        .collect();
    let col_count = col_names.len();

    if opts.json {
        let mut rows_json: Vec<serde_json::Map<String, serde_json::Value>> = Vec::new();
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let mut obj = serde_json::Map::with_capacity(col_count);
            for (idx, name) in col_names.iter().enumerate() {
                obj.insert(name.clone(), value_ref_to_json(row.get_ref(idx)?));
            }
            rows_json.push(obj);
        }
        return pack_json_items(rows_json, opts.max_tokens);
    }

    let mut lines: Vec<String> = Vec::new();
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let mut cells = Vec::with_capacity(col_count);
        for idx in 0..col_count {
            cells.push(format_tsv_cell(row.get_ref(idx)?));
        }
        let mut line = cells.join("\t");
        line.push('\n');
        lines.push(line);
    }

    if lines.is_empty() {
        return Ok("0 rows\n".to_owned());
    }

    let mut budget = TokenBudget::new(opts.max_tokens);
    budget.set_total(lines.len());
    budget.push_header(&format!("{}\n", col_names.join("\t")));
    for line in lines {
        if !budget.try_push_item(&line) {
            break;
        }
    }
    Ok(budget.finish("narrow with LIMIT / WHERE or increase --max-tokens"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_readonly;
    use crate::indexer::build_index;
    use indoc::indoc;

    fn build_fixture(
        _name: &str,
        files: &[(&str, &str)],
    ) -> (tempfile::TempDir, std::path::PathBuf, Connection) {
        let dir = tempfile::tempdir().expect("create temp dir");
        let mut dme = String::new();
        for (rel, content) in files {
            let p = dir.path().join(rel);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(p, content).unwrap();
            dme.push_str(&format!("#include \"{}\"\n", rel.replace('/', "\\")));
        }
        fs::write(dir.path().join("test.dme"), dme).unwrap();
        let db_path = dir.path().join(".dm-index.sqlite");
        build_index(dir.path(), None, &db_path).expect("build_index succeeds");
        let conn = open_readonly(&db_path).unwrap();
        (dir, db_path, conn)
    }

    fn run_git(dir: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .expect("git available");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn end_to_end_reagent_codebase_queries() {
        let (dir, _db, conn) = build_fixture(
            "e2e_reagents",
            &[
                (
                    "code/base.dm",
                    indoc! {r#"
                        #define REM 2.5
                        #define LANG(key, txt) txt
                        /proc/to_chat(target, message)
                            return
                        /datum/helper/sub
                        /datum/reagent
                            var/metabolization_rate = 0.2 * REM
                            var/overdose_threshold = 0
                            var/datum/helper/helper_ref = /datum/helper/sub
                        /datum/reagent/proc/on_mob_life(mob/M)
                            // base comment
                            return 1
                        /datum/reagent/medicine
                            overdose_threshold = 30
                        /datum/reagent/medicine/heal
                            metabolization_rate = 0.5 * REM
                        /datum/reagent/medicine/heal/on_mob_life(mob/M)
                            . = ..()
                            to_chat(M, LANG("datum.1234", "Healing"))
                            return REM
                    "#},
                ),
                (
                    "modular/override.dm",
                    indoc! {r#"
                        /datum/reagent/medicine/heal
                            overdose_threshold = 45
                        /datum/reagent/medicine/heal/on_mob_life(mob/M)
                            . = ..()
                            return 2
                    "#},
                ),
            ],
        );

        let indexed_files: Vec<String> = conn
            .prepare("SELECT rel_path FROM files")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        for expected in ["test.dme", "code/base.dm", "modular/override.dm"] {
            assert!(
                indexed_files.iter().any(|f| f == expected),
                "missing file {expected} in {indexed_files:?}"
            );
        }

        let fold = vec!["LANG".to_owned()];
        let opts = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 2000,
            fold_macros: &fold,
        };

        let found = cmd_find(&conn, &opts, "heal", None, None, 20).unwrap();
        assert!(found.contains("/datum/reagent/medicine/heal"));

        let file_out = cmd_file(&conn, &opts, "code/base.dm").unwrap();
        assert!(file_out.contains("macro REM = 2.5"));
        assert!(file_out.contains("/datum/reagent/medicine/heal/proc/on_mob_life"));

        let type_out = cmd_type(
            &conn,
            &opts,
            &["heal".to_owned()],
            true,
            false,
            &[],
            false,
            false,
        )
        .unwrap();
        assert!(type_out.contains("modular/override.dm"));
        assert!(type_out.contains("overdose_threshold = 45"));
        assert!(type_out.contains("metabolization_rate = 1.25"));

        let proc_out = cmd_proc(
            &conn,
            &opts,
            &["on_mob_life".to_owned()],
            Some("heal"),
            None,
            true,
            false,
            true,
            MacroMode::Smart,
            false,
            false,
        )
        .unwrap();
        assert!(proc_out.contains("override #1"));
        assert!(proc_out.contains("LANG(\"Healing\")"));
        assert!(!proc_out.contains("datum.1234"));
        assert!(!proc_out.contains("base comment"));
        assert!(proc_out.contains("REM = 2.5"));
        assert!(proc_out.contains("/datum/reagent/proc/on_mob_life"));

        let macro_out =
            cmd_macro(&conn, &opts, &["REM".to_owned()], MAX_NESTED_MACRO_DEPTH).unwrap();
        assert!(macro_out.contains("REM = 2.5"));

        let macro_refs = cmd_refs(&conn, &opts, "REM", Some(RefKind::Macro), None, false).unwrap();
        assert!(macro_refs.contains("code/base.dm"));
        let type_refs = cmd_refs(
            &conn,
            &opts,
            "/datum/helper/sub",
            Some(RefKind::Type),
            None,
            false,
        )
        .unwrap();
        assert!(type_refs.contains("code/base.dm"));

        let children_out = cmd_children(&conn, &opts, "/datum/reagent", None).unwrap();
        assert!(children_out.contains("/datum/reagent/medicine/heal"));

        let tight_opts = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 15,
            fold_macros: &fold,
        };
        let trunc_out = cmd_find(&conn, &tight_opts, "reagent", None, None, 20).unwrap();
        assert!(trunc_out.contains("[truncated:"));

        let json_opts = QueryOpts {
            root: dir.path(),
            json: true,
            max_tokens: 2000,
            fold_macros: &fold,
        };
        let json_out = cmd_type(
            &conn,
            &json_opts,
            &["/datum/reagent/medicine/heal".to_owned()],
            false,
            false,
            &[],
            false,
            false,
        )
        .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json_out).expect("valid JSON");
        assert_eq!(parsed["items"][0]["path"], "/datum/reagent/medicine/heal");
    }

    #[test]
    fn type_query_supports_inherited_no_vars_and_no_procs_flags() {
        let (dir, _db, conn) = build_fixture(
            "type_flags",
            &[(
                "code/reagents.dm",
                indoc! {r#"
                    /datum/reagent
                        var/base_rate = 1
                    /datum/reagent/proc/base_tick()
                        return base_rate
                    /datum/reagent/medicine
                        var/med_strength = 5
                    /datum/reagent/medicine/proc/med_tick()
                        return med_strength
                "#},
            )],
        );
        let opts = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 2000,
            fold_macros: &[],
        };

        let own_only = cmd_type(
            &conn,
            &opts,
            &["/datum/reagent/medicine".to_owned()],
            false,
            false,
            &[],
            false,
            false,
        )
        .unwrap();
        assert!(own_only.contains("med_strength"));
        assert!(own_only.contains("med_tick"));
        assert!(!own_only.contains("base_rate"));
        assert!(!own_only.contains("base_tick"));

        let inherited = cmd_type(
            &conn,
            &opts,
            &["/datum/reagent/medicine".to_owned()],
            true,
            false,
            &[],
            false,
            false,
        )
        .unwrap();
        assert!(inherited.contains("base_rate"));
        assert!(inherited.contains("base_tick"));

        let no_vars = cmd_type(
            &conn,
            &opts,
            &["/datum/reagent/medicine".to_owned()],
            true,
            false,
            &[],
            true,
            false,
        )
        .unwrap();
        assert!(!no_vars.contains("med_strength"));
        assert!(!no_vars.contains("base_rate"));
        assert!(no_vars.contains("med_tick"));

        let no_procs = cmd_type(
            &conn,
            &opts,
            &["/datum/reagent/medicine".to_owned()],
            true,
            false,
            &[],
            false,
            true,
        )
        .unwrap();
        assert!(no_procs.contains("med_strength"));
        assert!(!no_procs.contains("med_tick"));
        assert!(!no_procs.contains("base_tick"));
    }

    #[test]
    fn type_query_preserves_uninitialized_vars_and_tracks_all_override_files() {
        let (dir, _db, conn) = build_fixture(
            "type_vars_overrides",
            &[
                ("code/vtest.dm", "/datum/vtest\n\tvar/uninit_field\n"),
                ("code/type.dm", "/datum/ov_only\n"),
                ("code/decl.dm", "/datum/ov_only/var/x = 1\n"),
                ("modular/ov.dm", "/datum/ov_only\n\tx = 2\n"),
            ],
        );
        let opts = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 4000,
            fold_macros: &[],
        };
        let jopts = QueryOpts {
            root: dir.path(),
            json: true,
            max_tokens: 4000,
            fold_macros: &[],
        };

        let vtest = cmd_type(
            &conn,
            &opts,
            &["/datum/vtest".to_owned()],
            false,
            false,
            &[],
            false,
            true,
        )
        .unwrap();
        assert!(
            vtest.contains("uninit_field"),
            "expected uninit_field in:\n{vtest}"
        );

        let ov_j: serde_json::Value = serde_json::from_str(
            &cmd_type(
                &conn,
                &jopts,
                &["/datum/ov_only".to_owned()],
                false,
                false,
                &[],
                false,
                true,
            )
            .unwrap(),
        )
        .unwrap();
        let ov_files: Vec<&str> = ov_j["items"][0]["override_files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(
            ov_files.contains(&"code/type.dm")
                && ov_files.contains(&"code/decl.dm")
                && ov_files.contains(&"modular/ov.dm"),
            "expected type, declaration, and override files in {ov_files:?}"
        );
    }

    #[test]
    fn proc_code_orders_overrides_before_parents_and_keeps_top_override_under_budget() {
        let (dir, _db, conn) = build_fixture(
            "proc_override_order",
            &[
                (
                    "code/base.dm",
                    indoc! {r#"
                        /datum/reagent/proc/on_mob_life(mob/M)
                            return 1
                        /datum/reagent/heal
                        /datum/reagent/heal/on_mob_life(mob/M)
                            . = ..()
                            return 2
                    "#},
                ),
                (
                    "modular/override.dm",
                    indoc! {r#"
                        /datum/reagent/heal/on_mob_life(mob/M)
                            . = ..()
                            return 3
                    "#},
                ),
            ],
        );
        let opts = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 2000,
            fold_macros: &[],
        };
        let proc_out = cmd_proc(
            &conn,
            &opts,
            &["on_mob_life".to_owned()],
            Some("heal"),
            None,
            true,
            false,
            true,
            MacroMode::Smart,
            false,
            false,
        )
        .unwrap();
        let i_r3 = proc_out.find("return 3").expect("return 3 missing");
        let i_r2 = proc_out.find("return 2").expect("return 2 missing");
        let i_r1 = proc_out.find("return 1").expect("return 1 missing");
        assert!(
            i_r3 < i_r2 && i_r2 < i_r1,
            "expected return 3 -> 2 -> 1 order:\n{proc_out}"
        );

        let tight = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 45,
            fold_macros: &[],
        };
        let tight_out = cmd_proc(
            &conn,
            &tight,
            &["on_mob_life".to_owned()],
            Some("heal"),
            None,
            true,
            false,
            true,
            MacroMode::Smart,
            false,
            false,
        )
        .unwrap();
        assert!(
            tight_out.contains("[truncated:"),
            "expected truncation:\n{tight_out}"
        );
        assert!(
            tight_out.contains("override #1"),
            "tight budget must keep override #1:\n{tight_out}"
        );
    }

    #[test]
    fn proc_code_supports_raw_and_no_macros_flags() {
        let (dir, _db, conn) = build_fixture(
            "proc_raw_no_macros",
            &[(
                "code/sample.dm",
                indoc! {r#"
                    #define DOSE_UNIT 5
                    #define LANG(key, txt) txt
                    /datum/sample/proc/run()
                        // inline explanation
                        var/msg = LANG("datum.9999", "Applied")
                        return msg ? DOSE_UNIT : 0
                "#},
            )],
        );
        let fold = vec!["LANG".to_owned()];
        let opts = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 2000,
            fold_macros: &fold,
        };

        let normal = cmd_proc(
            &conn,
            &opts,
            &["run".to_owned()],
            Some("sample"),
            None,
            true,
            false,
            false,
            MacroMode::Smart,
            false,
            false,
        )
        .unwrap();
        assert!(!normal.contains("inline explanation"));
        assert!(normal.contains("LANG(\"Applied\")"));
        assert!(!normal.contains("datum.9999"));
        assert!(normal.contains("[macros]"));
        assert!(normal.contains("DOSE_UNIT = 5"));

        let no_macros = cmd_proc(
            &conn,
            &opts,
            &["run".to_owned()],
            Some("sample"),
            None,
            true,
            false,
            false,
            MacroMode::None,
            false,
            false,
        )
        .unwrap();
        assert!(!no_macros.contains("[macros]"));

        // --keep-comments preserves comments while still folding LANG().
        let keep_comments = cmd_proc(
            &conn,
            &opts,
            &["/datum/sample/run".to_owned()],
            None,
            None,
            true,
            false,
            false,
            MacroMode::Smart,
            true,
            false,
        )
        .unwrap();
        assert!(keep_comments.contains("inline explanation"));
        assert!(keep_comments.contains("LANG(\"Applied\")"));
        assert!(!keep_comments.contains("datum.9999"));

        // --no-fold unfolds LANG() while still stripping comments.
        let no_fold = cmd_proc(
            &conn,
            &opts,
            &["/datum/sample/run".to_owned()],
            None,
            None,
            true,
            false,
            false,
            MacroMode::Smart,
            false,
            true,
        )
        .unwrap();
        assert!(!no_fold.contains("inline explanation"));
        assert!(no_fold.contains("LANG(\"datum.9999\", \"Applied\")"));

        // --raw keeps both comments and unfolded macros.
        let raw = cmd_proc(
            &conn,
            &opts,
            &["run".to_owned()],
            Some("sample"),
            None,
            true,
            false,
            false,
            MacroMode::Smart,
            true,
            true,
        )
        .unwrap();
        assert!(raw.contains("inline explanation"));
        assert!(raw.contains("LANG(\"datum.9999\", \"Applied\")"));

        // --hash alone emits a normalized fingerprint without code or macros.
        let hash_only = cmd_proc(
            &conn,
            &opts,
            &["run".to_owned()],
            Some("sample"),
            None,
            false,
            true,
            false,
            MacroMode::Smart,
            false,
            false,
        )
        .unwrap();
        assert!(
            hash_only.contains("[xxh3:"),
            "expected hash tag:\n{hash_only}"
        );
        assert!(!hash_only.contains("LANG("));
        assert!(!hash_only.contains("[macros]"));

        let jopts = QueryOpts {
            root: dir.path(),
            json: true,
            max_tokens: 2000,
            fold_macros: &fold,
        };
        let hash_only_json = cmd_proc(
            &conn,
            &jopts,
            &["run".to_owned()],
            Some("sample"),
            None,
            false,
            true,
            false,
            MacroMode::Smart,
            false,
            false,
        )
        .unwrap();
        let parsed_only: serde_json::Value = serde_json::from_str(&hash_only_json).unwrap();
        let item_only = &parsed_only["items"][0];
        let hash_val = item_only["hash"].as_str().expect("hash field missing");
        assert!(hash_val.starts_with("xxh3:") && hash_val.len() == 21);
        assert!(item_only["code"].is_null());
        assert_eq!(item_only["macros"].as_array().unwrap().len(), 0);

        let hash_code_json = cmd_proc(
            &conn,
            &jopts,
            &["run".to_owned()],
            Some("sample"),
            None,
            true,
            true,
            false,
            MacroMode::Smart,
            false,
            false,
        )
        .unwrap();
        let parsed_code: serde_json::Value = serde_json::from_str(&hash_code_json).unwrap();
        let item_code = &parsed_code["items"][0];
        assert_eq!(item_code["hash"].as_str(), Some(hash_val));
        assert!(
            item_code["code"]
                .as_str()
                .unwrap()
                .contains("LANG(\"Applied\")")
        );
    }

    #[test]
    fn proc_code_streams_within_budget_and_loads_only_referenced_macros() {
        let mut src = String::from("#define USED_MAC 42\n");
        for i in 0..100 {
            src.push_str(&format!("#define UNUSED_MAC_{i:03} {i}\n"));
        }
        for i in 0..30 {
            src.push_str(&format!(
                "/datum/t{i:02}/proc/many_fn()\n\tvar/a = 1\n\tvar/b = 2\n\treturn a + b + USED_MAC\n"
            ));
        }
        let (dir, _db, conn) = build_fixture("proc_streaming", &[("code/many.dm", &src)]);

        let tight = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 60,
            fold_macros: &[],
        };
        let (out, stats) = cmd_proc_inner(
            &conn,
            &tight,
            &["many_fn".to_owned()],
            None,
            None,
            true,
            false,
            false,
            MacroMode::Smart,
            false,
            false,
        )
        .unwrap();
        assert!(
            out.contains("[truncated:"),
            "expected truncation marker:\n{out}"
        );
        assert!(
            out.contains("USED_MAC = 42"),
            "expected USED_MAC definition:\n{out}"
        );
        assert_eq!(
            stats.macros_loaded, 1,
            "expected only USED_MAC loaded, got {}",
            stats.macros_loaded
        );
        assert!(
            (1..10).contains(&stats.procs_sliced),
            "expected 1..10 procs sliced, got {}",
            stats.procs_sliced
        );
    }

    #[test]
    fn children_lists_subtypes_in_dfs_order_and_respects_depth_limit() {
        let (dir, _db, conn) = build_fixture(
            "children_dfs",
            &[(
                "code/tree.dm",
                "/datum/a\n/datum/a/b\n/datum/a/b/d\n/datum/a/c\n",
            )],
        );
        let json_opts = QueryOpts {
            root: dir.path(),
            json: true,
            max_tokens: 2000,
            fold_macros: &[],
        };
        let jout = cmd_children(&conn, &json_opts, "/datum/a", None).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&jout).expect("valid JSON");
        let paths: Vec<&str> = parsed["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, vec!["/datum/a/b", "/datum/a/b/d", "/datum/a/c"]);

        let depth1_out = cmd_children(&conn, &json_opts, "/datum/a", Some(1)).unwrap();
        let depth1_json: serde_json::Value = serde_json::from_str(&depth1_out).unwrap();
        let depth1_paths: Vec<&str> = depth1_json["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["path"].as_str().unwrap())
            .collect();
        assert_eq!(depth1_paths, vec!["/datum/a/b", "/datum/a/c"]);

        let txt_opts = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 2000,
            fold_macros: &[],
        };
        let tout = cmd_children(&conn, &txt_opts, "/datum/a", None).unwrap();
        let ib = tout
            .find("/datum/a/b\n")
            .unwrap_or_else(|| tout.find("/datum/a/b ").unwrap());
        let id = tout.find("/datum/a/b/d").unwrap();
        let ic = tout.find("/datum/a/c").unwrap();
        assert!(ib < id && id < ic, "bad DFS text order:\n{tout}");
    }

    #[test]
    fn find_applies_filters_before_limit_reports_override_locations_and_recalls_suffixes() {
        let mut bulk = String::new();
        for i in 0..310 {
            bulk.push_str(&format!("/datum/reagent/r{i:03}\n"));
        }
        let mut act_bulk = String::new();
        for i in 0..10 {
            act_bulk.push_str(&format!("/datum/act_dir/proc/f{i}()\n\treturn 1\n"));
        }
        let (dir, _db, conn) = build_fixture(
            "find_filters_overrides",
            &[
                ("code/bulk.dm", &bulk),
                ("code/act_dir/bulk.dm", &act_bulk),
                (
                    "code/base.dm",
                    "#define DUP_M 1\n\n/datum/ov/proc/act()\n\treturn 1\n#undef DUP_M\n",
                ),
                ("code/chem.dm", "/datum/x/proc/acid_act()\n\treturn 1\n"),
                ("modular/extra.dm", "#define REAGENT_ONLY 1\n"),
                (
                    "modular/override.dm",
                    "\n\n\n\n\n\n\n\n\n\n#define DUP_M 2\n\n/datum/ov/act()\n\treturn 2\n",
                ),
            ],
        );
        let opts = QueryOpts {
            root: dir.path(),
            json: true,
            max_tokens: 4000,
            fold_macros: &[],
        };

        let by_kind = cmd_find(&conn, &opts, "reagent", Some(SymbolKind::Macro), None, 30).unwrap();
        let bk: serde_json::Value = serde_json::from_str(&by_kind).unwrap();
        assert!(
            bk["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["name"] == "REAGENT_ONLY"),
            "expected REAGENT_ONLY with --kind macro: {by_kind}"
        );

        let by_file = cmd_find(&conn, &opts, "reagent", None, Some("modular/"), 30).unwrap();
        let bf: serde_json::Value = serde_json::from_str(&by_file).unwrap();
        assert!(
            bf["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["name"] == "REAGENT_ONLY"),
            "expected REAGENT_ONLY with --file modular/: {by_file}"
        );

        let dup_m = cmd_find(&conn, &opts, "DUP_M", Some(SymbolKind::Macro), None, 10).unwrap();
        let dm_j: serde_json::Value = serde_json::from_str(&dup_m).unwrap();
        assert_eq!(dm_j["items"][0]["file"], "modular/override.dm");
        assert_eq!(dm_j["items"][0]["line"], 11);

        let ov_p = cmd_find(&conn, &opts, "act", Some(SymbolKind::Proc), None, 20).unwrap();
        let ov_j: serde_json::Value = serde_json::from_str(&ov_p).unwrap();
        let ov_item = ov_j["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["path"] == "/datum/ov/proc/act")
            .expect("expected /datum/ov/proc/act");
        assert_eq!(ov_item["file"], "modular/override.dm");
        assert_eq!(ov_item["line"], 13);

        let suf = cmd_find(&conn, &opts, "act", Some(SymbolKind::Proc), None, 5).unwrap();
        let suf_j: serde_json::Value = serde_json::from_str(&suf).unwrap();
        assert!(
            suf_j["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["path"] == "/datum/x/proc/acid_act"),
            "expected acid_act in suffix recall: {suf}"
        );
    }

    #[test]
    fn matching_escapes_underscore_literals_and_respects_file_path_boundaries() {
        let (dir, _db, conn) = build_fixture(
            "underscore_and_boundaries",
            &[
                ("code/test.dm", "/datum/a_b\n/datum/axb\n/datum/a/b\n"),
                ("code/my_test.dm", "/datum/other\n"),
            ],
        );
        let opts = QueryOpts {
            root: dir.path(),
            json: true,
            max_tokens: 2000,
            fold_macros: &[],
        };

        let ty = cmd_type(
            &conn,
            &opts,
            &["a_b".to_owned()],
            false,
            false,
            &[],
            true,
            true,
        )
        .unwrap();
        let ty_json: serde_json::Value = serde_json::from_str(&ty).unwrap();
        let ty_paths: Vec<&str> = ty_json["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["path"].as_str().unwrap())
            .collect();
        assert_eq!(ty_paths, vec!["/datum/a_b"]);

        let found = cmd_find(&conn, &opts, "a_b", None, None, 20).unwrap();
        let found_json: serde_json::Value = serde_json::from_str(&found).unwrap();
        let found_paths: Vec<&str> = found_json["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["path"].as_str().unwrap())
            .collect();
        assert!(
            found_paths.contains(&"/datum/a_b"),
            "expected /datum/a_b: {found_paths:?}"
        );
        assert!(
            !found_paths.contains(&"/datum/axb"),
            "unexpected /datum/axb: {found_paths:?}"
        );
        assert!(
            !found_paths.contains(&"/datum/a/b"),
            "unexpected /datum/a/b: {found_paths:?}"
        );

        let file_out = cmd_file(&conn, &opts, "test.dm").unwrap();
        let file_json: serde_json::Value = serde_json::from_str(&file_out).unwrap();
        assert_eq!(file_json["file"], "code/test.dm");
    }

    #[test]
    fn ambiguous_type_and_children_queries_report_all_candidates() {
        let (dir, _db, conn) = build_fixture(
            "ambiguity",
            &[("code/items.dm", "/datum/sub/item\n/obj/sub/item\n")],
        );
        let opts = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 2000,
            fold_macros: &[],
        };
        let ty_amb = cmd_type(
            &conn,
            &opts,
            &["/sub/item".to_owned()],
            false,
            false,
            &[],
            true,
            true,
        )
        .unwrap();
        assert!(
            ty_amb.contains("/datum/sub/item") && ty_amb.contains("/obj/sub/item"),
            "expected ambiguity:\n{ty_amb}"
        );
        let ch_amb = cmd_children(&conn, &opts, "/sub/item", None).unwrap();
        assert!(
            ch_amb.contains("/datum/sub/item") && ch_amb.contains("/obj/sub/item"),
            "expected ambiguity:\n{ch_amb}"
        );
    }

    #[test]
    fn refs_tracks_var_initializer_types_and_lowercase_macros() {
        let (dir, _db, conn) = build_fixture(
            "var_refs_lowercase_macros",
            &[(
                "code/base.dm",
                indoc! {r#"
                    #define span_warning(t) t
                    #define custom_weight 10
                    #define VAR_ONLY_MACRO 5
                    /datum/item/alpha
                    /datum/item/beta
                    /datum/item/gamma
                    /datum/box
                        var/list/items = list(/datum/item/alpha, /datum/item/beta)
                        var/static/list/sitems = list(/datum/item/gamma)
                        var/rate = 2 * VAR_ONLY_MACRO
                    /datum/box/proc/notify()
                        var/m = span_warning("hi")
                        return m ? custom_weight : 0
                "#},
            )],
        );
        let opts = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 4000,
            fold_macros: &[],
        };

        for (sym, kind) in [
            ("span_warning", RefKind::Macro),
            ("custom_weight", RefKind::Macro),
            ("VAR_ONLY_MACRO", RefKind::Macro),
            ("/datum/item/alpha", RefKind::Type),
            ("/datum/item/beta", RefKind::Type),
            ("/datum/item/gamma", RefKind::Type),
        ] {
            let r = cmd_refs(&conn, &opts, sym, Some(kind), None, false).unwrap();
            assert!(
                r.contains("code/base.dm"),
                "expected ref to {sym} ({kind:?}) in code/base.dm, got:\n{r}"
            );
        }

        let proc_out = cmd_proc(
            &conn,
            &opts,
            &["notify".to_owned()],
            Some("box"),
            None,
            true,
            false,
            false,
            MacroMode::Smart,
            false,
            false,
        )
        .unwrap();
        let (_, macros_section) = proc_out
            .split_once("[macros]")
            .unwrap_or_else(|| panic!("missing [macros] section in:\n{proc_out}"));
        assert!(
            macros_section.contains("span_warning(t) = t"),
            "expected span_warning in [macros]:\n{macros_section}"
        );
        assert!(
            macros_section.contains("custom_weight = 10"),
            "expected custom_weight in [macros]:\n{macros_section}"
        );
    }

    #[test]
    fn status_reports_git_clean_and_dirty_worktree() {
        let (dir, db_path, _conn) = build_fixture("status_dirty", &[("code/a.dm", "/datum/a\n")]);
        run_git(dir.path(), &["init"]);
        run_git(dir.path(), &["config", "user.email", "test@example.com"]);
        run_git(dir.path(), &["config", "user.name", "Test"]);
        run_git(dir.path(), &["add", "test.dme", "code/a.dm"]);
        run_git(dir.path(), &["commit", "-m", "init"]);

        build_index(dir.path(), None, &db_path).unwrap();
        let conn = open_readonly(&db_path).unwrap();
        let jopts = QueryOpts {
            root: dir.path(),
            json: true,
            max_tokens: 2000,
            fold_macros: &[],
        };
        let topts = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 2000,
            fold_macros: &[],
        };

        let clean: serde_json::Value =
            serde_json::from_str(&cmd_status(&conn, &jopts, &db_path, None).unwrap()).unwrap();
        assert_eq!(clean["dirty"], false);
        assert_eq!(clean["stale"], false);

        let other_dme = dir.path().join("other.dme");
        let switched_dme: serde_json::Value =
            serde_json::from_str(&cmd_status(&conn, &jopts, &db_path, Some(&other_dme)).unwrap())
                .unwrap();
        assert_eq!(switched_dme["stale"], true);

        fs::write(dir.path().join("code/a.dm"), "/datum/a\n/datum/b\n").unwrap();
        let dirty_j: serde_json::Value =
            serde_json::from_str(&cmd_status(&conn, &jopts, &db_path, None).unwrap()).unwrap();
        assert_eq!(dirty_j["dirty"], true);
        let dirty_t = cmd_status(&conn, &topts, &db_path, None).unwrap();
        assert!(
            dirty_t.contains("dirty=true"),
            "expected dirty=true in:\n{dirty_t}"
        );
    }

    #[test]
    fn token_budget_truncation_reports_accurate_totals_for_file_and_type() {
        let mut macs = String::new();
        for i in 0..10 {
            macs.push_str(&format!("#define FM_{i} {i}\n"));
        }
        let mut vars = String::from("/datum/many_vars\n");
        for i in 0..10 {
            vars.push_str(&format!("\tvar/v_{i} = {i}\n"));
        }
        let (dir, _db, conn) = build_fixture(
            "truncation_totals",
            &[("code/a.dm", &format!("{macs}{vars}"))],
        );
        let tight = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 30,
            fold_macros: &[],
        };
        let fout = cmd_file(&conn, &tight, "code/a.dm").unwrap();
        assert!(
            fout.contains("/11 shown"),
            "bad file truncation total:\n{fout}"
        );
        let tout = cmd_type(
            &conn,
            &tight,
            &["/datum/many_vars".to_owned()],
            false,
            false,
            &[],
            false,
            true,
        )
        .unwrap();
        assert!(
            tout.contains("/11 shown"),
            "bad type truncation total:\n{tout}"
        );
    }

    #[test]
    fn json_contract_enforces_compact_budget_trailing_newline_and_not_found_schema() {
        let mut macros_src = String::new();
        for i in 0..30 {
            macros_src.push_str(&format!("#define BIG_MACRO_{i:02} {i}\n"));
        }
        let (dir, db_path, conn) = build_fixture(
            "json_contract",
            &[(
                "code/a.dm",
                &format!(
                    "{macros_src}/datum/dup\n/obj/dup\n/datum/unique_ok\n#define REM 2.5\n/datum/unique_ok/proc/p1()\n\treturn REM\n"
                ),
            )],
        );
        let jopts = QueryOpts {
            root: dir.path(),
            json: true,
            max_tokens: 2000,
            fold_macros: &[],
        };

        let all_cmds = [
            cmd_status(&conn, &jopts, &db_path, None).unwrap(),
            cmd_find(&conn, &jopts, "unique", None, None, 10).unwrap(),
            cmd_file(&conn, &jopts, "code/a.dm").unwrap(),
            cmd_type(
                &conn,
                &jopts,
                &["/datum/unique_ok".to_owned()],
                false,
                false,
                &[],
                true,
                true,
            )
            .unwrap(),
            cmd_proc(
                &conn,
                &jopts,
                &["p1".to_owned()],
                None,
                None,
                false,
                false,
                false,
                MacroMode::Smart,
                false,
                false,
            )
            .unwrap(),
            cmd_macro(&conn, &jopts, &["REM".to_owned()], MAX_NESTED_MACRO_DEPTH).unwrap(),
            cmd_refs(&conn, &jopts, "REM", None, None, false).unwrap(),
            cmd_children(&conn, &jopts, "/datum/unique_ok", None).unwrap(),
        ];
        for (idx, out) in all_cmds.iter().enumerate() {
            assert!(
                out.ends_with('\n'),
                "command #{idx} JSON output missing trailing newline: {out:?}"
            );
            serde_json::from_str::<serde_json::Value>(out).expect("valid JSON");
        }

        for (name, target, out) in [
            (
                "type",
                "/no/such",
                cmd_type(
                    &conn,
                    &jopts,
                    &["/no/such".to_owned()],
                    false,
                    false,
                    &[],
                    true,
                    true,
                )
                .unwrap(),
            ),
            (
                "file",
                "no_such.dm",
                cmd_file(&conn, &jopts, "no_such.dm").unwrap(),
            ),
            (
                "children",
                "/no/such",
                cmd_children(&conn, &jopts, "/no/such", None).unwrap(),
            ),
            (
                "proc",
                "no_such",
                cmd_proc(
                    &conn,
                    &jopts,
                    &["no_such".to_owned()],
                    None,
                    None,
                    false,
                    false,
                    false,
                    MacroMode::Smart,
                    false,
                    false,
                )
                .unwrap(),
            ),
            (
                "macro",
                "NO_SUCH",
                cmd_macro(
                    &conn,
                    &jopts,
                    &["NO_SUCH".to_owned()],
                    MAX_NESTED_MACRO_DEPTH,
                )
                .unwrap(),
            ),
        ] {
            assert!(
                out.ends_with('\n'),
                "{name} not-found JSON missing trailing newline"
            );
            let v: serde_json::Value =
                serde_json::from_str(&out).expect("not-found must return valid JSON");
            assert_eq!(v["items"], serde_json::json!([]), "{name} items");
            assert_eq!(v["total"], 0, "{name} total");
            assert_eq!(v["shown"], 0, "{name} shown");
            assert_eq!(v["missing"], serde_json::json!([target]), "{name} missing");
        }

        let ty_amb = cmd_type(
            &conn,
            &jopts,
            &["dup".to_owned()],
            false,
            false,
            &[],
            true,
            true,
        )
        .unwrap();
        let ta: serde_json::Value = serde_json::from_str(&ty_amb).unwrap();
        assert!(!ta["ambiguous"].as_array().unwrap_or(&vec![]).is_empty());

        let ty_mix = cmd_type(
            &conn,
            &jopts,
            &["unique_ok".to_owned(), "dup".to_owned()],
            false,
            false,
            &[],
            true,
            true,
        )
        .unwrap();
        let tm: serde_json::Value = serde_json::from_str(&ty_mix).unwrap();
        assert_eq!(tm["items"].as_array().unwrap().len(), 1);
        assert!(!tm["ambiguous"].as_array().unwrap_or(&vec![]).is_empty());

        let ch_amb = cmd_children(&conn, &jopts, "dup", None).unwrap();
        let ca: serde_json::Value = serde_json::from_str(&ch_amb).unwrap();
        assert!(!ca["ambiguous"].as_array().unwrap_or(&vec![]).is_empty());

        let mac = cmd_macro(
            &conn,
            &jopts,
            &["REM".to_owned(), "MISSING_MACRO".to_owned()],
            MAX_NESTED_MACRO_DEPTH,
        )
        .unwrap();
        let mc: serde_json::Value = serde_json::from_str(&mac).unwrap();
        assert_eq!(mc["missing"], serde_json::json!(["MISSING_MACRO"]));

        let tight = QueryOpts {
            root: dir.path(),
            json: true,
            max_tokens: 60,
            fold_macros: &[],
        };
        let fout = cmd_file(&conn, &tight, "code/a.dm").unwrap();
        assert!(
            !fout.contains("\n  "),
            "expected compact JSON, got:\n{fout}"
        );
        let fj: serde_json::Value = serde_json::from_str(&fout).expect("valid JSON");
        assert_eq!(fj["truncated"], true);
        assert!(fj["shown"].as_u64().unwrap() < 30);
        assert!(
            estimate_tokens(&fout) <= 60,
            "cmd_file --json exceeded budget: {} tok",
            estimate_tokens(&fout)
        );

        let items: Vec<String> = (0..20).map(|i| format!("item_value_{i:02}")).collect();
        let packed = pack_json_items(items, 80).unwrap();
        let pj: serde_json::Value = serde_json::from_str(&packed).unwrap();
        assert_eq!(pj["truncated"], true);
        assert!(
            !packed.contains("\n  "),
            "expected compact JSON, got:\n{packed}"
        );
        assert!(
            estimate_tokens(&packed) <= 80,
            "pack_json_items exceeded budget: {} tok",
            estimate_tokens(&packed)
        );

        let sj: serde_json::Value =
            serde_json::from_str(&cmd_status(&conn, &jopts, &db_path, None).unwrap()).unwrap();
        for key in ["files", "types", "procs", "vars", "macros", "refs"] {
            assert!(
                sj[key].is_u64(),
                "status field {key} must be integer, got {}",
                sj[key]
            );
        }
    }

    #[test]
    fn type_inherited_skips_datum_root_by_default_and_formats_compact_sections() {
        let (dir, _db, conn) = build_fixture(
            "type_root_and_format",
            &[
                (
                    "code/datum.dm",
                    indoc! {r#"
                        /datum
                            var/_internal_id = 0
                        /datum/proc/root_helper()
                            return 0
                    "#},
                ),
                (
                    "code/reagents.dm",
                    indoc! {r#"
                        /datum/reagent
                            var/rate = 1
                        /datum/reagent/proc/tick()
                            return rate
                        /datum/reagent/med
                            var/power = 5
                        /datum/reagent/med/proc/heal()
                            return power
                    "#},
                ),
                (
                    "modular/med_ov.dm",
                    indoc! {r#"
                        /datum/reagent/med
                            power = 8
                    "#},
                ),
            ],
        );
        let opts = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 4000,
            fold_macros: &[],
        };

        // Default --inherited skips /datum root boilerplate while keeping /datum/reagent.
        let inh = cmd_type(
            &conn,
            &opts,
            &["/datum/reagent/med".to_owned()],
            true,
            false,
            &[],
            false,
            false,
        )
        .unwrap();
        assert!(inh.contains("chain: /datum -> /datum/reagent -> /datum/reagent/med"));
        assert!(inh.contains("rate = 1"), "expected parent var:\n{inh}");
        assert!(inh.contains("tick()"), "expected parent proc:\n{inh}");
        assert!(
            !inh.contains("_internal_id"),
            "must skip /datum var:\n{inh}"
        );
        assert!(
            !inh.contains("root_helper"),
            "must skip /datum proc:\n{inh}"
        );
        // Section headers and same-file shorthand vs override full path.
        assert!(inh.contains("  vars:\n"), "missing vars section:\n{inh}");
        assert!(inh.contains("  procs:\n"), "missing procs section:\n{inh}");
        assert!(
            inh.contains("[:2 via /datum/reagent]") || inh.contains("[:3 via /datum/reagent]"),
            "expected same-file shorthand for parent in same file:\n{inh}"
        );
        assert!(
            inh.contains("[modular/med_ov.dm:2]"),
            "expected full path for override file:\n{inh}"
        );

        // --include-root brings back /datum members.
        let with_root = cmd_type(
            &conn,
            &opts,
            &["/datum/reagent/med".to_owned()],
            true,
            true,
            &[],
            false,
            false,
        )
        .unwrap();
        assert!(with_root.contains("_internal_id"));
        assert!(with_root.contains("root_helper"));

        // Direct query on /datum --inherited still includes /datum itself.
        let datum_direct = cmd_type(
            &conn,
            &opts,
            &["/datum".to_owned()],
            true,
            false,
            &[],
            false,
            false,
        )
        .unwrap();
        assert!(datum_direct.contains("_internal_id"));

        // Multiple types are separated by a blank line.
        let multi = cmd_type(
            &conn,
            &opts,
            &["/datum/reagent".to_owned(), "/datum/reagent/med".to_owned()],
            false,
            false,
            &[],
            false,
            false,
        )
        .unwrap();
        assert!(
            multi.contains("\n\ntype /datum/reagent/med\n"),
            "expected blank line between types:\n{multi}"
        );
    }

    #[test]
    fn proc_owner_exact_subtree_substring_and_inherited_hints() {
        let (dir, _db, conn) = build_fixture(
            "proc_owner_and_inherited",
            &[(
                "code/reagents.dm",
                indoc! {r#"
                    /datum/reagent/proc/on_mob_life()
                        return 1
                    /datum/reagent/medicine/on_mob_life()
                        return 2
                    /datum/reagent/inverse/on_mob_life()
                        return 3
                    /datum/reagent/inverse/sal_acid
                    /datum/reagent/inverse/sal_acid/proc/on_hydro()
                        return 4
                "#},
            )],
        );
        let opts = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 4000,
            fold_macros: &[],
        };

        // Leading '/' matches exact owner only.
        let exact = cmd_proc(
            &conn,
            &opts,
            &["on_mob_life".to_owned()],
            Some("/datum/reagent"),
            None,
            false,
            false,
            false,
            MacroMode::Smart,
            false,
            false,
        )
        .unwrap();
        assert!(exact.contains("/datum/reagent/proc/on_mob_life"));
        assert!(
            !exact.contains("/datum/reagent/medicine"),
            "exact --owner must not match subtypes:\n{exact}"
        );

        // Trailing '/*' matches subtree.
        let subtree = cmd_proc(
            &conn,
            &opts,
            &["on_mob_life".to_owned()],
            Some("/datum/reagent/*"),
            None,
            false,
            false,
            false,
            MacroMode::Smart,
            false,
            false,
        )
        .unwrap();
        assert!(subtree.contains("/datum/reagent/proc/on_mob_life"));
        assert!(subtree.contains("/datum/reagent/medicine/proc/on_mob_life"));
        assert!(subtree.contains("/datum/reagent/inverse/proc/on_mob_life"));

        // Non-leading '/' stays substring match.
        let sub = cmd_proc(
            &conn,
            &opts,
            &["on_mob_life".to_owned()],
            Some("reagent"),
            None,
            false,
            false,
            false,
            MacroMode::Smart,
            false,
            false,
        )
        .unwrap();
        assert!(sub.contains("/datum/reagent/medicine/proc/on_mob_life"));

        // Exact owner without direct override emits inherited hint instead of silent omission.
        let inh_only = cmd_proc(
            &conn,
            &opts,
            &["on_mob_life".to_owned()],
            Some("/datum/reagent/inverse/sal_acid"),
            None,
            true,
            false,
            false,
            MacroMode::Smart,
            false,
            false,
        )
        .unwrap();
        assert!(
            inh_only.contains("inherited: /datum/reagent/inverse/sal_acid/proc/on_mob_life -> /datum/reagent/inverse/proc/on_mob_life"),
            "expected inherited hint:\n{inh_only}"
        );

        // Mixed direct + inherited targets show both the inherited hint and the direct code block.
        let mixed = cmd_proc(
            &conn,
            &opts,
            &["on_mob_life".to_owned(), "on_hydro".to_owned()],
            Some("/datum/reagent/inverse/sal_acid"),
            None,
            true,
            false,
            false,
            MacroMode::Smart,
            false,
            false,
        )
        .unwrap();
        assert!(mixed.contains("inherited: /datum/reagent/inverse/sal_acid/proc/on_mob_life"));
        assert!(mixed.contains("=== /datum/reagent/inverse/sal_acid/proc/on_hydro()"));
    }

    #[test]
    fn proc_code_expands_multiline_macro_proc_definitions() {
        let (dir, _db, conn) = build_fixture(
            "proc_multiline_macro",
            &[(
                "code/globals.dm",
                indoc! {r#"
                    #define GLOBAL_LIST_INIT(X, Val) /datum/global_vars/proc/Init##X() { return Val }
                    GLOBAL_LIST_INIT(blacklist, list(
                        /datum/a,
                        /datum/b,
                    ))
                "#},
            )],
        );
        let opts = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 4000,
            fold_macros: &[],
        };
        let out = cmd_proc(
            &conn,
            &opts,
            &["Initblacklist".to_owned()],
            None,
            None,
            true,
            false,
            false,
            MacroMode::Smart,
            false,
            false,
        )
        .unwrap();
        assert!(out.contains("/datum/a"), "expected expanded body:\n{out}");
        assert!(out.contains("/datum/b"), "expected expanded body:\n{out}");
        assert!(
            out.contains("code/globals.dm:2-5"),
            "expected expanded range:\n{out}"
        );
    }

    #[test]
    fn refs_tracks_member_var_usages_in_procs_and_skips_locals_and_decls() {
        let (dir, _db, conn) = build_fixture(
            "var_refs",
            &[
                (
                    "code/reagents.dm",
                    indoc! {r#"
                        /datum/reagent
                            var/overdose_threshold = 0
                        /datum/reagent/proc/on_mob_add()
                            overdose_threshold += 5
                        /datum/reagent/sal_acid
                            overdose_threshold = 25
                    "#},
                ),
                (
                    "code/holder.dm",
                    indoc! {r#"
                        /datum/holder/proc/tick(datum/reagent/R)
                            var/overdose_threshold = 99
                            if(R.overdose_threshold && /datum/reagent::overdose_threshold >= 0)
                                return overdose_threshold
                    "#},
                ),
            ],
        );
        let opts = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 4000,
            fold_macros: &[],
        };
        let out = cmd_refs(
            &conn,
            &opts,
            "overdose_threshold",
            Some(RefKind::Var),
            None,
            false,
        )
        .unwrap();
        // Unscoped member var in on_mob_add (line 4), NOT type var decl/override (lines 2, 6).
        assert!(
            out.contains("/datum/reagent/on_mob_add  [code/reagents.dm:4]"),
            "expected only proc body usage in reagents.dm:\n{out}"
        );
        // Scoped R.overdose_threshold & static /datum/reagent::overdose_threshold (line 3),
        // NOT local var `overdose_threshold` on line 4.
        assert!(
            out.contains("/datum/holder/tick  [code/holder.dm:3]"),
            "expected only member/static usage on line 3 in holder.dm:\n{out}"
        );
    }

    #[test]
    fn refs_resolves_qualified_member_paths_with_tiers_overrides_and_zero_drops() {
        let (dir, _db, conn) = build_fixture(
            "qualified_refs",
            &[
                (
                    "code/organ.dm",
                    indoc! {r#"
                        /datum/organ
                            var/base_timer = 10
                        /datum/organ/proc/parent_tick()
                            return base_timer
                        /datum/organ/zombie
                            var/revive_time = 100
                        /datum/organ/zombie/proc/check_revive()
                            return revive_time
                        /datum/organ/zombie/fast
                            revive_time = 25
                    "#},
                ),
                (
                    "code/coref.dm",
                    indoc! {r#"
                        /datum/handler/proc/inspect(datum/organ/zombie/Z)
                            var/t = /datum/organ/zombie
                            return Z.revive_time + (t ? 1 : 0)
                    "#},
                ),
                (
                    "code/other.dm",
                    indoc! {r#"
                        /datum/unrelated
                            var/revive_time = 999
                            var/base_timer = 55
                        /datum/unrelated/proc/do_stuff()
                            return revive_time + base_timer
                    "#},
                ),
                (
                    "code/globals.dm",
                    indoc! {r#"
                        var/global_flag = 1
                        /proc/global_helper()
                            return global_flag
                        /datum/caller/proc/run()
                            return global_helper() + global_flag
                        /datum/hybrid
                            var/shared = 1
                        /datum/hybrid/proc/shared()
                            return 2
                        /datum/hybrid/proc/use_both()
                            return shared + shared()
                        /datum/hybrid/verb/do_verb()
                            return 3
                        /datum/hybrid/proc/call_verb()
                            return do_verb()
                    "#},
                ),
            ],
        );
        let opts = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 4000,
            fold_macros: &[],
        };
        let jopts = QueryOpts {
            root: dir.path(),
            json: true,
            max_tokens: 4000,
            fold_macros: &[],
        };

        // 1. /type/var, /type.var, /type/var/name all resolve to tiered refs + subtype override.
        for sym in [
            "/datum/organ/zombie/revive_time",
            "/datum/organ/zombie.revive_time",
            "/datum/organ/zombie/var/revive_time",
        ] {
            let out = cmd_refs(&conn, &opts, sym, None, None, false).unwrap();
            assert!(
                out.contains(&format!("[resolved {sym} -> var 'revive_time'")),
                "missing resolved header for {sym}:\n{out}"
            );
            assert!(
                out.contains("hierarchy: 1, co-ref: 1, other: 1; overrides: 1"),
                "{out}"
            );
            let h_pos = out.find("[hierarchy]").unwrap();
            let ov_pos = out.find("[overrides]").unwrap();
            let c_pos = out.find("[co-ref]").unwrap();
            let o_pos = out.find("[other]").unwrap();
            assert!(h_pos < ov_pos && ov_pos < c_pos && c_pos < o_pos, "{out}");
            assert!(
                out.contains("/datum/organ/zombie/check_revive  [code/organ.dm:8]"),
                "{out}"
            );
            assert!(
                out.contains("/datum/organ/zombie/fast  revive_time = 25  [code/organ.dm:10]"),
                "{out}"
            );
            assert!(
                out.contains("/datum/handler/inspect  [code/coref.dm:3]"),
                "{out}"
            );
            assert!(
                out.contains("/datum/unrelated/do_stuff  [code/other.dm:5]"),
                "{out}"
            );
        }

        // 2. Inherited var puts parent's proc ref in [hierarchy] and unrelated ref in [other].
        let inh = cmd_refs(
            &conn,
            &opts,
            "/datum/organ/zombie/base_timer",
            None,
            None,
            false,
        )
        .unwrap();
        assert!(inh.contains("hierarchy: 1, co-ref: 0, other: 1"), "{inh}");
        let h_pos = inh.find("[hierarchy]").unwrap();
        let o_pos = inh.find("[other]").unwrap();
        assert!(h_pos < o_pos, "{inh}");
        assert!(
            inh.contains("/datum/organ/parent_tick  [code/organ.dm:4]"),
            "{inh}"
        );
        assert!(
            inh.contains("/datum/unrelated/do_stuff  [code/other.dm:5]"),
            "{inh}"
        );

        // 3. Qualified proc/verb and global paths.
        let proc_out = cmd_refs(
            &conn,
            &opts,
            "/datum/hybrid/verb/do_verb",
            None,
            None,
            false,
        )
        .unwrap();
        assert!(proc_out.contains("-> proc 'do_verb'"), "{proc_out}");
        assert!(
            proc_out.contains("/datum/hybrid/call_verb  [code/globals.dm:15]"),
            "{proc_out}"
        );

        let both_out = cmd_refs(&conn, &opts, "/datum/hybrid/shared", None, None, false).unwrap();
        assert!(both_out.contains("-> var/proc 'shared'"), "{both_out}");
        assert!(both_out.contains("(var)"), "{both_out}");
        assert!(both_out.contains("(proc)"), "{both_out}");

        let gproc_out = cmd_refs(&conn, &opts, "/proc/global_helper", None, None, false).unwrap();
        assert!(
            gproc_out.contains("-> global proc 'global_helper'"),
            "{gproc_out}"
        );
        assert!(
            gproc_out.contains("/datum/caller/run  [code/globals.dm:5]"),
            "{gproc_out}"
        );

        let gvar_out = cmd_refs(&conn, &opts, "/var/global_flag", None, None, false).unwrap();
        assert!(
            gvar_out.contains("-> global var 'global_flag'"),
            "{gvar_out}"
        );
        assert!(
            gvar_out.contains("global_helper  [code/globals.dm:3]"),
            "{gvar_out}"
        );
        assert!(
            gvar_out.contains("/datum/caller/run  [code/globals.dm:5]"),
            "{gvar_out}"
        );

        // 4. Real type path stays exact lookup (not split into parent + member).
        let exact_type = cmd_refs(&conn, &opts, "/datum/organ/zombie", None, None, false).unwrap();
        assert!(!exact_type.contains("[resolved"), "{exact_type}");
        assert!(
            exact_type.contains("/datum/handler/inspect  [code/coref.dm:2]"),
            "{exact_type}"
        );

        // 5. Nonexistent member still returns no refs found.
        let missing = cmd_refs(
            &conn,
            &opts,
            "/datum/organ/zombie/no_such_var",
            None,
            None,
            false,
        )
        .unwrap();
        assert!(
            missing.contains("no refs found for '/datum/organ/zombie/no_such_var'"),
            "{missing}"
        );

        // 6. --file filter applies to both refs and overrides.
        let filtered = cmd_refs(
            &conn,
            &opts,
            "/datum/organ/zombie/revive_time",
            None,
            Some("organ.dm"),
            false,
        )
        .unwrap();
        assert!(
            filtered.contains("hierarchy: 1, co-ref: 0, other: 0; overrides: 1"),
            "{filtered}"
        );
        let filtered_other = cmd_refs(
            &conn,
            &opts,
            "/datum/organ/zombie/revive_time",
            None,
            Some("other.dm"),
            false,
        )
        .unwrap();
        assert!(
            filtered_other.contains("hierarchy: 0, co-ref: 0, other: 1"),
            "{filtered_other}"
        );
        assert!(!filtered_other.contains("[overrides]"), "{filtered_other}");

        // 7. --json includes tier/value for qualified lookups and omits tier for exact lookups.
        let qjson: serde_json::Value = serde_json::from_str(
            &cmd_refs(
                &conn,
                &jopts,
                "/datum/organ/zombie/revive_time",
                None,
                None,
                false,
            )
            .unwrap(),
        )
        .unwrap();
        let tiers: Vec<&str> = qjson["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["tier"].as_str().unwrap())
            .collect();
        assert_eq!(tiers, vec!["hierarchy", "override", "co_ref", "other"]);
        assert_eq!(qjson["items"][1]["value"].as_str(), Some("25"));

        let ejson: serde_json::Value = serde_json::from_str(
            &cmd_refs(&conn, &jopts, "/datum/organ/zombie", None, None, false).unwrap(),
        )
        .unwrap();
        assert!(ejson["items"][0].get("tier").is_none());

        // 8. --max-tokens truncation preserves high-priority items ahead of [other].
        let tiny_opts = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 45,
            fold_macros: &[],
        };
        let trunc = cmd_refs(
            &conn,
            &tiny_opts,
            "/datum/organ/zombie/revive_time",
            None,
            None,
            false,
        )
        .unwrap();
        assert!(trunc.contains("[hierarchy]"), "{trunc}");
        assert!(trunc.contains("[truncated:"), "{trunc}");
        assert!(trunc.contains("/4 shown"), "{trunc}");
        assert!(!trunc.contains("[other]"), "{trunc}");
    }

    #[test]
    fn sql_supports_schema_readonly_queries_json_budget_and_blocks_writes() {
        let (dir, _db, conn) = build_fixture(
            "sql_escape_hatch",
            &[(
                "code/reagents.dm",
                indoc! {r#"
                    /datum/reagent/a
                        var/ph = 2.1
                        var/overdose_threshold = 0
                    /datum/reagent/b
                        var/ph = 7.0
                        var/overdose_threshold = 30
                "#},
            )],
        );
        let opts = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 2000,
            fold_macros: &[],
        };
        let jopts = QueryOpts {
            root: dir.path(),
            json: true,
            max_tokens: 2000,
            fold_macros: &[],
        };

        let schema = cmd_sql(&conn, &opts, None, true).unwrap();
        assert!(schema.contains("CREATE TABLE types"));
        assert!(schema.contains("CREATE TABLE type_vars"));
        assert!(schema.contains("CREATE TABLE refs"));
        assert!(!schema.contains("symbols_fts_content"));

        let txt = cmd_sql(
            &conn,
            &opts,
            Some(
                "SELECT type_path, const_value FROM type_vars WHERE name = 'ph' ORDER BY type_path",
            ),
            false,
        )
        .unwrap();
        assert!(txt.starts_with("type_path\tconst_value\n"), "got:\n{txt}");
        assert!(txt.contains("/datum/reagent/a\t2.1\n"));
        assert!(txt.contains("/datum/reagent/b\t7\n") || txt.contains("/datum/reagent/b\t7.0\n"));

        let js = cmd_sql(
            &conn,
            &jopts,
            Some("SELECT type_path, CAST(const_value AS REAL) AS ph FROM type_vars WHERE name = 'ph' ORDER BY type_path"),
            false,
        )
        .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&js).expect("valid JSON");
        assert_eq!(parsed["total"], 2);
        assert_eq!(parsed["items"][0]["type_path"], "/datum/reagent/a");

        // Write statement must be rejected.
        assert!(cmd_sql(&conn, &opts, Some("DELETE FROM types"), false).is_err());

        // Empty result returns clean marker.
        let empty = cmd_sql(
            &conn,
            &opts,
            Some("SELECT path FROM types WHERE path = '/none'"),
            false,
        )
        .unwrap();
        assert_eq!(empty, "0 rows\n");
    }

    #[test]
    fn nested_include_preserves_load_order_for_procs_macros_and_override_files() {
        let dir = tempfile::tempdir().expect("create temp dir");
        std::fs::write(dir.path().join("test.dme"), "#include \"a.dm\"\n").unwrap();
        std::fs::write(
            dir.path().join("b.dm"),
            indoc! {r#"
                #undef NESTED_VAL
                #define NESTED_VAL 2
                /datum/nested_widget/run()
                    . = ..()
                    return . + 10
                /datum/after_only
                    var/base = 1
            "#},
        )
        .unwrap();
        std::fs::write(
            dir.path().join("a.dm"),
            indoc! {r#"
                #define NESTED_VAL 1
                /datum/nested_widget
                /datum/nested_widget/proc/run()
                    return 1
                #include "b.dm"
                #undef NESTED_VAL
                #define NESTED_VAL 3
                /datum/nested_widget/run()
                    . = ..()
                    return . + NESTED_VAL
                /datum/after_only
                    var/extra = 2
            "#},
        )
        .unwrap();

        let db_path = dir.path().join("index.sqlite");
        build_index(dir.path(), Some(&dir.path().join("test.dme")), &db_path).unwrap();
        let conn = open_readonly(&db_path).unwrap();
        let jopts = QueryOpts {
            root: dir.path(),
            json: true,
            max_tokens: 4000,
            fold_macros: &[],
        };

        // 1. procs.load_order must strictly align with override_index across nested #include.
        let mut stmt = conn
            .prepare(
                "SELECT f.rel_path, p.line_start, p.override_index, p.load_order
                 FROM procs p JOIN files f ON p.file_id = f.id
                 WHERE p.owner_path = '/datum/nested_widget' AND p.name = 'run'
                 ORDER BY p.override_index",
            )
            .unwrap();
        let proc_rows: Vec<(String, i64, i64, i64)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(proc_rows.len(), 3);
        assert_eq!(proc_rows[0].0, "a.dm");
        assert_eq!(proc_rows[1].0, "b.dm");
        assert_eq!(proc_rows[2].0, "a.dm");
        assert!(
            proc_rows[0].3 < proc_rows[1].3 && proc_rows[1].3 < proc_rows[2].3,
            "load_order must increase with override_index: {proc_rows:?}"
        );

        // 2. cmd_type must pick the final post-include override in a.dm, not b.dm.
        let type_json = cmd_type(
            &conn,
            &jopts,
            &["/datum/nested_widget".to_owned()],
            false,
            false,
            &[],
            false,
            false,
        )
        .unwrap();
        let type_val: serde_json::Value = serde_json::from_str(&type_json).unwrap();
        let run_proc = &type_val["items"][0]["procs"][0];
        assert_eq!(run_proc["name"], "run");
        assert_eq!(run_proc["file"], "a.dm");
        assert_eq!(run_proc["line_start"], proc_rows[2].1);
        assert_eq!(run_proc["override_count"], 3);

        // 3. override_files for /datum/after_only must order b.dm (defining) before a.dm (post-include).
        let after_json = cmd_type(
            &conn,
            &jopts,
            &["/datum/after_only".to_owned()],
            false,
            false,
            &[],
            false,
            false,
        )
        .unwrap();
        let after_val: serde_json::Value = serde_json::from_str(&after_json).unwrap();
        let ov_files: Vec<&str> = after_val["items"][0]["override_files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(ov_files, vec!["b.dm", "a.dm"]);

        // 4. cmd_macro must list NESTED_VAL definitions in true chronological order: 1 -> 2 -> 3.
        let macro_json = cmd_macro(
            &conn,
            &jopts,
            &["NESTED_VAL".to_owned()],
            MAX_NESTED_MACRO_DEPTH,
        )
        .unwrap();
        let macro_val: serde_json::Value = serde_json::from_str(&macro_json).unwrap();
        let bodies: Vec<&str> = macro_val["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["body"].as_str().unwrap())
            .collect();
        assert_eq!(bodies, vec!["1", "2", "3"]);

        // 5. cmd_find must point NESTED_VAL to the latest post-include definition in a.dm (line 7).
        let find_json = cmd_find(
            &conn,
            &jopts,
            "NESTED_VAL",
            Some(SymbolKind::Macro),
            None,
            10,
        )
        .unwrap();
        let find_val: serde_json::Value = serde_json::from_str(&find_json).unwrap();
        assert_eq!(find_val["items"][0]["file"], "a.dm");
        assert_eq!(find_val["items"][0]["line"], 7);

        // 6. cmd_proc --with-parents must resolve the latest NESTED_VAL (= 3) and parent chain.
        let proc_json = cmd_proc(
            &conn,
            &jopts,
            &["/datum/nested_widget/proc/run".to_owned()],
            None,
            None,
            true,
            false,
            true,
            MacroMode::Smart,
            false,
            false,
        )
        .unwrap();
        let proc_val: serde_json::Value = serde_json::from_str(&proc_json).unwrap();
        let top = &proc_val["items"][0];
        assert_eq!(top["file"], "a.dm");
        assert_eq!(top["override_index"], 2);
        assert_eq!(top["macros"][0]["name"], "NESTED_VAL");
        assert_eq!(top["macros"][0]["body"], "3");
    }

    #[test]
    fn proc_with_parents_uses_verb_kind_in_parent_def() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let dme = root.join("test.dme");
        let dm = root.join("verbs.dm");
        std::fs::write(&dme, "#include \"verbs.dm\"\n").unwrap();
        std::fs::write(
            &dm,
            "/mob/base\n\tverb/say_hi()\n\t\treturn \"hi\"\n\n/mob/base/child\n\tverb/say_hi()\n\t\treturn ..()\n",
        )
        .unwrap();

        let db_path = root.join("idx.sqlite");
        build_index(root, Some(&dme), &db_path).unwrap();
        let conn = open_readonly(&db_path).unwrap();

        let opts = QueryOpts {
            root,
            json: false,
            max_tokens: 4000,
            fold_macros: &[],
        };
        let text_out = cmd_proc(
            &conn,
            &opts,
            &["/mob/base/child/verb/say_hi".to_owned()],
            None,
            None,
            true,
            false,
            true,
            MacroMode::Smart,
            false,
            false,
        )
        .unwrap();
        assert!(
            text_out.contains("..() -> /mob/base/verb/say_hi [verbs.dm:2-3]"),
            "unexpected text output: {text_out}"
        );
        assert!(!text_out.contains("/proc/"));

        let jopts = QueryOpts {
            root,
            json: true,
            max_tokens: 4000,
            fold_macros: &[],
        };
        let json_out = cmd_proc(
            &conn,
            &jopts,
            &["/mob/base/child/verb/say_hi".to_owned()],
            None,
            None,
            true,
            false,
            true,
            MacroMode::Smart,
            false,
            false,
        )
        .unwrap();
        let val: serde_json::Value = serde_json::from_str(&json_out).unwrap();
        assert_eq!(
            val["items"][0]["parent_def"],
            "/mob/base/verb/say_hi [verbs.dm:2-3]"
        );
    }

    #[test]
    fn proc_macros_smart_filtering_nesting_and_deduplication() {
        let (dir, _db, conn) = build_fixture(
            "proc_macro_modes",
            &[
                (
                    "code/defines.dm",
                    indoc! {r#"
                        #define TOX_TAG "toxin"
                        #define PAREN_TAG ("co2")
                        #define DEAD 3
                        #define BIT_A (1<<0)
                        #define BIT_MASK ((1<<0) | (1<<2))
                        #define ALL_BITS (~0)
                        #define MASK_24 ((1<<24) - 1)
                        #define REAGENTS_METABOLISM 0.4
                        #define REAGENTS_EFFECT_MULTIPLIER (REAGENTS_METABOLISM / 0.4)
                        #define REM REAGENTS_EFFECT_MULTIPLIER
                        #define NESTED_STR_HOLDER TOX_TAG
                        #define SHORT_FN(x) ((x) * 2)
                        #define LONG_FN(target, source) do { if(target) { target.remove_traits(source, DEAD); } } while(0)
                    "#},
                ),
                (
                    "code/worker.dm",
                    indoc! {r#"
                        #define LOCAL_TAG "local_only"
                        #define LOCAL_MASK (1<<5)
                        #define LOCAL_LONG_FN(a, b) do { if(a) { a.do_something_very_long_locally(b); } } while(0)

                        /datum/worker/proc/step_one(target)
                            var/t = TOX_TAG
                            var/p = PAREN_TAG
                            var/d = DEAD
                            var/b = BIT_A | BIT_MASK | ALL_BITS | MASK_24
                            var/r = REM
                            var/n = NESTED_STR_HOLDER
                            var/s = SHORT_FN(1)
                            LONG_FN(target, "src")
                            var/lt = LOCAL_TAG
                            var/lm = LOCAL_MASK
                            LOCAL_LONG_FN(target, 1)
                            return list(t, p, d, b, r, n, s, lt, lm)

                        /datum/worker/proc/step_two()
                            return DEAD + REM

                        /datum/worker/proc/only_omitted()
                            return list(TOX_TAG, BIT_A)
                    "#},
                ),
            ],
        );

        let opts = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 4000,
            fold_macros: &[],
        };

        // Smart mode: deduplicated [macros] at end, no [file:line], smart rules + nested expansion.
        let smart = cmd_proc(
            &conn,
            &opts,
            &[
                "/datum/worker/step_one".to_owned(),
                "/datum/worker/step_two".to_owned(),
            ],
            None,
            None,
            true,
            false,
            false,
            MacroMode::Smart,
            false,
            false,
        )
        .unwrap();
        assert_eq!(
            smart.matches("[macros]").count(),
            1,
            "expected single deduplicated [macros] section:\n{smart}"
        );
        let (_, macros_sec) = smart.split_once("[macros]\n").unwrap();
        // No [file:line] suffix in [macros] footer.
        assert!(
            !macros_sec.contains("code/defines.dm") && !macros_sec.contains("code/worker.dm"),
            "unexpected [file:line] in [macros]:\n{macros_sec}"
        );
        // Rule 1: pure string literal macros omitted.
        assert!(!macros_sec.contains("TOX_TAG ="));
        assert!(!macros_sec.contains("PAREN_TAG ="));
        // Rule 2: short functional macro kept with body; long functional macro signature-only with hint.
        assert!(macros_sec.contains("  SHORT_FN(x) = "));
        assert!(macros_sec.contains("  LONG_FN(target, source) = ...\n"));
        assert!(
            macros_sec
                .contains("  [6 macros omitted (strings/bitmasks); use `dm-index macro <NAME>`]\n"),
            "expected omitted macro count hint in:\n{macros_sec}"
        );
        assert!(!macros_sec.contains("remove_traits"));
        // Rule 3: small integer kept; bit-shifts / bitmasks omitted.
        assert!(macros_sec.contains("  DEAD = 3\n"));
        assert!(!macros_sec.contains("BIT_A ="));
        assert!(!macros_sec.contains("BIT_MASK ="));
        assert!(!macros_sec.contains("ALL_BITS ="));
        assert!(!macros_sec.contains("MASK_24 ="));
        // Rule 4: local macros in same file exempt from rules 1, 2, 3.
        assert!(macros_sec.contains("  LOCAL_TAG = \"local_only\"\n"));
        assert!(macros_sec.contains("  LOCAL_MASK = "));
        assert!(macros_sec.contains("  LOCAL_LONG_FN(a, b) = "));
        // Nested macros: REM -> REAGENTS_EFFECT_MULTIPLIER -> REAGENTS_METABOLISM.
        assert!(macros_sec.contains("  REM = REAGENTS_EFFECT_MULTIPLIER\n"));
        assert!(macros_sec.contains("  REAGENTS_EFFECT_MULTIPLIER = "));
        assert!(macros_sec.contains("  REAGENTS_METABOLISM = 0.4\n"));
        // Nested pure-string macro (TOX_TAG inside NESTED_STR_HOLDER) is still filtered out.
        assert!(macros_sec.contains("  NESTED_STR_HOLDER = TOX_TAG\n"));
        assert!(!macros_sec.contains("  TOX_TAG ="));
        // Deduplication: DEAD and REM appear only once even though both procs reference them.
        assert_eq!(macros_sec.matches("  DEAD = 3\n").count(), 1);
        assert_eq!(
            macros_sec
                .matches("  REM = REAGENTS_EFFECT_MULTIPLIER\n")
                .count(),
            1
        );

        // All mode: keeps string tags, bitmasks, full long functional macro bodies, and nested macros.
        let all_out = cmd_proc(
            &conn,
            &opts,
            &["/datum/worker/step_one".to_owned()],
            None,
            None,
            true,
            false,
            false,
            MacroMode::All,
            false,
            false,
        )
        .unwrap();
        let (_, all_sec) = all_out.split_once("[macros]\n").unwrap();
        assert!(all_sec.contains("  TOX_TAG = \"toxin\"\n"));
        assert!(all_sec.contains("  BIT_A = "));
        assert!(all_sec.contains("  ALL_BITS = "));
        assert!(all_sec.contains("  LONG_FN(target, source) = "));
        assert!(all_sec.contains("  REAGENTS_METABOLISM = 0.4\n"));

        // None mode: omits [macros] completely.
        let none_out = cmd_proc(
            &conn,
            &opts,
            &["/datum/worker/step_one".to_owned()],
            None,
            None,
            true,
            false,
            false,
            MacroMode::None,
            false,
            false,
        )
        .unwrap();
        assert!(!none_out.contains("[macros]"));

        // Proc referencing only omitted macros still emits [macros] with omitted count hint.
        let only_omitted = cmd_proc(
            &conn,
            &opts,
            &["/datum/worker/only_omitted".to_owned()],
            None,
            None,
            true,
            false,
            false,
            MacroMode::Smart,
            false,
            false,
        )
        .unwrap();
        assert!(
            only_omitted.contains(
                "[macros]\n  [2 macros omitted (strings/bitmasks); use `dm-index macro <NAME>`]\n"
            ),
            "expected omitted-only [macros] hint in:\n{only_omitted}"
        );

        // JSON mode under Smart: signature-only macro omits `body` field and reports omitted_macros count.
        let jopts = QueryOpts {
            root: dir.path(),
            json: true,
            max_tokens: 4000,
            fold_macros: &[],
        };
        let json_out = cmd_proc(
            &conn,
            &jopts,
            &["/datum/worker/step_one".to_owned()],
            None,
            None,
            true,
            false,
            false,
            MacroMode::Smart,
            false,
            false,
        )
        .unwrap();
        let val: serde_json::Value = serde_json::from_str(&json_out).unwrap();
        assert_eq!(val["items"][0]["omitted_macros"], 6);
        let macs = val["items"][0]["macros"].as_array().unwrap();
        let long_fn = macs.iter().find(|m| m["name"] == "LONG_FN").unwrap();
        assert!(
            long_fn.get("body").is_none(),
            "signature-only macro should omit body in JSON: {long_fn}"
        );
    }

    #[test]
    fn macro_cmd_expands_nested_macros_with_depth_control() {
        let (_dir, _db, conn) = build_fixture(
            "macro_cmd_expand",
            &[(
                "code/defines.dm",
                r#"#define TAG_STR "toxin"
#define BIT_MASK (1<<3)
#define REAGENTS_METABOLISM 0.2
#define SSMOBS_DT (SSmobs.wait/10)
#define REAGENTS_EFFECT_MULTIPLIER (1/(REAGENTS_METABOLISM * SSMOBS_DT))
#define REM REAGENTS_EFFECT_MULTIPLIER
#define WITH_EXTRAS (TAG_STR + BIT_MASK)
"#,
            )],
        );
        let opts = QueryOpts {
            root: _dir.path(),
            json: false,
            max_tokens: 2000,
            fold_macros: &[],
        };

        // Default depth (4): expands full chain under [macros] footer like `proc`.
        let out = cmd_macro(&conn, &opts, &["REM".to_owned()], MAX_NESTED_MACRO_DEPTH).unwrap();
        assert!(out.starts_with("REM = REAGENTS_EFFECT_MULTIPLIER  [code/defines.dm:6]\n"));
        assert!(
            out.contains("\n[macros]\n"),
            "missing [macros] footer:\n{out}"
        );
        let (_, footer) = out.split_once("\n[macros]\n").unwrap();
        assert!(
            !footer.contains("code/defines.dm"),
            "unexpected [file:line] in footer:\n{footer}"
        );
        assert!(
            footer
                .contains("  REAGENTS_EFFECT_MULTIPLIER = (1/(REAGENTS_METABOLISM * SSMOBS_DT))\n")
        );
        assert!(footer.contains("  REAGENTS_METABOLISM = 0.2\n"));
        assert!(footer.contains("  SSMOBS_DT = (SSmobs.wait/10)\n"));

        // depth = 0: disables expansion.
        let d0 = cmd_macro(&conn, &opts, &["REM".to_owned()], 0).unwrap();
        assert!(!d0.contains("[macros]"), "depth 0 should not expand:\n{d0}");

        // depth = 1: only first hop.
        let d1 = cmd_macro(&conn, &opts, &["REM".to_owned()], 1).unwrap();
        let (_, d1_footer) = d1.split_once("\n[macros]\n").unwrap();
        assert!(d1_footer.contains("  REAGENTS_EFFECT_MULTIPLIER = "));
        assert!(!d1_footer.contains("  REAGENTS_METABOLISM = "));
        assert!(!d1_footer.contains("  SSMOBS_DT = "));

        // Nested expansion uses MacroMode::All (does not drop string tags or bitmasks).
        let extras = cmd_macro(
            &conn,
            &opts,
            &["WITH_EXTRAS".to_owned()],
            MAX_NESTED_MACRO_DEPTH,
        )
        .unwrap();
        let (_, extras_footer) = extras.split_once("\n[macros]\n").unwrap();
        assert!(extras_footer.contains("  TAG_STR = \"toxin\"\n"));
        assert!(extras_footer.contains("  BIT_MASK = "));

        // JSON keeps direct matches in `items` and nested macros in `expanded`.
        let jopts = QueryOpts {
            root: _dir.path(),
            json: true,
            max_tokens: 2000,
            fold_macros: &[],
        };
        let jout = cmd_macro(&conn, &jopts, &["REM".to_owned()], MAX_NESTED_MACRO_DEPTH).unwrap();
        let val: serde_json::Value = serde_json::from_str(&jout).unwrap();
        assert_eq!(val["items"].as_array().unwrap().len(), 1);
        assert_eq!(val["items"][0]["name"], "REM");
        let exp_names: Vec<&str> = val["expanded"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            exp_names,
            vec![
                "REAGENTS_EFFECT_MULTIPLIER",
                "REAGENTS_METABOLISM",
                "SSMOBS_DT"
            ]
        );

        let jd0 = cmd_macro(&conn, &jopts, &["REM".to_owned()], 0).unwrap();
        let val0: serde_json::Value = serde_json::from_str(&jd0).unwrap();
        assert!(val0.get("expanded").is_none());
    }

    #[test]
    fn global_vars_find_footers_and_get_command() {
        let (dir, _db, conn) = build_fixture(
            "global_vars_and_get",
            &[
                (
                    "code/defines.dm",
                    indoc! {r#"
                        #define REAGENTS_METABOLISM 0.2
                        #define SSMOBS_DT (SSmobs.wait/10)
                        #define REAGENTS_EFFECT_MULTIPLIER (1/(REAGENTS_METABOLISM * SSMOBS_DT))
                        #define REM REAGENTS_EFFECT_MULTIPLIER
                        #define EMPTY_CHECK (SSmobs.empty_list + SSmobs.empty_ref)
                    "#},
                ),
                (
                    "code/subsystems.dm",
                    indoc! {r#"
                        /datum/controller
                        /datum/controller/subsystem
                        	var/wait = 20
                        	var/empty_ref = null
                        	var/list/empty_list = list()
                        	proc/fire()
                        		return TRUE
                        /datum/controller/subsystem/mobs
                        	wait = (2 * 10)
                        var/global/datum/controller/subsystem/mobs/SSmobs
                        /datum/worker/proc/tick(mob/target)
                        	var/scale = REM
                        	target.health += SSmobs.wait
                        	SSmobs.fire()
                        	return scale + SSmobs.empty_ref
                        /datum/worker/proc/direct_only()
                        	return SSmobs.wait
                    "#},
                ),
            ],
        );
        let opts = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 2000,
            fold_macros: &[],
        };
        let jopts = QueryOpts {
            root: dir.path(),
            json: true,
            max_tokens: 2000,
            fold_macros: &[],
        };

        // 1. `find` includes top-level global vars (both unfiltered and `--kind var`).
        let found = cmd_find(&conn, &opts, "SSmobs", None, None, 10).unwrap();
        assert!(
            found.contains(
                "var   SSmobs : /datum/controller/subsystem/mobs  [code/subsystems.dm:10]"
            ),
            "unexpected find output:\n{found}"
        );
        let found_var = cmd_find(&conn, &opts, "SSmobs", Some(SymbolKind::Var), None, 10).unwrap();
        assert!(found_var.contains("var   SSmobs"));
        assert!(!found_var.contains("macro "));

        // 2. `macro REM` emits `[vars]` footer with `default`, `expr`, and filters empty defaults.
        let mac = cmd_macro(&conn, &opts, &["REM".to_owned()], MAX_NESTED_MACRO_DEPTH).unwrap();
        assert!(mac.contains("[vars]\n"), "missing [vars] in macro:\n{mac}");
        let (_, vars_sec) = mac.split_once("[vars]\n").unwrap();
        assert!(
            vars_sec.contains("  SSmobs.wait = 20  (default, expr: (2 * 10))\n"),
            "unexpected [vars] line:\n{vars_sec}"
        );

        let mac_empty = cmd_macro(
            &conn,
            &opts,
            &["EMPTY_CHECK".to_owned()],
            MAX_NESTED_MACRO_DEPTH,
        )
        .unwrap();
        assert!(
            !mac_empty.contains("[vars]"),
            "empty defaults (null/list()) should be filtered:\n{mac_empty}"
        );

        // 3. `proc --code` emits deduplicated `[vars]` footer, skips locals/methods/empty defaults.
        let proc_out = cmd_proc(
            &conn,
            &opts,
            &["tick".to_owned(), "direct_only".to_owned()],
            Some("/datum/worker"),
            None,
            true,
            false,
            false,
            MacroMode::Smart,
            false,
            false,
        )
        .unwrap();
        assert_eq!(
            proc_out.matches("[vars]\n").count(),
            1,
            "expected single deduplicated [vars] section:\n{proc_out}"
        );
        let (_, pvars) = proc_out.split_once("[vars]\n").unwrap();
        assert!(pvars.contains("  SSmobs.wait = 20  (default, expr: (2 * 10))\n"));
        assert!(!pvars.contains("target.health"));
        assert!(!pvars.contains("SSmobs.fire"));
        assert!(!pvars.contains("SSmobs.empty_ref"));

        // 4. `get` resolves dotted globals (including empty defaults), global decl, macro, type, proc.
        let g_wait = cmd_get(&conn, &opts, &["SSmobs.wait".to_owned()]).unwrap();
        assert!(
            g_wait.contains("var SSmobs.wait = 20  (default, expr: (2 * 10))  [/datum/controller/subsystem/mobs, code/subsystems.dm:9]"),
            "unexpected get SSmobs.wait:\n{g_wait}"
        );
        let g_empty = cmd_get(&conn, &opts, &["SSmobs.empty_ref".to_owned()]).unwrap();
        assert!(
            g_empty.contains("var SSmobs.empty_ref = null  (default)"),
            "explicit get should show null defaults:\n{g_empty}"
        );
        let g_global = cmd_get(&conn, &opts, &["SSmobs".to_owned()]).unwrap();
        assert!(g_global.contains("var SSmobs : /datum/controller/subsystem/mobs"));
        let g_rem = cmd_get(&conn, &opts, &["REM".to_owned()]).unwrap();
        assert!(g_rem.contains("[vars]\n  SSmobs.wait = 20"));
        let g_missing = cmd_get(&conn, &opts, &["NO_SUCH".to_owned()]).unwrap();
        assert!(g_missing.contains("not found: NO_SUCH"));

        // JSON contract for `get`.
        let g_json = cmd_get(
            &conn,
            &jopts,
            &["SSmobs.wait".to_owned(), "NO_SUCH".to_owned()],
        )
        .unwrap();
        let gv: serde_json::Value = serde_json::from_str(&g_json).unwrap();
        assert_eq!(gv["items"][0]["kind"], "var");
        assert_eq!(gv["items"][0]["symbol"], "SSmobs.wait");
        assert_eq!(gv["items"][0]["const_value"], "20");
        assert_eq!(gv["missing"], serde_json::json!(["NO_SUCH"]));
    }

    #[test]
    fn type_supports_subtree_wildcards_var_filter_and_deduplication() {
        let (dir, _db, conn) = build_fixture(
            "type_wildcard_var_filter",
            &[(
                "code/species.dm",
                indoc! {r#"
                    /datum/species
                        var/id = "base"
                        var/reagent_flags = 1
                        var/extra = 99
                    /datum/species/human
                        id = "human"
                    /datum/species/synth
                        id = "synth"
                        reagent_flags = 2
                    /datum/species_other
                        var/id = "other"
                "#},
            )],
        );
        let opts = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 4000,
            fold_macros: &[],
        };
        let jopts = QueryOpts {
            root: dir.path(),
            json: true,
            max_tokens: 4000,
            fold_macros: &[],
        };

        let out = cmd_type(
            &conn,
            &jopts,
            &[
                "/datum/species/*".to_owned(),
                "/datum/species/human".to_owned(),
            ],
            true,
            false,
            &["id".to_owned(), "reagent_flags".to_owned()],
            false,
            true,
        )
        .unwrap();
        let val: serde_json::Value = serde_json::from_str(&out).unwrap();
        let paths: Vec<&str> = val["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["path"].as_str().unwrap())
            .collect();
        assert_eq!(
            paths,
            vec![
                "/datum/species",
                "/datum/species/human",
                "/datum/species/synth"
            ]
        );
        for item in val["items"].as_array().unwrap() {
            let vnames: Vec<&str> = item["vars"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v["name"].as_str().unwrap())
                .collect();
            assert_eq!(vnames, vec!["id", "reagent_flags"]);
        }

        let missing_out = cmd_type(
            &conn,
            &opts,
            &["/datum/no_such_species/*".to_owned()],
            false,
            false,
            &[],
            false,
            true,
        )
        .unwrap();
        assert!(missing_out.contains("type not found: /datum/no_such_species/*"));
    }

    #[test]
    fn macro_supports_wildcards_and_static_eval_value() {
        let (dir, _db, conn) = build_fixture(
            "macro_wildcard_eval",
            &[(
                "code/defs.dm",
                indoc! {r#"
                    #define PROCESS_ORGANIC (1<<0)
                    #define PROCESS_SYNTHETIC (1<<1)
                    #define PROCESS_BOTH (PROCESS_ORGANIC | PROCESS_SYNTHETIC)
                    #define PROCESS_FN(x) (x + 1)
                    #define TRAIT_NOBLOOD "noblood"
                "#},
            )],
        );
        let opts = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 4000,
            fold_macros: &[],
        };
        let jopts = QueryOpts {
            root: dir.path(),
            json: true,
            max_tokens: 4000,
            fold_macros: &[],
        };

        let text = cmd_macro(&conn, &opts, &["PROCESS_*".to_owned()], 0).unwrap();
        assert!(text.contains("(= 3)"), "expected (= 3) in:\n{text}");
        assert!(text.contains("(= 1)"), "expected (= 1) in:\n{text}");

        let jout = cmd_macro(
            &conn,
            &jopts,
            &[
                "PROCESS_*".to_owned(),
                "TRAIT_NOBLOOD".to_owned(),
                "PROCESS_BOTH".to_owned(),
            ],
            0,
        )
        .unwrap();
        let val: serde_json::Value = serde_json::from_str(&jout).unwrap();
        let items = val["items"].as_array().unwrap();
        // Deduplicated PROCESS_BOTH
        assert_eq!(items.len(), 5);
        let find_item = |name: &str| items.iter().find(|i| i["name"] == name).unwrap();
        assert_eq!(find_item("PROCESS_ORGANIC")["eval_value"], 1);
        assert_eq!(find_item("PROCESS_SYNTHETIC")["eval_value"], 2);
        assert_eq!(find_item("PROCESS_BOTH")["eval_value"], 3);
        assert!(find_item("PROCESS_FN").get("eval_value").is_none());
        assert_eq!(find_item("TRAIT_NOBLOOD")["eval_value"], "noblood");

        // Plain string literal does not repeat redundant (= "noblood") in text output
        let t_str = cmd_macro(&conn, &opts, &["TRAIT_NOBLOOD".to_owned()], 0).unwrap();
        assert!(!t_str.contains("(="), "unexpected redundant eval:\n{t_str}");
    }

    #[test]
    fn refs_snippet_attaches_single_and_multiline_call_sites() {
        let (dir, _db, conn) = build_fixture(
            "refs_snippet",
            &[(
                "code/tox.dm",
                indoc! {r#"
                    /mob/proc/adjust_tox_loss(amount, forced = FALSE)
                        return amount
                    /mob/proc/single_call()
                        adjust_tox_loss(5, forced = TRUE)
                    /mob/proc/multi_call()
                        adjust_tox_loss(
                            10,
                            forced = TRUE,
                        )
                "#},
            )],
        );
        let opts = QueryOpts {
            root: dir.path(),
            json: false,
            max_tokens: 4000,
            fold_macros: &[],
        };
        let jopts = QueryOpts {
            root: dir.path(),
            json: true,
            max_tokens: 4000,
            fold_macros: &[],
        };

        let text = cmd_refs(
            &conn,
            &opts,
            "adjust_tox_loss",
            Some(RefKind::Proc),
            None,
            true,
        )
        .unwrap();
        assert!(
            text.contains("adjust_tox_loss(5, forced = TRUE)"),
            "missing single-line snippet:\n{text}"
        );
        assert!(
            text.contains("adjust_tox_loss(10, forced = TRUE,)"),
            "missing multi-line snippet:\n{text}"
        );

        let jout = cmd_refs(&conn, &jopts, "/mob/proc/adjust_tox_loss", None, None, true).unwrap();
        let val: serde_json::Value = serde_json::from_str(&jout).unwrap();
        let items = val["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["snippet"], "adjust_tox_loss(5, forced = TRUE)");
        assert_eq!(items[1]["snippet"], "adjust_tox_loss(10, forced = TRUE,)");
    }
}
