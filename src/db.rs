use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use humansize::{BINARY, format_size};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use schemars::JsonSchema;
use serde::Serialize;
use xxhash_rust::xxh3::xxh3_64;

pub const SCHEMA_VERSION: &str = "4";

/// Maximum number of per-commit default cache files kept per `(root, dme)` pair.
pub const DEFAULT_MAX_CACHES_PER_REPO: usize = 3;

const HEAD_HASH_PREFIX_LEN: usize = 12;
const STALE_TMP_AGE_SECS: u64 = 3600;
const SECS_PER_DAY: u64 = 86_400;

pub fn default_cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("dm-index")
}

fn repo_cache_key(root: &Path, dme_path: &Path) -> String {
    let canon_root = fs::canonicalize(root).ok();
    let canonical = canon_root.as_deref().unwrap_or(root);
    let name = canonical
        .file_name()
        .and_then(|n| n.to_str())
        .map(sanitize_repo_name)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "repo".to_owned());
    let dme_rel = to_rel_path(dme_path, root, canon_root.as_deref());
    let canon_bytes = canonical.as_os_str().as_encoded_bytes();
    let mut hash_input = Vec::with_capacity(canon_bytes.len() + 1 + dme_rel.len());
    hash_input.extend_from_slice(canon_bytes);
    hash_input.push(0);
    hash_input.extend_from_slice(dme_rel.as_bytes());
    let hash = xxh3_64(&hash_input);
    format!("{name}-{hash:016x}")
}

fn default_db_path_in_dir(
    cache_dir: &Path,
    root: &Path,
    dme_path: &Path,
    head_commit: Option<&str>,
) -> PathBuf {
    let key = repo_cache_key(root, dme_path);
    match head_commit.filter(|h| !h.is_empty()) {
        Some(head) => {
            let short = &head[..head.floor_char_boundary(HEAD_HASH_PREFIX_LEN.min(head.len()))];
            cache_dir.join(format!("{key}-{short}.sqlite"))
        }
        None => cache_dir.join(format!("{key}.sqlite")),
    }
}

pub fn default_db_path(root: &Path, dme_path: &Path) -> PathBuf {
    let cache_dir = default_cache_dir();
    let head = git_head_commit(root);
    default_db_path_in_dir(&cache_dir, root, dme_path, head.as_deref())
}

/// Best-effort LRU timestamp update on cache hit.
///
/// Updates file `mtime` rather than relying on `atime`, because many filesystems mount with
/// `relatime`/`noatime`. Never fails queries if the cache file is read-only.
pub fn touch_cache_entry(db_path: &Path) {
    if let Ok(file) = fs::OpenOptions::new().write(true).open(db_path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

fn is_sibling_cache_file(file_name: &str, key: &str) -> bool {
    let Some(rest) = file_name.strip_prefix(key) else {
        return false;
    };
    if rest == ".sqlite" {
        return true;
    }
    let Some(suffix) = rest.strip_prefix('-') else {
        return false;
    };
    let Some(commit) = suffix.strip_suffix(".sqlite") else {
        return false;
    };
    !commit.is_empty() && commit.bytes().all(|b| b.is_ascii_hexdigit())
}

fn evict_old_repo_caches_in_dir(cache_dir: &Path, key: &str, keep_path: &Path, max_keep: usize) {
    if max_keep == 0 || !cache_dir.exists() {
        return;
    }
    let Ok(read_dir) = fs::read_dir(cache_dir) else {
        return;
    };
    let keep_name = keep_path.file_name();
    let mut siblings: Vec<(SystemTime, String, PathBuf)> = Vec::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.file_name() == keep_name {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !is_sibling_cache_file(file_name, key) {
            continue;
        }
        let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
        siblings.push((mtime, file_name.to_owned(), path));
    }

    let keep_siblings = max_keep.saturating_sub(1);
    if siblings.len() <= keep_siblings {
        return;
    }

    // Most recently accessed first; break ties deterministically by name.
    siblings.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    for (_, _, old_path) in siblings.into_iter().skip(keep_siblings) {
        if fs::remove_file(&old_path).is_ok() {
            try_remove_companion_lock(&old_path);
        }
    }
}

/// Remove the least-recently-accessed default cache files for `(root, dme_path)` beyond `max_keep`.
pub fn evict_old_repo_caches(root: &Path, dme_path: &Path, keep_path: &Path, max_keep: usize) {
    let cache_dir = default_cache_dir();
    let key = repo_cache_key(root, dme_path);
    evict_old_repo_caches_in_dir(&cache_dir, &key, keep_path, max_keep);
}

fn sanitize_repo_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    cleaned.trim_matches('_').to_owned()
}

fn path_to_posix_string(path: &Path) -> String {
    let s = path.to_string_lossy();
    if s == "." {
        String::new()
    } else {
        s.replace('\\', "/")
    }
}

pub fn normalize_rel_path(path: &str) -> String {
    path_to_posix_string(&path_clean::clean(path.replace('\\', "/")))
}

pub fn to_rel_path(path: &Path, root: &Path, canon_root: Option<&Path>) -> String {
    if let Some(cr) = canon_root
        && let Ok(cp) = fs::canonicalize(path)
        && let Ok(r) = cp.strip_prefix(cr)
    {
        return path_to_posix_string(r);
    }
    let clean_path = path_clean::clean(path);
    let clean_root = path_clean::clean(root);
    let rel = clean_path.strip_prefix(&clean_root).unwrap_or(&clean_path);
    path_to_posix_string(rel)
}

pub fn git_head_commit(root: &Path) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if s.is_empty() { None } else { Some(s) }
}

pub fn git_is_dirty(root: &Path) -> Option<bool> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain", "--untracked-files=no"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(!String::from_utf8_lossy(&output.stdout).trim().is_empty())
}

pub fn file_mtime_secs(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let dur = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(dur.as_secs().to_string())
}

pub fn lock_path_for(db_path: &Path) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

/// Appended to index write failures (e.g. a sandboxed shell that cannot write the default cache dir).
pub const WRITABLE_DB_HINT: &str =
    "index location must be writable; pass --db <FILE> or set DM_INDEX_DB to a writable path";

pub struct IndexBuildLock {
    file: fs::File,
}

impl IndexBuildLock {
    pub fn acquire(db_path: &Path, on_wait: impl FnOnce(&Path)) -> Result<Self> {
        let lock_path = lock_path_for(db_path);
        let parent = lock_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent).with_context(|| {
            format!(
                "failed to create dir {} ({WRITABLE_DB_HINT})",
                parent.display()
            )
        })?;
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .with_context(|| {
                format!(
                    "failed to open lock file {} ({WRITABLE_DB_HINT})",
                    lock_path.display()
                )
            })?;
        match file.try_lock() {
            Ok(()) => Ok(Self { file }),
            Err(fs::TryLockError::WouldBlock) => {
                on_wait(&lock_path);
                file.lock().with_context(|| {
                    format!("failed to acquire lock on {}", lock_path.display())
                })?;
                Ok(Self { file })
            }
            Err(fs::TryLockError::Error(e)) => {
                Err(e).with_context(|| format!("failed to acquire lock on {}", lock_path.display()))
            }
        }
    }
}

impl Drop for IndexBuildLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn try_remove_companion_lock(sqlite_path: &Path) {
    let lock_path = lock_path_for(sqlite_path);
    try_remove_unlocked_lock_file(&lock_path);
}

fn try_remove_unlocked_lock_file(lock_path: &Path) {
    let Ok(file) = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(lock_path)
    else {
        return;
    };
    if file.try_lock().is_ok() {
        let _ = fs::remove_file(lock_path);
        let _ = file.unlock();
    }
}

pub fn open_readonly(db_path: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("failed to open SQLite index at {}", db_path.display()))?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(conn)
}

pub fn get_meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    let val = conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
            row.get::<_, String>(0)
        })
        .optional()?;
    Ok(val)
}

pub fn is_index_stale(db_path: &Path, root: &Path, dme_path: &Path) -> Result<bool> {
    if !db_path.exists() {
        return Ok(true);
    }
    let Ok(conn) = open_readonly(db_path) else {
        return Ok(true);
    };
    let Ok(Some(ver)) = get_meta(&conn, "schema_version") else {
        return Ok(true);
    };
    if ver != SCHEMA_VERSION {
        return Ok(true);
    }
    let canon_root = fs::canonicalize(root).ok();
    let cur_root = canon_root
        .as_deref()
        .unwrap_or(root)
        .to_string_lossy()
        .into_owned();
    let recorded_root = get_meta(&conn, "root_dir")?;
    if recorded_root.as_deref() != Some(cur_root.as_str()) {
        return Ok(true);
    }
    let cur_dme = to_rel_path(dme_path, root, canon_root.as_deref());
    let recorded_dme = get_meta(&conn, "dme_path")?;
    if recorded_dme.as_deref() != Some(cur_dme.as_str()) {
        return Ok(true);
    }
    if let Some(current_head) = git_head_commit(root) {
        let recorded = get_meta(&conn, "head_commit")?;
        return Ok(recorded.as_deref() != Some(current_head.as_str()));
    }
    let current_mtime = file_mtime_secs(dme_path).unwrap_or_default();
    let recorded_mtime = get_meta(&conn, "dme_mtime")?.unwrap_or_default();
    Ok(recorded_mtime != current_mtime)
}

pub fn create_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );

        CREATE TABLE files (
            id INTEGER PRIMARY KEY,
            rel_path TEXT NOT NULL UNIQUE,
            load_order INTEGER NOT NULL
        );

        CREATE TABLE types (
            id INTEGER PRIMARY KEY,
            path TEXT NOT NULL UNIQUE,
            parent_path TEXT,
            file_id INTEGER REFERENCES files(id),
            line INTEGER
        );

        CREATE TABLE type_vars (
            id INTEGER PRIMARY KEY,
            type_path TEXT NOT NULL,
            name TEXT NOT NULL,
            var_type TEXT,
            const_value TEXT,
            raw_expr TEXT,
            file_id INTEGER REFERENCES files(id),
            decl_file_id INTEGER REFERENCES files(id),
            line INTEGER,
            load_order INTEGER NOT NULL,
            is_decl INTEGER NOT NULL
        );

        CREATE TABLE procs (
            id INTEGER PRIMARY KEY,
            owner_path TEXT NOT NULL,
            name TEXT NOT NULL,
            is_verb INTEGER NOT NULL,
            params TEXT NOT NULL,
            file_id INTEGER NOT NULL REFERENCES files(id),
            line_start INTEGER NOT NULL,
            line_end INTEGER NOT NULL,
            load_order INTEGER NOT NULL,
            override_index INTEGER NOT NULL,
            has_parent_call INTEGER NOT NULL
        );

        CREATE TABLE macros (
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            params TEXT,
            body TEXT NOT NULL,
            file_id INTEGER REFERENCES files(id),
            decl_file_id INTEGER REFERENCES files(id),
            line INTEGER,
            load_order INTEGER NOT NULL
        );

        CREATE TABLE refs (
            id INTEGER PRIMARY KEY,
            symbol TEXT NOT NULL,
            kind TEXT NOT NULL,
            from_owner TEXT,
            from_proc TEXT,
            file_id INTEGER NOT NULL REFERENCES files(id),
            line INTEGER NOT NULL
        );

        CREATE VIRTUAL TABLE symbols_fts USING fts5(
            kind,
            name,
            owner,
            path,
            file,
            tokenize='unicode61 tokenchars _'
        );
        "#,
    )?;
    Ok(())
}

pub fn create_indexes(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        r#"
        CREATE INDEX idx_types_parent ON types(parent_path);
        CREATE INDEX idx_types_file ON types(file_id);
        CREATE INDEX idx_type_vars_type_name ON type_vars(type_path, name);
        CREATE INDEX idx_procs_name ON procs(name);
        CREATE INDEX idx_procs_owner_name ON procs(owner_path, name);
        CREATE INDEX idx_procs_file_line ON procs(file_id, line_start);
        CREATE INDEX idx_macros_name ON macros(name);
        CREATE INDEX idx_macros_file ON macros(file_id);
        CREATE INDEX idx_refs_symbol_kind ON refs(symbol, kind);
        "#,
    )?;
    Ok(())
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CacheEntryStatus {
    Ok,
    Orphan,
    StaleSchema,
    Corrupt,
    Temp,
}

impl CacheEntryStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Orphan => "orphan",
            Self::StaleSchema => "stale-schema",
            Self::Corrupt => "corrupt",
            Self::Temp => "temp",
        }
    }
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct CacheEntry {
    pub path: String,
    pub file: String,
    pub status: CacheEntryStatus,
    pub bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub built_at: Option<String>,
    pub mtime_secs: u64,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CacheLsJson {
    pub cache_dir: String,
    pub total_files: usize,
    pub total_bytes: u64,
    pub entries: Vec<CacheEntry>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CacheRemovedItem {
    pub path: String,
    pub file: String,
    pub reason: &'static str,
    pub bytes: u64,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CacheCleanJson {
    pub cache_dir: String,
    pub dry_run: bool,
    pub removed_files: usize,
    pub reclaimed_bytes: u64,
    pub removed: Vec<CacheRemovedItem>,
}

fn is_managed_tmp(name: &str) -> bool {
    name.starts_with(".dm-index-") && name.ends_with(".sqlite.tmp")
}

fn is_managed_sqlite(name: &str) -> bool {
    name.ends_with(".sqlite") && !name.starts_with('.')
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn scan_cache_entries(cache_dir: &Path) -> Result<Vec<CacheEntry>> {
    if !cache_dir.exists() {
        return Ok(Vec::new());
    }
    let mut entries = Vec::new();
    for entry in fs::read_dir(cache_dir)
        .with_context(|| format!("failed to read cache dir {}", cache_dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        let meta = match entry.metadata() {
            Ok(m) if m.is_file() => m,
            _ => continue,
        };
        let Some(file) = path.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
            continue;
        };
        let is_tmp = is_managed_tmp(&file);
        if !is_tmp && !is_managed_sqlite(&file) {
            continue;
        }
        let bytes = meta.len();
        let mtime_secs = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let (status, root_dir, built_at) = if is_tmp {
            (CacheEntryStatus::Temp, None, None)
        } else {
            inspect_sqlite_entry(&path)
        };

        entries.push(CacheEntry {
            path: path.display().to_string(),
            file,
            status,
            bytes,
            root_dir,
            built_at,
            mtime_secs,
        });
    }
    entries.sort_by(|a, b| a.file.cmp(&b.file));
    Ok(entries)
}

fn inspect_sqlite_entry(path: &Path) -> (CacheEntryStatus, Option<String>, Option<String>) {
    let Ok(conn) = open_readonly(path) else {
        return (CacheEntryStatus::Corrupt, None, None);
    };
    if conn
        .query_row("SELECT 1 FROM sqlite_master LIMIT 1", [], |_| Ok(()))
        .optional()
        .is_err()
    {
        return (CacheEntryStatus::Corrupt, None, None);
    }
    let Ok(Some(ver)) = get_meta(&conn, "schema_version") else {
        return (CacheEntryStatus::StaleSchema, None, None);
    };
    let root_dir = get_meta(&conn, "root_dir").ok().flatten();
    let built_at = get_meta(&conn, "built_at").ok().flatten();
    if ver != SCHEMA_VERSION {
        return (CacheEntryStatus::StaleSchema, root_dir, built_at);
    }
    let is_live = root_dir
        .as_deref()
        .is_some_and(|r| !r.is_empty() && Path::new(r).exists());
    if !is_live {
        return (CacheEntryStatus::Orphan, root_dir, built_at);
    }
    (CacheEntryStatus::Ok, root_dir, built_at)
}

pub fn cmd_cache_ls(json: bool) -> Result<String> {
    let cache_dir = default_cache_dir();
    let entries = scan_cache_entries(&cache_dir)?;
    let total_bytes: u64 = entries.iter().map(|e| e.bytes).sum();

    if json {
        let payload = CacheLsJson {
            cache_dir: cache_dir.display().to_string(),
            total_files: entries.len(),
            total_bytes,
            entries,
        };
        return Ok(format!("{}\n", serde_json::to_string(&payload)?));
    }

    let mut out = String::new();
    writeln!(out, "cache_dir: {}", cache_dir.display())?;
    if entries.is_empty() {
        writeln!(out, "(empty)")?;
    } else {
        for e in &entries {
            match &e.root_dir {
                Some(root) => writeln!(
                    out,
                    "[{}] {:>9}  {}  -> {}",
                    e.status.as_str(),
                    format_size(e.bytes, BINARY),
                    e.file,
                    root
                )?,
                None => writeln!(
                    out,
                    "[{}] {:>9}  {}",
                    e.status.as_str(),
                    format_size(e.bytes, BINARY),
                    e.file
                )?,
            }
        }
    }
    writeln!(
        out,
        "total: {} files, {}",
        entries.len(),
        format_size(total_bytes, BINARY)
    )?;
    Ok(out)
}

pub fn cmd_cache_prune(dry_run: bool, older_than_days: Option<u64>, json: bool) -> Result<String> {
    let cache_dir = default_cache_dir();
    let entries = scan_cache_entries(&cache_dir)?;
    let now = now_unix_secs();
    let mut removed = Vec::new();

    for e in entries {
        let age_secs = now.saturating_sub(e.mtime_secs);
        let reason = match e.status {
            CacheEntryStatus::Orphan => Some("orphan"),
            CacheEntryStatus::StaleSchema => Some("stale-schema"),
            CacheEntryStatus::Corrupt => Some("corrupt"),
            CacheEntryStatus::Temp if age_secs >= STALE_TMP_AGE_SECS => Some("stale-temp"),
            CacheEntryStatus::Temp => None,
            CacheEntryStatus::Ok => match older_than_days {
                Some(days) if age_secs >= days.saturating_mul(SECS_PER_DAY) => Some("older-than"),
                _ => None,
            },
        };
        if let Some(reason) = reason {
            if !dry_run {
                fs::remove_file(&e.path).with_context(|| format!("failed to remove {}", e.path))?;
                if e.status != CacheEntryStatus::Temp {
                    try_remove_companion_lock(Path::new(&e.path));
                }
            }
            removed.push(CacheRemovedItem {
                path: e.path,
                file: e.file,
                reason,
                bytes: e.bytes,
            });
        }
    }

    format_clean_output(&cache_dir, dry_run, removed, json)
}

pub fn cmd_cache_clear(dry_run: bool, json: bool) -> Result<String> {
    let cache_dir = default_cache_dir();
    let entries = scan_cache_entries(&cache_dir)?;
    let mut removed = Vec::new();

    for e in entries {
        if !dry_run {
            fs::remove_file(&e.path).with_context(|| format!("failed to remove {}", e.path))?;
            if e.status != CacheEntryStatus::Temp {
                try_remove_companion_lock(Path::new(&e.path));
            }
        }
        removed.push(CacheRemovedItem {
            path: e.path,
            file: e.file,
            reason: "clear",
            bytes: e.bytes,
        });
    }

    if !dry_run && cache_dir.exists() {
        remove_stray_lock_files(&cache_dir);
    }

    format_clean_output(&cache_dir, dry_run, removed, json)
}

fn remove_stray_lock_files(cache_dir: &Path) {
    let Ok(read_dir) = fs::read_dir(cache_dir) else {
        return;
    };
    for entry in read_dir.flatten() {
        let path = entry.path();
        if entry.metadata().is_ok_and(|m| m.is_file())
            && path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.ends_with(".sqlite.lock") && !name.starts_with('.'))
        {
            try_remove_unlocked_lock_file(&path);
        }
    }
}

fn format_clean_output(
    cache_dir: &Path,
    dry_run: bool,
    removed: Vec<CacheRemovedItem>,
    json: bool,
) -> Result<String> {
    let reclaimed_bytes: u64 = removed.iter().map(|r| r.bytes).sum();
    if json {
        let payload = CacheCleanJson {
            cache_dir: cache_dir.display().to_string(),
            dry_run,
            removed_files: removed.len(),
            reclaimed_bytes,
            removed,
        };
        return Ok(format!("{}\n", serde_json::to_string(&payload)?));
    }

    let verb = if dry_run { "would remove" } else { "removed" };
    let mut out = String::new();
    for item in &removed {
        writeln!(
            out,
            "{verb} [{}] {:>9}  {}",
            item.reason,
            format_size(item.bytes, BINARY),
            item.file
        )?;
    }
    writeln!(
        out,
        "{verb}: {} files, {} (in {})",
        removed.len(),
        format_size(reclaimed_bytes, BINARY),
        cache_dir.display()
    )?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indexer::build_index;

    fn temp_dir() -> tempfile::TempDir {
        tempfile::tempdir().expect("create temp dir")
    }

    fn run_git(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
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
    fn open_readonly_rejects_missing_file_and_writes() {
        let dir = temp_dir();
        let missing = dir.path().join("does_not_exist.sqlite");
        assert!(open_readonly(&missing).is_err());
        assert!(
            !missing.exists(),
            "open_readonly must not create missing file"
        );

        fs::write(dir.path().join("a.dm"), "/datum/foo\n").unwrap();
        fs::write(dir.path().join("a.dme"), "#include \"a.dm\"\n").unwrap();
        let db_path = dir.path().join("existing.sqlite");
        build_index(dir.path(), None, &db_path).unwrap();
        let ro = open_readonly(&db_path).unwrap();
        assert!(
            ro.execute("CREATE TABLE ro_check (x INT)", []).is_err(),
            "open_readonly connection must reject writes"
        );
    }

    #[test]
    fn is_index_stale_detects_missing_db_and_root_switch() {
        let root_a = temp_dir();
        let root_b = temp_dir();
        fs::write(root_a.path().join("a.dm"), "/datum/foo\n").unwrap();
        let dme_a = root_a.path().join("a.dme");
        fs::write(&dme_a, "#include \"a.dm\"\n").unwrap();

        let db_path = root_a.path().join("idx.sqlite");
        assert!(
            is_index_stale(&db_path, root_a.path(), &dme_a).unwrap(),
            "missing db must be stale"
        );

        build_index(root_a.path(), None, &db_path).unwrap();

        assert!(
            !is_index_stale(&db_path, root_a.path(), &dme_a).unwrap(),
            "same --root must be fresh"
        );
        assert!(
            is_index_stale(&db_path, root_b.path(), &dme_a).unwrap(),
            "switching --root must mark index stale"
        );
    }

    #[test]
    fn is_index_stale_detects_dme_switch() {
        let dir = temp_dir();
        fs::write(dir.path().join("a.dm"), "/datum/foo\n").unwrap();
        fs::write(dir.path().join("b.dm"), "/datum/bar\n").unwrap();
        let dme_a = dir.path().join("a.dme");
        let dme_b = dir.path().join("b.dme");
        fs::write(&dme_a, "#include \"a.dm\"\n").unwrap();
        fs::write(&dme_b, "#include \"b.dm\"\n").unwrap();

        let db_path = dir.path().join("idx.sqlite");
        build_index(dir.path(), Some(&dme_a), &db_path).unwrap();

        assert!(
            !is_index_stale(&db_path, dir.path(), &dme_a).unwrap(),
            "same --dme must be fresh"
        );
        assert!(
            is_index_stale(&db_path, dir.path(), &dme_b).unwrap(),
            "switching --dme on the same --db must mark index stale"
        );
    }

    #[test]
    fn default_db_path_separates_different_dme_entries() {
        let dir = temp_dir();
        let dme_a = dir.path().join("a.dme");
        let dme_b = dir.path().join("b.dme");
        fs::write(&dme_a, "").unwrap();
        fs::write(&dme_b, "").unwrap();

        let db_a = default_db_path(dir.path(), &dme_a);
        let db_b = default_db_path(dir.path(), &dme_b);
        assert_ne!(
            db_a, db_b,
            "different .dme entries under the same root should have distinct cache paths"
        );
        assert_eq!(
            db_a,
            default_db_path(dir.path(), Path::new("a.dme")),
            "relative and absolute paths to the same .dme should hash identically"
        );
        assert_eq!(
            db_a,
            default_db_path(dir.path(), &dir.path().join("./a.dme")),
            "paths with intermediate '.' segments should hash identically"
        );

        let sub = dir.path().join("sub");
        fs::create_dir_all(&sub).unwrap();
        let sub_dme = sub.join("c.dme");
        fs::write(&sub_dme, "").unwrap();
        assert_eq!(
            default_db_path(dir.path(), &sub_dme),
            default_db_path(dir.path(), Path::new("sub/./c.dme")),
            "intermediate /./ in relative .dme path should normalize"
        );
        assert_eq!(
            default_db_path(dir.path(), &dme_a),
            default_db_path(dir.path(), &sub.join("../a.dme")),
            "parent '..' segments inside root should canonicalize"
        );
    }

    #[test]
    fn normalize_rel_path_collapses_curdir_slashes_and_backslashes() {
        assert_eq!(normalize_rel_path("./a/./b//c.dm"), "a/b/c.dm");
        assert_eq!(normalize_rel_path("sub\\.\\a.dme"), "sub/a.dme");
        assert_eq!(normalize_rel_path("code/sub/../a.dm"), "code/a.dm");
        assert_eq!(normalize_rel_path("/abs/./dir//a.dme"), "/abs/dir/a.dme");
        assert_eq!(normalize_rel_path("../outside/./a.dm"), "../outside/a.dm");
        assert_eq!(normalize_rel_path("."), "");
    }

    #[test]
    fn to_rel_path_cleans_before_strip_prefix_when_canonicalize_fails() {
        assert_eq!(
            to_rel_path(Path::new("./repo/sub/../a.dme"), Path::new("repo"), None),
            "a.dme"
        );
        assert_eq!(
            to_rel_path(
                Path::new("/repo/sub/../../other/a.dme"),
                Path::new("/repo"),
                None
            ),
            "/other/a.dme"
        );
    }

    #[test]
    fn is_index_stale_detects_git_head_change() {
        let dir = temp_dir();
        fs::write(dir.path().join("a.dm"), "/datum/foo\n").unwrap();
        let dme = dir.path().join("a.dme");
        fs::write(&dme, "#include \"a.dm\"\n").unwrap();

        run_git(dir.path(), &["init"]);
        run_git(dir.path(), &["config", "user.email", "test@example.com"]);
        run_git(dir.path(), &["config", "user.name", "Test"]);
        run_git(dir.path(), &["add", "a.dme", "a.dm"]);
        run_git(dir.path(), &["commit", "-m", "initial"]);

        let db_path = dir.path().join("idx.sqlite");
        build_index(dir.path(), None, &db_path).unwrap();
        assert!(
            !is_index_stale(&db_path, dir.path(), &dme).unwrap(),
            "index built at current HEAD must be fresh"
        );

        fs::write(dir.path().join("a.dm"), "/datum/foo\n/datum/bar\n").unwrap();
        run_git(dir.path(), &["add", "a.dm"]);
        run_git(dir.path(), &["commit", "-m", "add bar"]);

        assert!(
            is_index_stale(&db_path, dir.path(), &dme).unwrap(),
            "advancing git HEAD must mark index stale"
        );
    }

    #[test]
    fn schema_indexes_support_file_lookup() {
        let dir = temp_dir();
        fs::write(dir.path().join("a.dm"), "/datum/foo\n/datum/bar\n").unwrap();
        fs::write(dir.path().join("a.dme"), "#include \"a.dm\"\n").unwrap();
        let db_path = dir.path().join("idx.sqlite");
        build_index(dir.path(), None, &db_path).unwrap();

        let conn = open_readonly(&db_path).unwrap();
        let plan: String = conn
            .query_row(
                "EXPLAIN QUERY PLAN SELECT path, line FROM types WHERE file_id = 1 ORDER BY line, path",
                [],
                |r| r.get(3),
            )
            .unwrap();
        assert!(
            plan.contains("USING INDEX idx_types_file"),
            "query plan did not use idx_types_file: {plan}"
        );
    }

    #[test]
    fn index_build_lock_blocks_until_dropped() {
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = temp_dir();
        let db_path = dir.path().join("idx.sqlite");
        let lock = IndexBuildLock::acquire(&db_path, |_| panic!("first lock must not wait"))
            .expect("first lock succeeds");
        assert!(lock_path_for(&db_path).exists());

        let (waiting_tx, waiting_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let db_path_thread = db_path.clone();

        let handle = std::thread::spawn(move || {
            let _lock2 = IndexBuildLock::acquire(&db_path_thread, |_| {
                waiting_tx.send(()).unwrap();
            })
            .expect("second lock succeeds after first drops");
            done_tx.send(()).unwrap();
        });

        waiting_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("second thread should block and call on_wait");
        assert!(
            done_rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "second thread must not acquire lock while first is held"
        );

        drop(lock);
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("second thread should acquire lock after drop");
        handle.join().unwrap();
        assert!(
            lock_path_for(&db_path).exists(),
            "lock file must not be unlinked on drop"
        );
    }

    #[test]
    fn try_remove_companion_lock_removes_unlocked_and_skips_locked() {
        let dir = temp_dir();
        let db_path = dir.path().join("repo.sqlite");
        let lock_path = lock_path_for(&db_path);

        let lock = IndexBuildLock::acquire(&db_path, |_| {}).unwrap();
        assert!(lock_path.exists());

        try_remove_companion_lock(&db_path);
        assert!(
            lock_path.exists(),
            "locked companion file must not be removed"
        );

        drop(lock);
        try_remove_companion_lock(&db_path);
        assert!(
            !lock_path.exists(),
            "unlocked companion file should be removed"
        );
    }

    #[test]
    fn remove_stray_lock_files_cleans_only_unlocked_sqlite_locks() {
        let dir = temp_dir();
        let stray_db = dir.path().join("stray.sqlite");
        let stray_lock = lock_path_for(&stray_db);
        fs::write(&stray_lock, "").unwrap();

        let busy_db = dir.path().join("busy.sqlite");
        let busy_lock_guard = IndexBuildLock::acquire(&busy_db, |_| {}).unwrap();
        let busy_lock = lock_path_for(&busy_db);

        let unrelated = dir.path().join("notes.lock");
        fs::write(&unrelated, "").unwrap();

        remove_stray_lock_files(dir.path());

        assert!(
            !stray_lock.exists(),
            "stray unlocked lock should be removed"
        );
        assert!(busy_lock.exists(), "busy lock must be kept");
        assert!(unrelated.exists(), "unrelated lock file must be kept");

        drop(busy_lock_guard);
    }
}
