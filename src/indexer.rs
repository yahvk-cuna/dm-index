use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context as _, Result, anyhow};
use dreammaker as dm;
use rusqlite::{Connection, params};

use crate::db::{
    IndexBuildLock, SCHEMA_VERSION, WRITABLE_DB_HINT, create_indexes, create_schema,
    file_mtime_secs, git_head_commit, is_index_stale, to_rel_path,
};
use crate::slicer::{
    LexedSource, extract_macro_arg_refs_in_lex, extract_var_raw_expr_in_lex, last_code_line_in_lex,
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

fn read_file_lex_cached<'a>(
    cache: &'a mut HashMap<String, LexedSource>,
    root: &Path,
    rel_path: &str,
) -> Option<&'a LexedSource> {
    if !cache.contains_key(rel_path) {
        let full = root.join(rel_path);
        let bytes = fs::read(&full).ok()?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        cache.insert(rel_path.to_owned(), LexedSource::new(text));
    }
    cache.get(rel_path)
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

fn proc_line_end(
    pval: &dm::objtree::ProcValue,
    start_line: u32,
    file_lex_cache: &mut HashMap<String, LexedSource>,
    root: &Path,
    rel: &str,
) -> (dm::Location, u32) {
    match &pval.body_range {
        Some(range) if range.end.file == pval.location.file && range.end >= pval.location => {
            (range.end, range.end.line.max(start_line))
        }
        _ => {
            let eof_loc = dm::Location {
                file: pval.location.file,
                line: u32::MAX,
                column: u16::MAX,
            };
            let end_line = read_file_lex_cached(file_lex_cache, root, rel)
                .and_then(|lex| last_code_line_in_lex(lex, start_line as usize))
                .map(|l| l as u32)
                .unwrap_or(start_line);
            (eof_loc, end_line.max(start_line))
        }
    }
}

fn record_type_path_ann(rel_path: &dm::ast::RelativePath) -> Option<String> {
    if matches!(
        rel_path.as_slice().first(),
        Some((dm::ast::PathOp::Slash, _))
    ) {
        Some(rel_path.to_string())
    } else {
        None
    }
}

fn next_column(loc: dm::Location) -> dm::Location {
    dm::Location {
        file: loc.file,
        line: loc.line,
        column: loc.column.saturating_add(1),
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_refs_from_annotations(
    annotations: &dm::annotation::AnnotationTree,
    range: std::ops::Range<dm::Location>,
    file_id: dm::FileId,
    known_macros: &HashMap<String, bool>,
    known_procs: Option<&HashSet<String>>,
    known_vars: Option<&HashSet<String>>,
    file_lex_cache: &mut HashMap<String, LexedSource>,
    root: &Path,
    rel_path: Option<&str>,
) -> (bool, Vec<(String, &'static str, i64)>) {
    use dm::annotation::Annotation;

    let mut has_parent_call = false;
    let mut out = Vec::new();
    let mut seen: HashSet<(String, &'static str, i64)> = HashSet::new();
    let mut push_ref = |symbol: String, kind: &'static str, line: i64| {
        if seen.insert((symbol.clone(), kind, line)) {
            out.push((symbol, kind, line));
        }
    };
    let mut local_vars: HashSet<&str> = HashSet::new();
    let mut unscoped_vars: Vec<(&str, i64)> = Vec::new();

    let query_end = if range.end > range.start {
        range.end
    } else {
        next_column(range.start)
    };

    for (ann_range, ann) in annotations.get_range(range.start..query_end) {
        if ann_range.start.file != file_id || ann_range.start.is_builtins() {
            continue;
        }
        let line = ann_range.start.line as i64;
        match ann {
            Annotation::ParentCall if known_procs.is_some() => {
                has_parent_call = true;
            }
            Annotation::LocalVarScope(_, ident) if known_vars.is_some() => {
                local_vars.insert(ident.as_str());
            }
            Annotation::TypePath(rel_path_ast) => {
                if let Some(sym) = record_type_path_ann(rel_path_ast) {
                    push_ref(sym, "type", line);
                }
            }
            Annotation::MacroUse {
                name,
                definition_location,
                ..
            } if !definition_location.is_builtins() => {
                push_ref(name.clone(), "macro", line);
                if known_macros.get(name.as_str()).copied() == Some(true)
                    && let Some(rel) = rel_path
                    && let Some(lex) = read_file_lex_cached(file_lex_cache, root, rel)
                {
                    for r in extract_macro_arg_refs_in_lex(lex, ann_range.start, known_macros) {
                        push_ref(r.symbol, r.kind, r.line as i64);
                    }
                }
            }
            Annotation::UnscopedCall(ident) | Annotation::ScopedCall(_, ident) => {
                if let Some(kp) = known_procs
                    && kp.contains(ident.as_str())
                {
                    push_ref(ident.to_string(), "proc", line);
                }
            }
            Annotation::ScopedVar(_, ident) | Annotation::TypePathVar(_, ident) => {
                if let Some(kv) = known_vars
                    && kv.contains(ident.as_str())
                {
                    push_ref(ident.to_string(), "var", line);
                }
            }
            Annotation::UnscopedVar(ident) => {
                if let Some(kv) = known_vars
                    && kv.contains(ident.as_str())
                {
                    unscoped_vars.push((ident.as_str(), line));
                }
            }
            _ => {}
        }
    }

    for (ident, line) in unscoped_vars {
        if !local_vars.contains(ident) {
            push_ref(ident.to_owned(), "var", line);
        }
    }

    (has_parent_call, out)
}

fn find_var_initializer_range(
    annotations: &dm::annotation::AnnotationTree,
    assign_loc: dm::Location,
) -> Option<std::ops::Range<dm::Location>> {
    use dm::annotation::Annotation;
    annotations
        .get_location(assign_loc)
        .filter_map(|(r, ann)| match ann {
            Annotation::Variable(_) if r.start.file == assign_loc.file && r.end >= assign_loc => {
                Some(assign_loc..next_column(r.end))
            }
            _ => None,
        })
        .min_by_key(|r| {
            (
                r.end.line.saturating_sub(r.start.line),
                r.end.column.saturating_sub(r.start.column),
            )
        })
}

fn assign_file_segments(
    file_id: i64,
    includes_by_file: &HashMap<i64, Vec<(u32, i64)>>,
    next_seg: &mut i64,
    visiting: &mut HashSet<i64>,
    file_segments: &mut HashMap<i64, Vec<(u32, i64)>>,
) {
    if !visiting.insert(file_id) {
        return;
    }
    let mut segs = Vec::new();
    if let Some(children) = includes_by_file.get(&file_id) {
        for &(inc_line, child_fid) in children {
            let seg = *next_seg;
            *next_seg += 1;
            segs.push((inc_line, seg));
            assign_file_segments(
                child_fid,
                includes_by_file,
                next_seg,
                visiting,
                file_segments,
            );
        }
    }
    let tail = *next_seg;
    *next_seg += 1;
    segs.push((u32::MAX, tail));
    file_segments.entry(file_id).or_insert(segs);
    visiting.remove(&file_id);
}

fn build_file_segments(
    root_fid: Option<i64>,
    file_count: i64,
    includes_by_file: &HashMap<i64, Vec<(u32, i64)>>,
) -> HashMap<i64, Vec<(u32, i64)>> {
    let mut file_segments = HashMap::new();
    let mut visiting = HashSet::new();
    let mut next_seg = 1i64;
    if let Some(rfid) = root_fid {
        assign_file_segments(
            rfid,
            includes_by_file,
            &mut next_seg,
            &mut visiting,
            &mut file_segments,
        );
    }
    for fid in 1..=file_count {
        if !file_segments.contains_key(&fid) {
            assign_file_segments(
                fid,
                includes_by_file,
                &mut next_seg,
                &mut visiting,
                &mut file_segments,
            );
        }
    }
    file_segments
}

fn compute_load_order(
    file_segments: &HashMap<i64, Vec<(u32, i64)>>,
    file_id: Option<i64>,
    line: Option<i64>,
) -> i64 {
    let line_num = line.unwrap_or(0);
    let seg_id = file_id
        .and_then(|id| file_segments.get(&id))
        .map(|segs| {
            let line_u32 = u32::try_from(line_num).unwrap_or(0);
            let idx = segs.partition_point(|&(end_line, _)| end_line < line_u32);
            segs[idx].1
        })
        .unwrap_or(0);
    seg_id * 1_000_000 + line_num
}

#[derive(Debug)]
pub enum EnsureIndexResult {
    UpToDate,
    WaitedAndUpToDate,
    Built(IndexStats),
}

pub fn ensure_index(
    ctx: dm::Context,
    dme_path: PathBuf,
    root: &Path,
    db_path: &Path,
    force: bool,
    on_wait: impl FnOnce(),
    on_build_start: impl FnOnce(),
) -> Result<EnsureIndexResult> {
    if !force && !is_index_stale(db_path, root, &dme_path)? {
        return Ok(EnsureIndexResult::UpToDate);
    }

    let mut waited = false;
    let _lock = IndexBuildLock::acquire(db_path, |_| {
        waited = true;
        on_wait();
    })?;

    if !force && !is_index_stale(db_path, root, &dme_path)? {
        return Ok(if waited {
            EnsureIndexResult::WaitedAndUpToDate
        } else {
            EnsureIndexResult::UpToDate
        });
    }

    on_build_start();
    let stats = build_index_with_context(ctx, dme_path, root, db_path)?;
    Ok(EnsureIndexResult::Built(stats))
}

#[cfg(test)]
pub fn build_index(root: &Path, explicit_dme: Option<&Path>, db_path: &Path) -> Result<IndexStats> {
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
    pp.enable_annotations();
    let mut annotations = dm::annotation::AnnotationTree::default();
    let tree = {
        let mut parser = dm::Parser::new(&context, &mut pp);
        parser.annotate_to(&mut annotations);
        parser.parse_object_tree()
    };
    let mut raw_includes: Vec<(dm::FileId, u32, PathBuf)> = Vec::new();
    if let Some(pp_ann) = pp.take_annotations() {
        for (ann_range, ann) in pp_ann.iter() {
            if let dm::annotation::Annotation::Include(target_path) = ann
                && !ann_range.start.is_builtins()
                && ann_range.start.file != dm::FileId::UNKNOWN
            {
                raw_includes.push((
                    ann_range.start.file,
                    ann_range.start.line,
                    target_path.clone(),
                ));
            }
        }
        annotations.merge(pp_ann);
    }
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
            return Err(anyhow!(
                "DM fixture has parse errors:\n{}",
                errors.join("\n")
            ));
        }
    }

    // Prepare atomic temp database.
    let db_parent = db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(db_parent).with_context(|| {
        format!(
            "failed to create dir {} ({WRITABLE_DB_HINT})",
            db_parent.display()
        )
    })?;
    let tmp_db = tempfile::Builder::new()
        .prefix(".dm-index-")
        .suffix(".sqlite.tmp")
        .tempfile_in(db_parent)
        .with_context(|| {
            format!(
                "failed to create temp db in {} ({WRITABLE_DB_HINT})",
                db_parent.display()
            )
        })?;

    let mut conn = Connection::open(tmp_db.path())
        .with_context(|| format!("failed to open temp db {}", tmp_db.path().display()))?;
    conn.execute_batch(
        "PRAGMA journal_mode = OFF;
         PRAGMA synchronous = OFF;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -64000;",
    )?;
    create_schema(&conn)?;

    let mut file_id_map: HashMap<String, i64> = HashMap::new();
    let mut file_loc_cache: HashMap<dm::FileId, (Option<i64>, String)> = HashMap::new();
    let mut file_lex_cache: HashMap<String, LexedSource> = HashMap::new();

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
                    next_id += 1;
                    file_count += 1;
                }
            }
        }

        let mut includes_by_file: HashMap<i64, Vec<(u32, i64)>> = HashMap::new();
        for (parent_file, inc_line, child_path) in &raw_includes {
            let parent_p = context.file_path(*parent_file);
            let parent_rel = to_rel_path(&parent_p, root, canon_root.as_deref());
            let child_rel = to_rel_path(child_path, root, canon_root.as_deref());
            if let (Some(&parent_fid), Some(&child_fid)) =
                (file_id_map.get(&parent_rel), file_id_map.get(&child_rel))
            {
                includes_by_file
                    .entry(parent_fid)
                    .or_default()
                    .push((*inc_line, child_fid));
            }
        }
        for children in includes_by_file.values_mut() {
            children.sort_by_key(|&(line, _)| line);
        }
        let root_fid = file_id_map.get(&dme_rel).copied();
        let file_segments = build_file_segments(root_fid, file_count as i64, &includes_by_file);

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
        let mut known_vars: HashSet<String> = HashSet::new();
        for ty in tree.iter_types() {
            let t = ty.get();
            for (pname, tproc) in &t.procs {
                if tproc.value.iter().any(|pv| !pv.location.is_builtins()) {
                    known_procs.insert(pname.to_string());
                }
            }
            for (vname, tvar) in &t.vars {
                let non_builtin = !tvar.value.location.is_builtins()
                    || tvar
                        .declaration
                        .as_ref()
                        .is_some_and(|d| !d.location.is_builtins());
                if non_builtin {
                    known_vars.insert(vname.to_string());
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
                let load_order = compute_load_order(&file_segments, fid, line_opt);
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
                    let load_order = compute_load_order(&file_segments, vfid, vline);
                    let is_decl = if tvar.declaration.is_some() { 1 } else { 0 };
                    let var_type = tvar
                        .declaration
                        .as_ref()
                        .map(|d| d.var_type.to_string())
                        .filter(|s| !s.is_empty());
                    let const_value = tvar.value.constant.as_ref().map(|c| c.to_string());
                    let raw_expr = match (vrel.as_deref(), vline) {
                        (Some(rel), Some(l)) => {
                            read_file_lex_cached(&mut file_lex_cache, root, rel)
                                .and_then(|lex| extract_var_raw_expr_in_lex(lex, l as usize))
                        }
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
                    if type_path.is_empty() {
                        stmt_fts.execute(params![
                            "var",
                            vname.as_str(),
                            "",
                            vname.as_str(),
                            vrel.as_deref().unwrap_or("")
                        ])?;
                    }
                    var_count += 1;

                    // Record type-path and macro refs inside var values using dreammaker's
                    // constant evaluator and annotation tree.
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
                        if tvar.value.expression.is_some()
                            && !tvar.value.location.is_builtins()
                            && tvar.value.location.file != dm::FileId::UNKNOWN
                            && let Some(var_range) =
                                find_var_initializer_range(&annotations, tvar.value.location)
                        {
                            let (_, var_refs) = extract_refs_from_annotations(
                                &annotations,
                                var_range,
                                tvar.value.location.file,
                                &known_macros,
                                None,
                                None,
                                &mut file_lex_cache,
                                root,
                                vrel.as_deref(),
                            );
                            for (sym, kind, rline) in var_refs {
                                if matches!(kind, "type" | "macro")
                                    && seen_var_refs.insert((sym.clone(), kind))
                                {
                                    stmt_ref.execute(params![
                                        sym,
                                        kind,
                                        type_path,
                                        format!("var/{}", vname),
                                        fid,
                                        rline
                                    ])?;
                                    ref_count += 1;
                                }
                            }
                        }
                    }
                }

                // Procs
                for (pname, tproc) in &ty.procs {
                    let is_verb = tproc.declaration.as_ref().is_some_and(|d| d.kind.is_verb());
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
                        let load_order =
                            compute_load_order(&file_segments, Some(fid), Some(line_start_i64));
                        let params_str = pval
                            .parameters
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", ");

                        let (body_end_loc, line_end_u32) = proc_line_end(
                            pval,
                            line_start_i64 as u32,
                            &mut file_lex_cache,
                            root,
                            &rel,
                        );
                        let line_end_i64 = line_end_u32 as i64;
                        let (has_parent, refs) = extract_refs_from_annotations(
                            &annotations,
                            pval.location..body_end_loc,
                            pval.location.file,
                            &known_macros,
                            Some(&known_procs),
                            Some(&known_vars),
                            &mut file_lex_cache,
                            root,
                            Some(&rel),
                        );
                        for (symbol, kind, rline) in refs {
                            stmt_ref.execute(params![
                                symbol,
                                kind,
                                type_path,
                                pname.as_str(),
                                fid,
                                rline
                            ])?;
                            ref_count += 1;
                        }
                        let has_parent_call = if has_parent { 1 } else { 0 };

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
        tx.execute(
            "INSERT INTO symbols_fts(symbols_fts) VALUES('optimize')",
            [],
        )?;

        let head_commit = git_head_commit(root);
        let dme_mtime = file_mtime_secs(&dme_path).unwrap_or_default();
        let built_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs().to_string())
            .unwrap_or_default();

        {
            let mut stmt_meta = tx.prepare("INSERT INTO meta (key, value) VALUES (?1, ?2)")?;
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
            stmt_meta.execute(params!["head_commit", head_commit.as_deref().unwrap_or("")])?;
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

    tmp_db.persist(db_path).map_err(|e| {
        anyhow!(
            "failed to persist temp db to {} ({WRITABLE_DB_HINT}): {}",
            db_path.display(),
            e.error
        )
    })?;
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
    use indoc::indoc;

    #[test]
    fn extracts_multiline_list_var_initializer() {
        let src = indoc! {r#"
            var/list/items = list(
                "a",
                "b",
            )
            var/next = 1
        "#}
        .to_owned();
        let lex = LexedSource::new(src);
        let expr = extract_var_raw_expr_in_lex(&lex, 1).expect("expected raw expr");
        assert_eq!(expr, "list(\"a\", \"b\",)");
    }

    #[test]
    fn extracts_backslash_continued_var_initializer_without_comments() {
        let src = indoc! {r#"
            var/rate = 0.5 * /* half rate */ \
                REM // base multiplier
            var/next = 1
        "#}
        .to_owned();
        let lex = LexedSource::new(src);
        let expr = extract_var_raw_expr_in_lex(&lex, 1).expect("expected raw expr");
        assert_eq!(expr, "0.5 * REM");
    }

    fn index_fixture(src: &str) -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().expect("create temp dir");
        fs::write(dir.path().join("a.dm"), src).unwrap();
        fs::write(dir.path().join("a.dme"), "#include \"a.dm\"\n").unwrap();
        let db_path = dir.path().join("idx.sqlite");
        build_index(dir.path(), None, &db_path).expect("build_index succeeds");
        let conn = crate::db::open_readonly(&db_path).unwrap();
        (dir, conn)
    }

    #[test]
    fn dreammaker_body_range_handles_blocks_comments_multiline_params_ifdef_and_eof() {
        let src = indoc! {r#"
            /datum/reagent/proc/on_mob_life(mob/M)
                if(M)
                    return 1
                return 2

            // Next proc doc comment
            /datum/reagent/proc/other(
                    a,
                    b)
                var/msg = {"hello
            at column zero
                "}
            #ifdef DEBUG
                world.log << msg
            #endif
                return msg
        "#};
        let (_dir, conn) = index_fixture(src);
        let get_range = |name: &str| -> (i64, i64) {
            conn.query_row(
                "SELECT line_start, line_end FROM procs WHERE name = ?1",
                [name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        };
        assert_eq!(get_range("on_mob_life"), (1, 4));
        assert_eq!(get_range("other"), (7, 16));
    }

    #[test]
    fn dreammaker_annotations_handle_raw_strings_parent_calls_root_types_and_defaults() {
        let src = indoc! {r#"
            #define ACID_SCALE 2
            #define FAKE_RAW_MACRO 99
            #define TEMP_MACRO 7
            /proc/apply_damage(x)
                return x
            /proc/drop_location()
                return null
            /mob/living/carbon/human/proc/acid_act(acidpwr, acid_volume)
                var/acidity = acidpwr * min(acid_volume * ACID_SCALE, 0.1)
                apply_damage(acidity)
                var/t = /datum/component/acid
                var/e = /exception
                return e ? t : TEMP_MACRO
            #undef TEMP_MACRO
            /mob/proc/no_parent()
                // ..()
                var/s = "..()"
                var/r = @{"// not a comment
            ..()
            FAKE_RAW_MACRO
            "}
                var/r2 = @(END)FAKE_RAW_MACRO END
                return TEMP_MACRO ? s : (r && r2)
            /obj/item/proc/dump(atom/target = drop_location())
                if(istype(target, /turf))
                    return 1
            /mob/Login()
                . = ..()
                return
        "#};
        let (_dir, conn) = index_fixture(src);

        let has_parent = |name: &str| -> bool {
            conn.query_row(
                "SELECT has_parent_call FROM procs WHERE name = ?1",
                [name],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
                != 0
        };
        assert!(has_parent("Login"));
        assert!(!has_parent("no_parent"));

        let refs_of = |proc_name: &str| -> Vec<(String, String, i64)> {
            conn.prepare(
                "SELECT symbol, kind, line FROM refs WHERE from_proc = ?1 ORDER BY line, kind, symbol",
            )
            .unwrap()
            .query_map([proc_name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
        };

        let acid_refs = refs_of("acid_act");
        assert!(acid_refs.contains(&("ACID_SCALE".to_owned(), "macro".to_owned(), 9)));
        assert!(acid_refs.contains(&("apply_damage".to_owned(), "proc".to_owned(), 10)));
        assert!(acid_refs.contains(&("/datum/component/acid".to_owned(), "type".to_owned(), 11)));
        assert!(acid_refs.contains(&("/exception".to_owned(), "type".to_owned(), 12)));
        assert!(acid_refs.contains(&("TEMP_MACRO".to_owned(), "macro".to_owned(), 13)));
        assert!(!acid_refs.iter().any(|(s, _, _)| s == "acid_act"));

        let no_parent_refs = refs_of("no_parent");
        assert!(!no_parent_refs.iter().any(|(s, _, _)| s == "FAKE_RAW_MACRO"));
        // TEMP_MACRO was #undef'd before no_parent, so dreammaker does not emit MacroUse.
        assert!(!no_parent_refs.iter().any(|(s, _, _)| s == "TEMP_MACRO"));

        let dump_refs = refs_of("dump");
        assert!(dump_refs.contains(&("drop_location".to_owned(), "proc".to_owned(), 24)));
        assert!(dump_refs.contains(&("/turf".to_owned(), "type".to_owned(), 25)));
        assert!(!dump_refs.iter().any(|(s, _, _)| s == "dump"));
    }

    #[test]
    fn concurrent_ensure_index_builds_only_once() {
        use std::sync::{Arc, Barrier};

        let dir = tempfile::tempdir().expect("create temp dir");
        fs::write(dir.path().join("a.dm"), "/datum/foo\n/datum/bar\n").unwrap();
        fs::write(dir.path().join("a.dme"), "#include \"a.dm\"\n").unwrap();
        let db_path = dir.path().join("idx.sqlite");

        let thread_count = 3;
        let barrier = Arc::new(Barrier::new(thread_count));
        let mut handles = Vec::new();

        for _ in 0..thread_count {
            let root = dir.path().to_path_buf();
            let db = db_path.clone();
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                let (ctx, dme_path) = prepare_context(&root, None).expect("prepare_context");
                b.wait();
                ensure_index(ctx, dme_path, &root, &db, false, || {}, || {})
                    .expect("ensure_index succeeds")
            }));
        }

        let mut built_count = 0usize;
        let mut skipped_count = 0usize;
        for h in handles {
            match h.join().unwrap() {
                EnsureIndexResult::Built(_) => built_count += 1,
                EnsureIndexResult::UpToDate | EnsureIndexResult::WaitedAndUpToDate => {
                    skipped_count += 1;
                }
            }
        }

        assert_eq!(built_count, 1, "exactly one thread should build the index");
        assert_eq!(skipped_count, thread_count - 1);
    }
}
