use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension};

pub const SCHEMA_VERSION: &str = "1";

pub fn default_db_path(root: &Path) -> PathBuf {
    root.join(".dm-index.sqlite")
}

pub fn normalize_rel_path(path: &str) -> String {
    let mut s = path.replace('\\', "/");
    while let Some(stripped) = s.strip_prefix("./") {
        s = stripped.to_owned();
    }
    s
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
    let cur_root = fs::canonicalize(root)
        .unwrap_or_else(|_| root.to_path_buf())
        .to_string_lossy()
        .into_owned();
    let recorded_root = get_meta(&conn, "root_dir")?;
    if recorded_root.as_deref() != Some(cur_root.as_str()) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indexer::build_index;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("dm_index_db_test_{name}_{nanos}_{seq}"));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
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
        let dir = TempDir::new("ro_missing");
        let missing = dir.0.join("does_not_exist.sqlite");
        assert!(open_readonly(&missing).is_err());
        assert!(!missing.exists(), "open_readonly must not create missing file");

        fs::write(dir.0.join("a.dm"), "/datum/foo\n").unwrap();
        fs::write(dir.0.join("a.dme"), "#include \"a.dm\"\n").unwrap();
        let db_path = dir.0.join("existing.sqlite");
        build_index(&dir.0, None, &db_path).unwrap();
        let ro = open_readonly(&db_path).unwrap();
        assert!(
            ro.execute("CREATE TABLE ro_check (x INT)", []).is_err(),
            "open_readonly connection must reject writes"
        );
    }

    #[test]
    fn is_index_stale_detects_missing_db_and_root_switch() {
        let root_a = TempDir::new("root_a");
        let root_b = TempDir::new("root_b");
        fs::write(root_a.0.join("a.dm"), "/datum/foo\n").unwrap();
        let dme_a = root_a.0.join("a.dme");
        fs::write(&dme_a, "#include \"a.dm\"\n").unwrap();

        let db_path = root_a.0.join("idx.sqlite");
        assert!(
            is_index_stale(&db_path, &root_a.0, &dme_a).unwrap(),
            "missing db must be stale"
        );

        build_index(&root_a.0, None, &db_path).unwrap();

        assert!(
            !is_index_stale(&db_path, &root_a.0, &dme_a).unwrap(),
            "same --root must be fresh"
        );
        assert!(
            is_index_stale(&db_path, &root_b.0, &dme_a).unwrap(),
            "switching --root must mark index stale"
        );
    }

    #[test]
    fn is_index_stale_detects_git_head_change() {
        let dir = TempDir::new("git_head");
        fs::write(dir.0.join("a.dm"), "/datum/foo\n").unwrap();
        let dme = dir.0.join("a.dme");
        fs::write(&dme, "#include \"a.dm\"\n").unwrap();

        run_git(&dir.0, &["init"]);
        run_git(&dir.0, &["config", "user.email", "test@example.com"]);
        run_git(&dir.0, &["config", "user.name", "Test"]);
        run_git(&dir.0, &["add", "a.dme", "a.dm"]);
        run_git(&dir.0, &["commit", "-m", "initial"]);

        let db_path = dir.0.join("idx.sqlite");
        build_index(&dir.0, None, &db_path).unwrap();
        assert!(
            !is_index_stale(&db_path, &dir.0, &dme).unwrap(),
            "index built at current HEAD must be fresh"
        );

        fs::write(dir.0.join("a.dm"), "/datum/foo\n/datum/bar\n").unwrap();
        run_git(&dir.0, &["add", "a.dm"]);
        run_git(&dir.0, &["commit", "-m", "add bar"]);

        assert!(
            is_index_stale(&db_path, &dir.0, &dme).unwrap(),
            "advancing git HEAD must mark index stale"
        );
    }

    #[test]
    fn schema_indexes_support_file_lookup() {
        let dir = TempDir::new("schema_idx");
        fs::write(dir.0.join("a.dm"), "/datum/foo\n/datum/bar\n").unwrap();
        fs::write(dir.0.join("a.dme"), "#include \"a.dm\"\n").unwrap();
        let db_path = dir.0.join("idx.sqlite");
        build_index(&dir.0, None, &db_path).unwrap();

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
}
