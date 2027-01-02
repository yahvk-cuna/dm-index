mod cli;
mod db;
mod format;
mod indexer;
mod query;
mod schema;
mod slicer;

use std::process::ExitCode;

use anyhow::{Result, anyhow};
use clap::Parser;

use crate::cli::{CacheCommand, Cli, Command};
use crate::db::{
    DEFAULT_MAX_CACHES_PER_REPO, cmd_cache_clear, cmd_cache_ls, cmd_cache_prune, default_db_path,
    evict_old_repo_caches, git_head_commit, git_is_dirty, is_index_stale, open_readonly,
    touch_cache_entry,
};
use crate::indexer::{EnsureIndexResult, ensure_index, prepare_context};
use crate::query::{
    IndexStatusJson, QueryOpts, cmd_children, cmd_file, cmd_find, cmd_get, cmd_macro, cmd_proc,
    cmd_refs, cmd_sql, cmd_status, cmd_type,
};
use crate::schema::cmd_schema;

fn print_up_to_date(
    cli: &Cli,
    db_path: &std::path::Path,
    expected_dme: Option<&std::path::Path>,
) -> Result<()> {
    if cli.json {
        let conn = open_readonly(db_path)?;
        let opts = QueryOpts {
            root: cli.root.as_path(),
            json: true,
            max_tokens: cli.effective_max_tokens(),
            fold_macros: &cli.fold_macros,
        };
        print!("{}", cmd_status(&conn, &opts, db_path, expected_dme)?);
    } else {
        println!("index up-to-date: {}", db_path.display());
    }
    Ok(())
}

fn run() -> Result<()> {
    let cli = Cli::parse();

    if let Command::Schema { command } = &cli.command {
        print!("{}", cmd_schema(*command, cli.json)?);
        return Ok(());
    }

    if let Command::Cache { action } = &cli.command {
        let output = match action {
            CacheCommand::Ls => cmd_cache_ls(cli.json)?,
            CacheCommand::Prune {
                dry_run,
                older_than,
            } => cmd_cache_prune(*dry_run, *older_than, cli.json)?,
            CacheCommand::Clear { dry_run } => cmd_cache_clear(*dry_run, cli.json)?,
        };
        print!("{output}");
        return Ok(());
    }

    let root = cli.root.as_path();

    if let Command::Index { force } = &cli.command {
        let (ctx, dme_path) = prepare_context(root, cli.dme.as_deref())?;
        let db_path = cli
            .db
            .clone()
            .unwrap_or_else(|| default_db_path(root, &dme_path));
        let stats = match ensure_index(
            ctx,
            dme_path.clone(),
            root,
            &db_path,
            *force,
            || {
                eprintln!(
                    "dm-index: waiting for ongoing index build at {}...",
                    db_path.display()
                );
            },
            || {},
        )? {
            EnsureIndexResult::UpToDate | EnsureIndexResult::WaitedAndUpToDate => {
                if cli.db.is_none() {
                    touch_cache_entry(&db_path);
                }
                return print_up_to_date(&cli, &db_path, Some(&dme_path));
            }
            EnsureIndexResult::Built(stats) => {
                if cli.db.is_none() {
                    evict_old_repo_caches(root, &dme_path, &db_path, DEFAULT_MAX_CACHES_PER_REPO);
                }
                stats
            }
        };
        if cli.json {
            let head = git_head_commit(root).unwrap_or_default();
            let status = IndexStatusJson {
                db: db_path.display().to_string(),
                dme: stats.dme_rel,
                stale: false,
                dirty: git_is_dirty(root).unwrap_or(false),
                recorded_head: head.clone(),
                current_head: head,
                db_bytes: stats.db_bytes,
                files: stats.file_count as u64,
                types: stats.type_count as u64,
                procs: stats.proc_count as u64,
                vars: stats.var_count as u64,
                macros: stats.macro_count as u64,
                refs: stats.ref_count as u64,
                rebuilt: Some(true),
                elapsed_ms: Some(stats.elapsed_ms),
            };
            println!("{}", serde_json::to_string(&status)?);
        } else {
            println!(
                "indexed {} in {}ms ({:.2} MB): {} files, {} types, {} procs, {} vars, {} macros, {} refs",
                stats.dme_rel,
                stats.elapsed_ms,
                stats.db_bytes as f64 / (1024.0 * 1024.0),
                stats.file_count,
                stats.type_count,
                stats.proc_count,
                stats.var_count,
                stats.macro_count,
                stats.ref_count
            );
        }
        return Ok(());
    }

    // Auto-build or refresh stale index for query commands unless --no-auto-index or status.
    let (db_path, status_dme) = if matches!(cli.command, Command::Status) {
        match (&cli.db, cli.dme.as_deref()) {
            (Some(db), Some(explicit_dme)) => {
                let (_, dme_path) = prepare_context(root, Some(explicit_dme))?;
                (db.clone(), Some(dme_path))
            }
            (Some(db), None) => (db.clone(), None),
            (None, explicit_dme) => {
                let (_, dme_path) = prepare_context(root, explicit_dme)?;
                let db = default_db_path(root, &dme_path);
                (db, Some(dme_path))
            }
        }
    } else {
        let (ctx, dme_path) = prepare_context(root, cli.dme.as_deref())?;
        let db_path = cli
            .db
            .clone()
            .unwrap_or_else(|| default_db_path(root, &dme_path));
        if cli.no_auto_index {
            if is_index_stale(&db_path, root, &dme_path)? {
                return Err(anyhow!(
                    "index missing or stale at {} (run `dm-index index`)",
                    db_path.display()
                ));
            }
            if cli.db.is_none() {
                touch_cache_entry(&db_path);
            }
        } else {
            let dme_for_evict = dme_path.clone();
            match ensure_index(
                ctx,
                dme_path,
                root,
                &db_path,
                false,
                || {
                    eprintln!(
                        "dm-index: waiting for ongoing index build at {}...",
                        db_path.display()
                    );
                },
                || {
                    eprintln!("dm-index: building index at {}...", db_path.display());
                },
            )? {
                EnsureIndexResult::Built(stats) => {
                    if cli.db.is_none() {
                        evict_old_repo_caches(
                            root,
                            &dme_for_evict,
                            &db_path,
                            DEFAULT_MAX_CACHES_PER_REPO,
                        );
                    }
                    eprintln!(
                        "dm-index: indexed {} ({} types, {} procs, {} macros) in {}ms",
                        stats.dme_rel,
                        stats.type_count,
                        stats.proc_count,
                        stats.macro_count,
                        stats.elapsed_ms
                    );
                }
                EnsureIndexResult::UpToDate | EnsureIndexResult::WaitedAndUpToDate => {
                    if cli.db.is_none() {
                        touch_cache_entry(&db_path);
                    }
                }
            }
        }
        (db_path, None)
    };

    if matches!(cli.command, Command::Status) && !db_path.exists() {
        return Err(anyhow!("index not found at {}", db_path.display()));
    }

    let conn = open_readonly(&db_path)?;
    let opts = QueryOpts {
        root,
        json: cli.json,
        max_tokens: cli.effective_max_tokens(),
        fold_macros: &cli.fold_macros,
    };

    let output = match &cli.command {
        Command::Index { .. } | Command::Cache { .. } | Command::Schema { .. } => unreachable!(),
        Command::Status => cmd_status(&conn, &opts, &db_path, status_dme.as_deref())?,
        Command::Find {
            query,
            kind,
            file,
            limit,
        } => cmd_find(&conn, &opts, query, *kind, file.as_deref(), *limit)?,
        Command::File { path } => cmd_file(&conn, &opts, path)?,
        Command::Type {
            targets,
            inherited,
            include_root,
            vars,
            no_vars,
            no_procs,
        } => cmd_type(
            &conn,
            &opts,
            targets,
            *inherited,
            *include_root,
            vars,
            *no_vars,
            *no_procs,
        )?,
        Command::Proc {
            targets,
            owner,
            file,
            code,
            hash,
            with_parents,
            macros,
            keep_comments,
            no_fold,
            raw,
        } => cmd_proc(
            &conn,
            &opts,
            targets,
            owner.as_deref(),
            file.as_deref(),
            *code,
            *hash,
            *with_parents,
            *macros,
            *keep_comments || *raw,
            *no_fold || *raw,
        )?,
        Command::Macro { names, depth } => cmd_macro(&conn, &opts, names, *depth)?,
        Command::Get { symbols } => cmd_get(&conn, &opts, symbols)?,
        Command::Refs {
            symbol,
            kind,
            file,
            snippet,
        } => cmd_refs(&conn, &opts, symbol, *kind, file.as_deref(), *snippet)?,
        Command::Children { type_path, depth } => cmd_children(&conn, &opts, type_path, *depth)?,
        Command::Sql { query, schema } => cmd_sql(&conn, &opts, query.as_deref(), *schema)?,
    };

    print!("{output}");
    Ok(())
}

fn main() -> ExitCode {
    if let Err(err) = run() {
        eprintln!("error: {err:#}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}
