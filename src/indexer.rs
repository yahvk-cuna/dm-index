use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context as _, Result, anyhow};
use dreammaker as dm;
use rusqlite::{Connection, params};

use crate::db::{
    SCHEMA_VERSION, create_indexes, create_schema, file_mtime_secs, git_head_commit,
    normalize_rel_path,
};
use crate::slicer::{
    analyze_proc_slice, extract_expr_refs, find_proc_end_line, strip_comments,
};

#[derive(Debug, Clone)]
pub struct IndexStats {
    pub dme_rel: String,
    pub file_count: usize,
    pub type_count: usize,
    pub proc_count: usize,
    pub var_count: usize,
    pub macro_count: usize,
    pub ref_count: usize,
    pub elapsed_ms: u128,
    pub db_bytes: u64,
}

pub fn prepare_context(root: &Path, explicit_dme: Option<&Path>) -> Result<(dm::Context, PathBuf)> {
    let mut ctx = dm::Context::default();
    ctx.set_print_severity(None);
    let target = match explicit_dme {
        Some(p) if p.is_relative() => root.join(p),
        Some(p) => p.to_path_buf(),
        None => root.to_path_buf(),
    };
    let dme = ctx
        .configure(&target)
        .map_err(|e| anyhow!("failed to detect .dme under {}: {}", target.display(), e))?;
    Ok((ctx, dme))
}

fn to_rel_path(path: &Path, root: &Path, canon_root: Option<&Path>) -> String {
    if let Ok(rel) = path.strip_prefix(root) {
        return normalize_rel_path(&rel.to_string_lossy());
    }
    if let Some(cr) = canon_root {
        if let Ok(rel) = path.strip_prefix(cr) {
            return normalize_rel_path(&rel.to_string_lossy());
        }
        if let Ok(cp) = fs::canonicalize(path)
            && let Ok(rel) = cp.strip_prefix(cr)
        {
            return normalize_rel_path(&rel.to_string_lossy());
        }
    }
    normalize_rel_path(&path.to_string_lossy())
}

fn read_file_lines_cached<'a>(
    cache: &'a mut HashMap<String, Vec<String>>,
    root: &Path,
    rel_path: &str,
) -> Option<&'a [String]> {
    if !cache.contains_key(rel_path) {
        let full = root.join(rel_path);
        let bytes = fs::read(&full).ok()?;
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<String> = text.lines().map(|l| l.trim_end_matches('\r').to_owned()).collect();
        cache.insert(rel_path.to_owned(), lines);
    }
    cache.get(rel_path).map(Vec::as_slice)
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

fn expr_paren_delta(s: &str) -> i32 {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut delta = 0i32;
    let mut in_str: Option<u8> = None;
    while i < bytes.len() {
        if let Some(q) = in_str {
            if bytes[i] == b'\\' {
                if i + 1 < bytes.len() {
                    if let Some(ch) = s[i + 1..].chars().next() {
                        i += 1 + ch.len_utf8();
                    } else {
                        i += 1;
                    }
                } else {
                    i += 1;
                }
                continue;
            }
            if bytes[i] == q {
                in_str = None;
            }
            i += 1;
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            in_str = Some(bytes[i]);
            i += 1;
            continue;
        }
        match bytes[i] {
            b'(' | b'[' => delta += 1,
            b')' | b']' => delta -= 1,
            _ => {}
        }
        i += 1;
    }
    delta
}

fn extract_var_raw_expr(lines: &[String], line_1based: usize) -> Option<String> {
    if line_1based == 0 || line_1based > lines.len() {
        return None;
    }
    let first_line = &lines[line_1based - 1];
    let stripped_first = strip_comments(first_line);
    let eq_pos = stripped_first.find('=')?;
    // Avoid `==`
    if stripped_first.as_bytes().get(eq_pos + 1) == Some(&b'=') {
        return None;
    }
    let first_expr = stripped_first[eq_pos + 1..].trim();
    if first_expr.is_empty() {
        return None;
    }

    let mut depth = expr_paren_delta(first_expr).max(0);
    let mut continued = first_expr.ends_with('\\');
    let mut combined = first_expr.trim_end_matches('\\').trim_end().to_owned();

    let mut idx = line_1based; // 0-based index of next line
    let max_lines = 20usize;
    let mut taken = 1usize;
    while (depth > 0 || continued) && idx < lines.len() && taken < max_lines && combined.len() < 512 {
        let next_stripped = strip_comments(&lines[idx]);
        let seg = next_stripped.trim();
        idx += 1;
        taken += 1;
        if seg.is_empty() {
            continued = false;
            continue;
        }
        continued = seg.ends_with('\\');
        let piece = seg.trim_end_matches('\\').trim();
        if !piece.is_empty() {
            if !combined.ends_with('(')
                && !combined.ends_with('[')
                && !piece.starts_with(')')
                && !piece.starts_with(']')
            {
                combined.push(' ');
            }
            combined.push_str(piece);
            depth = (depth + expr_paren_delta(piece)).max(0);
        }
    }

    let final_expr = combined.trim();
    if final_expr.is_empty() {
        None
    } else {
        Some(truncate_utf8(final_expr, 512))
    }
}

fn collect_constant_prefabs(c: &dm::constants::Constant, out: &mut Vec<String>) {
    use dm::constants::Constant;
    match c {
        Constant::Prefab(pop) => {
            let p = pop.path.to_string();
            if p.starts_with('/') {
                out.push(p);
            }
            for v in pop.vars.values() {
                collect_constant_prefabs(v, out);
            }
        }
        Constant::List(args) | Constant::Call(_, args) => {
            for (k, v) in args.iter() {
                collect_constant_prefabs(k, out);
                if let Some(vv) = v {
                    collect_constant_prefabs(vv, out);
                }
            }
        }
        Constant::New { type_, args } => {
            if let Some(pop) = type_ {
                let p = pop.path.to_string();
                if p.starts_with('/') {
                    out.push(p);
                }
                for v in pop.vars.values() {
                    collect_constant_prefabs(v, out);
                }
            }
            if let Some(list) = args {
                for (k, v) in list.iter() {
                    collect_constant_prefabs(k, out);
                    if let Some(vv) = v {
                        collect_constant_prefabs(vv, out);
                    }
                }
            }
        }
        _ => {}
    }
}

fn format_macro_body(define: &dm::preprocessor::Define) -> String {
    let raw = dm::pretty_print(&define.subst, false).to_string();
    let compact: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    compact.join(" ")
}

#[cfg(test)]
pub fn build_index(
    root: &Path,
    explicit_dme: Option<&Path>,
    db_path: &Path,
) -> Result<IndexStats> {
    let (context, dme_path) = prepare_context(root, explicit_dme)?;
    build_index_with_context(context, dme_path, root, db_path)
}

pub fn build_index_with_context(
    context: dm::Context,
    dme_path: PathBuf,
    root: &Path,
    db_path: &Path,
) -> Result<IndexStats> {
    let t0 = Instant::now();
    let canon_root = fs::canonicalize(root).ok();
    let dme_rel = to_rel_path(&dme_path, root, canon_root.as_deref());

    let mut pp = dm::Preprocessor::new(&context, dme_path.clone())
        .map_err(|e| anyhow!("preprocessor error on {}: {}", dme_path.display(), e))?;
    let tree = {
        let parser = dm::Parser::new(&context, &mut pp);
        parser.parse_object_tree()
    };
    let define_history = pp.finalize();

    #[cfg(test)]
    {
        let errors: Vec<String> = context
            .errors()
            .iter()
            .filter(|e| e.severity() == dm::Severity::Error)
            .map(|e| e.to_string())
            .collect();
        if !errors.is_empty() {
            return Err(anyhow!("DM fixture has parse errors:\n{}", errors.join("\n")));
        }
    }

    // Prepare atomic temp database.
    if let Some(parent) = db_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create dir {}", parent.display()))?;
    }
    let tmp_db = db_path.with_extension("sqlite.tmp");
    if tmp_db.exists() {
        let _ = fs::remove_file(&tmp_db);
    }

    let mut conn = Connection::open(&tmp_db)
        .with_context(|| format!("failed to create temp db {}", tmp_db.display()))?;
    conn.execute_batch(
        "PRAGMA journal_mode = OFF;
         PRAGMA synchronous = OFF;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -64000;",
    )?;
    create_schema(&conn)?;

    let mut file_id_map: HashMap<String, i64> = HashMap::new();
    let mut file_order_map: HashMap<i64, i64> = HashMap::new();
    let mut file_loc_cache: HashMap<dm::FileId, (Option<i64>, String)> = HashMap::new();
    let mut file_lines_cache: HashMap<String, Vec<String>> = HashMap::new();

    let mut file_count = 0usize;
    let mut type_count = 0usize;
    let mut proc_count = 0usize;
    let mut var_count = 0usize;
    let mut macro_count = 0usize;
    let mut ref_count = 0usize;

    {
        let tx = conn.transaction()?;

        // 1. Files
        {
            let mut stmt_file =
                tx.prepare("INSERT INTO files (id, rel_path, load_order) VALUES (?1, ?2, ?3)")?;
            let mut next_id = 1i64;
            let mut file_rels = Vec::new();
            context.files().for_each(|path| {
                file_rels.push(to_rel_path(path, root, canon_root.as_deref()));
            });
            for rel in file_rels {
                if let std::collections::hash_map::Entry::Vacant(e) = file_id_map.entry(rel) {
                    let id = next_id;
                    let order = next_id;
                    stmt_file.execute(params![id, e.key(), order])?;
                    e.insert(id);
                    file_order_map.insert(id, order);
                    next_id += 1;
                    file_count += 1;
                }
            }
        }

        let mut resolve_loc = |loc: dm::Location| -> (Option<i64>, Option<i64>, Option<String>) {
            if loc.is_builtins() || loc.file == dm::FileId::UNKNOWN {
                return (None, None, None);
            }
            let (fid, rel) = file_loc_cache.entry(loc.file).or_insert_with(|| {
                let p = context.file_path(loc.file);
                let rel = to_rel_path(&p, root, canon_root.as_deref());
                let fid = file_id_map.get(&rel).copied();
                (fid, rel)
            });
            (*fid, Some(loc.line as i64), Some(rel.clone()))
        };

        // Collect macro and proc name sets for ref extraction.
        // Map macro name -> is_functional_macro.
        let mut known_macros: HashMap<String, bool> = HashMap::new();
        for (range, (name, define)) in define_history.iter() {
            if !range.start.is_builtins() && name.len() >= 2 {
                let is_fn = !define.params.is_empty() || define.variadic;
                known_macros.insert(name.to_string(), is_fn);
            }
        }
        let mut known_procs: HashSet<String> = HashSet::new();
        for ty in tree.iter_types() {
            for (pname, tproc) in &ty.get().procs {
                if tproc.value.iter().any(|pv| !pv.location.is_builtins()) {
                    known_procs.insert(pname.to_string());
                }
            }
        }

        // 2. Macros
        {
            let mut stmt_macro = tx.prepare(
                "INSERT INTO macros (name, params, body, file_id, line, load_order)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            let mut stmt_fts = tx.prepare(
                "INSERT INTO symbols_fts (kind, name, owner, path, file)
                 VALUES ('macro', ?1, '', ?1, ?2)",
            )?;
            let mut seen_fts_macro: HashSet<String> = HashSet::new();
            for (range, (name, define)) in define_history.iter() {
                if range.start.is_builtins() {
                    continue;
                }
                let (fid, line_opt, rel_opt) = resolve_loc(define.location);
                let file_order = fid.and_then(|id| file_order_map.get(&id).copied()).unwrap_or(0);
                let line_num = line_opt.unwrap_or(0);
                let load_order = file_order * 1_000_000 + line_num;
                let params_str = if define.params.is_empty() && !define.variadic {
                    None
                } else {
                    let mut p = define
                        .params
                        .iter()
                        .map(|id| id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    if define.variadic {
                        p.push_str("...");
                    }
                    Some(p)
                };
                let body = format_macro_body(define);
                stmt_macro.execute(params![
                    name.as_str(),
                    params_str,
                    body,
                    fid,
                    line_opt,
                    load_order
                ])?;
                if seen_fts_macro.insert(name.to_string()) {
                    stmt_fts.execute(params![name.as_str(), rel_opt.as_deref().unwrap_or("")])?;
                }
                macro_count += 1;
            }
        }

        // 3. Types, TypeVars, Procs, and Refs
        {
            let mut stmt_type = tx.prepare(
                "INSERT INTO types (path, parent_path, file_id, line) VALUES (?1, ?2, ?3, ?4)",
            )?;
            let mut stmt_var = tx.prepare(
                "INSERT INTO type_vars
                 (type_path, name, var_type, const_value, raw_expr, file_id, decl_file_id, line, load_order, is_decl)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )?;
            let mut stmt_proc = tx.prepare(
                "INSERT INTO procs
                 (owner_path, name, is_verb, params, file_id, line_start, line_end, load_order, override_index, has_parent_call)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )?;
            let mut stmt_ref = tx.prepare(
                "INSERT INTO refs (symbol, kind, from_owner, from_proc, file_id, line)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            let mut stmt_fts = tx.prepare(
                "INSERT INTO symbols_fts (kind, name, owner, path, file)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;

            for ty_ref in tree.iter_types() {
                let ty = ty_ref.get();
                let type_path = ty.path.as_str();
                let parent_path = ty_ref
                    .parent_type()
                    .map(|p| p.get().path.as_str())
                    .filter(|p| !p.is_empty());
                let (ty_fid, ty_line, ty_rel) = resolve_loc(ty.location);

                if !type_path.is_empty() {
                    stmt_type.execute(params![type_path, parent_path, ty_fid, ty_line])?;
                    stmt_fts.execute(params![
                        "type",
                        ty.name(),
                        ty.parent_path_str(),
                        type_path,
                        ty_rel.as_deref().unwrap_or("")
                    ])?;
                    type_count += 1;
                }

                // Vars
                for (vname, tvar) in &ty.vars {
                    let effective_loc = if !tvar.value.location.is_builtins()
                        && tvar.value.location.file != dm::FileId::UNKNOWN
                    {
                        tvar.value.location
                    } else if let Some(decl) = &tvar.declaration
                        && !decl.location.is_builtins()
                        && decl.location.file != dm::FileId::UNKNOWN
                    {
                        decl.location
                    } else {
                        continue;
                    };
                    let (vfid, vline, vrel) = resolve_loc(effective_loc);
                    let decl_fid = tvar
                        .declaration
                        .as_ref()
                        .and_then(|d| resolve_loc(d.location).0);
                    let file_order = vfid.and_then(|id| file_order_map.get(&id).copied()).unwrap_or(0);
                    let line_num = vline.unwrap_or(0);
                    let load_order = file_order * 1_000_000 + line_num;
                    let is_decl = if tvar.declaration.is_some() { 1 } else { 0 };
                    let var_type = tvar
                        .declaration
                        .as_ref()
                        .map(|d| d.var_type.to_string())
                        .filter(|s| !s.is_empty());
                    let const_value = tvar.value.constant.as_ref().map(|c| c.to_string());
                    let raw_expr = match (vrel.as_deref(), vline) {
                        (Some(rel), Some(l)) => read_file_lines_cached(&mut file_lines_cache, root, rel)
                            .and_then(|lines| extract_var_raw_expr(lines, l as usize)),
                        _ => None,
                    };

                    stmt_var.execute(params![
                        type_path,
                        vname.as_str(),
                        var_type,
                        const_value,
                        raw_expr,
                        vfid,
                        decl_fid,
                        vline,
                        load_order,
                        is_decl
                    ])?;
                    var_count += 1;

                    // Record type-path and macro refs inside var values (including list(...) and expressions).
                    if let (Some(fid), Some(ln)) = (vfid, vline) {
                        let mut seen_var_refs: HashSet<(String, &'static str)> = HashSet::new();
                        if let Some(constant) = &tvar.value.constant {
                            let mut prefabs = Vec::new();
                            collect_constant_prefabs(constant, &mut prefabs);
                            for p in prefabs {
                                if seen_var_refs.insert((p.clone(), "type")) {
                                    stmt_ref.execute(params![
                                        p,
                                        "type",
                                        type_path,
                                        format!("var/{}", vname),
                                        fid,
                                        ln
                                    ])?;
                                    ref_count += 1;
                                }
                            }
                        }
                        if let Some(expr) = &raw_expr {
                            for r in extract_expr_refs(expr, ln as usize, &known_macros) {
                                if matches!(r.kind, "type" | "macro")
                                    && seen_var_refs.insert((r.symbol.clone(), r.kind))
                                {
                                    stmt_ref.execute(params![
                                        r.symbol,
                                        r.kind,
                                        type_path,
                                        format!("var/{}", vname),
                                        fid,
                                        ln
                                    ])?;
                                    ref_count += 1;
                                }
                            }
                        }
                    }
                }

                // Procs
                for (pname, tproc) in &ty.procs {
                    let is_verb = tproc
                        .declaration
                        .as_ref()
                        .is_some_and(|d| d.kind.is_verb());
                    let mut inserted_proc_fts = false;

                    for (override_idx, pval) in tproc.value.iter().enumerate() {
                        if pval.location.is_builtins() {
                            continue;
                        }
                        let (Some(fid), Some(line_start_i64), Some(rel)) =
                            resolve_loc(pval.location)
                        else {
                            continue;
                        };
                        let file_order =
                            file_order_map.get(&fid).copied().unwrap_or(0);
                        let load_order = file_order * 1_000_000 + line_start_i64;
                        let params_str = pval
                            .parameters
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", ");

                        let (line_end_i64, has_parent_call) =
                            if let Some(lines) =
                                read_file_lines_cached(&mut file_lines_cache, root, &rel)
                            {
                                let start_u = line_start_i64 as usize;
                                let end_u = find_proc_end_line(lines, start_u);
                                let (has_parent, refs) = analyze_proc_slice(
                                    lines,
                                    start_u,
                                    end_u,
                                    &known_macros,
                                    &known_procs,
                                );
                                for r in refs {
                                    stmt_ref.execute(params![
                                        r.symbol,
                                        r.kind,
                                        type_path,
                                        pname.as_str(),
                                        fid,
                                        r.line as i64
                                    ])?;
                                    ref_count += 1;
                                }
                                (end_u as i64, if has_parent { 1 } else { 0 })
                            } else {
                                (line_start_i64, 0)
                            };

                        stmt_proc.execute(params![
                            type_path,
                            pname.as_str(),
                            if is_verb { 1 } else { 0 },
                            params_str,
                            fid,
                            line_start_i64,
                            line_end_i64,
                            load_order,
                            override_idx as i64,
                            has_parent_call
                        ])?;
                        proc_count += 1;

                        if !inserted_proc_fts {
                            let full_path = if type_path.is_empty() {
                                format!("/proc/{pname}")
                            } else {
                                format!("{type_path}/proc/{pname}")
                            };
                            stmt_fts.execute(params![
                                "proc",
                                pname.as_str(),
                                type_path,
                                full_path,
                                rel
                            ])?;
                            inserted_proc_fts = true;
                        }
                    }
                }
            }
        }

        create_indexes(&tx)?;
        tx.execute("INSERT INTO symbols_fts(symbols_fts) VALUES('optimize')", [])?;

        let head_commit = git_head_commit(root);
        let dme_mtime = file_mtime_secs(&dme_path).unwrap_or_default();
        let built_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs().to_string())
            .unwrap_or_default();

        {
            let mut stmt_meta =
                tx.prepare("INSERT INTO meta (key, value) VALUES (?1, ?2)")?;
            stmt_meta.execute(params!["schema_version", SCHEMA_VERSION])?;
            stmt_meta.execute(params![
                "root_dir",
                canon_root
                    .as_deref()
                    .unwrap_or(root)
                    .to_string_lossy()
                    .as_ref()
            ])?;
            stmt_meta.execute(params!["dme_path", dme_rel])?;
            stmt_meta.execute(params![
                "head_commit",
                head_commit.as_deref().unwrap_or("")
            ])?;
            stmt_meta.execute(params!["dme_mtime", dme_mtime])?;
            stmt_meta.execute(params!["built_at", built_at])?;
            stmt_meta.execute(params!["file_count", file_count.to_string()])?;
            stmt_meta.execute(params!["type_count", type_count.to_string()])?;
            stmt_meta.execute(params!["proc_count", proc_count.to_string()])?;
            stmt_meta.execute(params!["var_count", var_count.to_string()])?;
            stmt_meta.execute(params!["macro_count", macro_count.to_string()])?;
            stmt_meta.execute(params!["ref_count", ref_count.to_string()])?;
        }

        tx.commit()?;
    }

    conn.execute_batch("PRAGMA journal_mode = DELETE; PRAGMA synchronous = FULL;")?;
    drop(conn);

    fs::rename(&tmp_db, db_path)
        .with_context(|| format!("failed to move {} to {}", tmp_db.display(), db_path.display()))?;
    let db_bytes = fs::metadata(db_path).map(|m| m.len()).unwrap_or(0);

    Ok(IndexStats {
        dme_rel,
        file_count,
        type_count,
        proc_count,
        var_count,
        macro_count,
        ref_count,
        elapsed_ms: t0.elapsed().as_millis(),
        db_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_multiline_list_var_initializer() {
        let lines = vec![
            "\tvar/list/items = list(".to_owned(),
            "\t\t\"a\",".to_owned(),
            "\t\t\"b\",".to_owned(),
            "\t)".to_owned(),
            "\tvar/next = 1".to_owned(),
        ];
        let expr = extract_var_raw_expr(&lines, 1).expect("expected raw expr");
        assert_eq!(expr, "list(\"a\", \"b\",)");
    }

    #[test]
    fn extracts_backslash_continued_var_initializer_without_comments() {
        let lines = vec![
            "\tvar/rate = 0.5 * \\ // half rate".to_owned(),
            "\t\tREM // base multiplier".to_owned(),
            "\tvar/next = 1".to_owned(),
        ];
        let expr = extract_var_raw_expr(&lines, 1).expect("expected raw expr");
        assert_eq!(expr, "0.5 * REM");
    }
}
