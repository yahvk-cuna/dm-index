mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use common::{TempRepo, run_json};
use indoc::indoc;

fn dm_index_with_xdg(cache_dir: &Path, root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_dm-index"));
    cmd.env("XDG_CACHE_HOME", cache_dir)
        .env_remove("DM_INDEX_ROOT")
        .env_remove("DM_INDEX_DB")
        .arg("--root")
        .arg(root);
    cmd
}

fn set_mtime_secs(path: &Path, secs: u64) {
    let file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
        .unwrap();
}

fn init_git_repo(repo: &TempRepo) {
    repo.run_git(&["init", "-b", "main"]);
    repo.run_git(&["config", "user.email", "test@example.com"]);
    repo.run_git(&["config", "user.name", "Test"]);
}

#[test]
fn default_xdg_cache_shared_across_paths_and_env_vars() {
    let repo = TempRepo::new("xdg_env");
    let cache = tempfile::Builder::new()
        .prefix("dm_index_xdg_")
        .tempdir()
        .expect("create xdg cache dir");
    let code = "code/reagent.dm";
    repo.write_file(
        code,
        indoc! {r#"
            /datum/reagent/env_test
                var/ph = 7.4
        "#},
    );
    repo.write_dme("env_test.dme", &[code]);

    // 1. Default --db writes under $XDG_CACHE_HOME/dm-index/ without touching repo root.
    let mut cmd_abs = Command::new(env!("CARGO_BIN_EXE_dm-index"));
    cmd_abs
        .env("XDG_CACHE_HOME", cache.path())
        .env_remove("DM_INDEX_ROOT")
        .env_remove("DM_INDEX_DB")
        .args(["--root"])
        .arg(repo.path())
        .args(["--json", "index"]);
    let idx_abs = run_json(&mut cmd_abs);
    let db_from_abs = PathBuf::from(idx_abs["db"].as_str().expect("db path"));
    assert!(
        db_from_abs.starts_with(cache.path().join("dm-index")),
        "expected db under XDG_CACHE_HOME/dm-index, got {}",
        db_from_abs.display()
    );
    assert!(db_from_abs.exists());
    assert!(
        !repo.path().join(".dm-index.sqlite").exists(),
        "repo root should stay clean"
    );

    // 2. Running from inside repo with `--root .` hits the exact same shared cache file.
    let mut cmd_rel = Command::new(env!("CARGO_BIN_EXE_dm-index"));
    cmd_rel
        .current_dir(repo.path())
        .env("XDG_CACHE_HOME", cache.path())
        .env_remove("DM_INDEX_ROOT")
        .env_remove("DM_INDEX_DB")
        .args(["--json", "status"]);
    let status_rel = run_json(&mut cmd_rel);
    assert_eq!(
        PathBuf::from(status_rel["db"].as_str().expect("status db")),
        db_from_abs
    );
    assert_eq!(status_rel["stale"], false);

    // 3. DM_INDEX_ROOT and DM_INDEX_DB work without passing CLI flags.
    let custom_db = cache.path().join("custom-env.sqlite");
    let mut cmd_env = Command::new(env!("CARGO_BIN_EXE_dm-index"));
    cmd_env
        .env("XDG_CACHE_HOME", cache.path())
        .env("DM_INDEX_ROOT", repo.path())
        .env("DM_INDEX_DB", &custom_db)
        .args(["--json", "type", "env_test"]);
    let env_type = run_json(&mut cmd_env);
    assert_eq!(env_type["items"][0]["path"], "/datum/reagent/env_test");
    assert!(custom_db.exists(), "DM_INDEX_DB should be created and used");

    // 4. Explicit --db flag overrides DM_INDEX_DB.
    let cli_db = cache.path().join("cli-override.sqlite");
    let mut cmd_override = Command::new(env!("CARGO_BIN_EXE_dm-index"));
    cmd_override
        .env("DM_INDEX_ROOT", repo.path())
        .env("DM_INDEX_DB", &custom_db)
        .arg("--db")
        .arg(&cli_db)
        .args(["--json", "index"]);
    let override_res = run_json(&mut cmd_override);
    assert_eq!(
        PathBuf::from(override_res["db"].as_str().expect("override db")),
        cli_db
    );
    assert!(cli_db.exists());
}

#[test]
fn cache_ls_prune_and_clear_lifecycle() {
    let cache = tempfile::Builder::new()
        .prefix("dm_index_cache_cmd_")
        .tempdir()
        .expect("create xdg cache dir");
    let cache_root = cache.path().join("dm-index");

    // Create two repos: live_repo stays, orphan_repo will be deleted.
    let live_repo = TempRepo::new("cache_live");
    live_repo.write_file("a.dm", "/datum/live_item\n");
    live_repo.write_dme("live.dme", &["a.dm"]);

    let orphan_repo = TempRepo::new("cache_orphan");
    orphan_repo.write_file("b.dm", "/datum/orphan_item\n");
    orphan_repo.write_dme("orphan.dme", &["b.dm"]);

    let run_with_cache = |args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_dm-index"));
        cmd.env("XDG_CACHE_HOME", cache.path())
            .env_remove("DM_INDEX_ROOT")
            .env_remove("DM_INDEX_DB")
            .args(args);
        cmd
    };

    let live_idx = run_json(&mut run_with_cache(&[
        "--root",
        live_repo.path().to_str().unwrap(),
        "--json",
        "index",
    ]));
    let live_db = PathBuf::from(live_idx["db"].as_str().unwrap());

    let orphan_idx = run_json(&mut run_with_cache(&[
        "--root",
        orphan_repo.path().to_str().unwrap(),
        "--json",
        "index",
    ]));
    let orphan_db = PathBuf::from(orphan_idx["db"].as_str().unwrap());
    drop(orphan_repo);

    // Plant a corrupt sqlite, a stale-schema sqlite, a fresh temp file, and an unrelated file.
    let corrupt_db = cache_root.join("corrupt-0000000000000000.sqlite");
    fs::write(&corrupt_db, b"not a valid sqlite file").unwrap();

    let stale_db = cache_root.join("stale-0000000000000000.sqlite");
    fs::copy(&live_db, &stale_db).unwrap();
    {
        let conn = rusqlite::Connection::open(&stale_db).unwrap();
        conn.execute(
            "UPDATE meta SET value = '0' WHERE key = 'schema_version'",
            [],
        )
        .unwrap();
    }

    let fresh_tmp = cache_root.join(".dm-index-active.sqlite.tmp");
    fs::write(&fresh_tmp, b"in-progress").unwrap();

    let unrelated = cache_root.join("notes.txt");
    fs::write(&unrelated, b"keep me").unwrap();

    // 1. `cache ls --json` classifies all managed entries and ignores unrelated files.
    let ls = run_json(&mut run_with_cache(&["--json", "cache", "ls"]));
    assert_eq!(ls["total_files"], 5, "{ls}");
    let entries = ls["entries"].as_array().unwrap();
    let status_of = |p: &Path| {
        entries
            .iter()
            .find(|e| e["path"] == p.to_str().unwrap())
            .and_then(|e| e["status"].as_str())
            .unwrap_or("missing")
    };
    assert_eq!(status_of(&live_db), "ok");
    assert_eq!(status_of(&orphan_db), "orphan");
    assert_eq!(status_of(&corrupt_db), "corrupt");
    assert_eq!(status_of(&stale_db), "stale-schema");
    assert_eq!(status_of(&fresh_tmp), "temp");

    // 2. `cache prune --dry-run` reports orphan/corrupt/stale-schema without deleting.
    let dry = run_json(&mut run_with_cache(&[
        "--json",
        "cache",
        "prune",
        "--dry-run",
    ]));
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["removed_files"], 3, "{dry}");
    assert!(orphan_db.exists() && corrupt_db.exists() && stale_db.exists());

    // 3. `cache prune` deletes orphan/corrupt/stale-schema, keeps live_db, fresh_tmp, and unrelated.
    let pruned = run_json(&mut run_with_cache(&["--json", "cache", "prune"]));
    assert_eq!(pruned["dry_run"], false);
    assert_eq!(pruned["removed_files"], 3, "{pruned}");
    assert!(!orphan_db.exists() && !corrupt_db.exists() && !stale_db.exists());
    assert!(live_db.exists());
    assert!(fresh_tmp.exists(), "fresh temp file must not be pruned");
    assert!(unrelated.exists(), "unrelated file must never be touched");

    // 4. `cache prune --older-than 0` removes live_db.
    let aged = run_json(&mut run_with_cache(&[
        "--json",
        "cache",
        "prune",
        "--older-than",
        "0",
    ]));
    assert_eq!(aged["removed_files"], 1, "{aged}");
    assert!(!live_db.exists());
    assert!(fresh_tmp.exists());

    // 5. `cache clear` removes remaining managed files (including fresh_tmp) but keeps unrelated.
    let cleared = run_json(&mut run_with_cache(&["--json", "cache", "clear"]));
    assert_eq!(cleared["removed_files"], 1, "{cleared}");
    assert!(!fresh_tmp.exists());
    assert!(unrelated.exists());
}

#[test]
fn git_branch_cache_reuse_and_lru_eviction() {
    let repo = TempRepo::new("branch_lru");
    let cache = tempfile::Builder::new()
        .prefix("dm_index_branch_lru_")
        .tempdir()
        .expect("create xdg cache dir");
    init_git_repo(&repo);

    repo.write_dme("app.dme", &["code/main.dm"]);
    repo.write_file("code/main.dm", "/datum/branch_main\n");
    repo.run_git(&["add", "."]);
    repo.run_git(&["commit", "-m", "main"]);

    let idx_main = run_json(dm_index_with_xdg(cache.path(), repo.path()).args(["--json", "index"]));
    let db_main = PathBuf::from(idx_main["db"].as_str().unwrap());
    assert_eq!(idx_main["rebuilt"], true);
    let head_main = idx_main["current_head"].as_str().unwrap().to_owned();
    assert!(
        db_main
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with(&format!("-{}.sqlite", &head_main[..12])),
        "git default cache filename should include 12-char HEAD prefix: {}",
        db_main.display()
    );

    // Branch b1
    repo.run_git(&["checkout", "-b", "b1"]);
    repo.write_file("code/main.dm", "/datum/branch_b1\n");
    repo.run_git(&["add", "."]);
    repo.run_git(&["commit", "-m", "b1"]);
    let idx_b1 = run_json(dm_index_with_xdg(cache.path(), repo.path()).args(["--json", "index"]));
    let db_b1 = PathBuf::from(idx_b1["db"].as_str().unwrap());
    assert_eq!(idx_b1["rebuilt"], true);
    assert_ne!(db_b1, db_main);

    // Branch b2
    repo.run_git(&["checkout", "-b", "b2"]);
    repo.write_file("code/main.dm", "/datum/branch_b2\n");
    repo.run_git(&["add", "."]);
    repo.run_git(&["commit", "-m", "b2"]);
    let idx_b2 = run_json(dm_index_with_xdg(cache.path(), repo.path()).args(["--json", "index"]));
    let db_b2 = PathBuf::from(idx_b2["db"].as_str().unwrap());
    assert_eq!(idx_b2["rebuilt"], true);
    assert_ne!(db_b2, db_main);
    assert_ne!(db_b2, db_b1);

    // Simulate access order: b1 (oldest) < main (middle) < b2 (newest).
    set_mtime_secs(&db_b1, 1_700_000_100);
    set_mtime_secs(&db_main, 1_700_000_200);
    set_mtime_secs(&db_b2, 1_700_000_300);

    // Switching back to b1 must reuse db_b1 without rebuilding AND refresh its LRU timestamp.
    repo.run_git(&["checkout", "b1"]);
    let b1_type = run_json(dm_index_with_xdg(cache.path(), repo.path()).args([
        "--no-auto-index",
        "--json",
        "type",
        "branch_b1",
    ]));
    assert_eq!(b1_type["items"][0]["path"], "/datum/branch_b1");
    let b1_status =
        run_json(dm_index_with_xdg(cache.path(), repo.path()).args(["--json", "status"]));
    assert_eq!(b1_status["db"], db_b1.to_str().unwrap());
    assert_eq!(b1_status["stale"], false);

    // Create and index branch b3 -> total 4 commits, default limit is 3.
    // Because b1 was just queried, main is now the least recently accessed and must be evicted.
    repo.run_git(&["checkout", "-b", "b3"]);
    repo.write_file("code/main.dm", "/datum/branch_b3\n");
    repo.run_git(&["add", "."]);
    repo.run_git(&["commit", "-m", "b3"]);
    let idx_b3 = run_json(dm_index_with_xdg(cache.path(), repo.path()).args(["--json", "index"]));
    let db_b3 = PathBuf::from(idx_b3["db"].as_str().unwrap());
    assert_eq!(idx_b3["rebuilt"], true);

    assert!(db_b3.exists(), "newly built b3 cache must exist");
    assert!(db_b1.exists(), "re-accessed b1 cache must be kept by LRU");
    assert!(db_b2.exists(), "newer b2 cache must be kept");
    assert!(
        !db_main.exists(),
        "least-recently-accessed main cache must be evicted"
    );

    // Switching back to b1 still works immediately with --no-auto-index.
    repo.run_git(&["checkout", "b1"]);
    let b1_again = run_json(dm_index_with_xdg(cache.path(), repo.path()).args([
        "--no-auto-index",
        "--json",
        "type",
        "branch_b1",
    ]));
    assert_eq!(b1_again["items"][0]["path"], "/datum/branch_b1");
}

#[test]
fn non_git_repo_default_cache_works() {
    let repo = TempRepo::new("non_git_cache");
    let cache = tempfile::Builder::new()
        .prefix("dm_index_non_git_")
        .tempdir()
        .expect("create xdg cache dir");

    repo.write_dme("plain.dme", &["code/item.dm"]);
    repo.write_file("code/item.dm", "/datum/plain_v1\n");

    let idx1 = run_json(dm_index_with_xdg(cache.path(), repo.path()).args(["--json", "index"]));
    let db1 = PathBuf::from(idx1["db"].as_str().unwrap());
    assert_eq!(idx1["rebuilt"], true);
    assert_eq!(idx1["current_head"], "");

    // Non-git filename must NOT have a trailing -<commit12> suffix.
    let stem = db1.file_stem().unwrap().to_string_lossy();
    let suffix = stem.rsplit('-').next().unwrap();
    assert_eq!(
        suffix.len(),
        16,
        "non-git cache should use <repo>-<hash16>.sqlite without commit suffix: {}",
        db1.display()
    );

    let q1 = run_json(dm_index_with_xdg(cache.path(), repo.path()).args([
        "--no-auto-index",
        "--json",
        "type",
        "plain_v1",
    ]));
    assert_eq!(q1["items"][0]["path"], "/datum/plain_v1");

    // Bumping .dme mtime triggers in-place refresh on the same cache file.
    repo.write_file("code/item.dm", "/datum/plain_v2\n");
    let dme_path = repo.path().join("plain.dme");
    let old_mtime = fs::metadata(&dme_path).unwrap().modified().unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&dme_path)
        .unwrap()
        .set_modified(old_mtime + std::time::Duration::from_secs(5))
        .unwrap();

    let q2 =
        run_json(dm_index_with_xdg(cache.path(), repo.path()).args(["--json", "type", "plain_v2"]));
    assert_eq!(q2["items"][0]["path"], "/datum/plain_v2");
    let status2 = run_json(dm_index_with_xdg(cache.path(), repo.path()).args(["--json", "status"]));
    assert_eq!(status2["db"], db1.to_str().unwrap());
    assert_eq!(status2["stale"], false);
}

#[test]
fn multi_branch_multi_dme_cache_isolation_and_eviction() {
    let repo = TempRepo::new("multi_branch_dme");
    let cache = tempfile::Builder::new()
        .prefix("dm_index_multi_dme_")
        .tempdir()
        .expect("create xdg cache dir");
    init_git_repo(&repo);

    repo.write_dme("alpha.dme", &["code/alpha.dm"]);
    repo.write_dme("beta.dme", &["code/beta.dm"]);
    repo.write_file("code/alpha.dm", "/datum/alpha_b1\n");
    repo.write_file("code/beta.dm", "/datum/beta_b1\n");
    repo.run_git(&["add", "."]);
    repo.run_git(&["commit", "-m", "b1"]);

    let idx_a1 = run_json(dm_index_with_xdg(cache.path(), repo.path()).args([
        "--dme",
        "alpha.dme",
        "--json",
        "index",
    ]));
    let db_a1 = PathBuf::from(idx_a1["db"].as_str().unwrap());
    let idx_b1 = run_json(
        dm_index_with_xdg(cache.path(), repo.path()).args(["--dme", "beta.dme", "--json", "index"]),
    );
    let db_b1 = PathBuf::from(idx_b1["db"].as_str().unwrap());
    assert_ne!(db_a1, db_b1);

    // Branch b2: index both alpha.dme and beta.dme.
    repo.run_git(&["checkout", "-b", "b2"]);
    repo.write_file("code/alpha.dm", "/datum/alpha_b2\n");
    repo.write_file("code/beta.dm", "/datum/beta_b2\n");
    repo.run_git(&["add", "."]);
    repo.run_git(&["commit", "-m", "b2"]);

    let idx_a2 = run_json(dm_index_with_xdg(cache.path(), repo.path()).args([
        "--dme",
        "alpha.dme",
        "--json",
        "index",
    ]));
    let db_a2 = PathBuf::from(idx_a2["db"].as_str().unwrap());
    let idx_b2 = run_json(
        dm_index_with_xdg(cache.path(), repo.path()).args(["--dme", "beta.dme", "--json", "index"]),
    );
    let db_b2 = PathBuf::from(idx_b2["db"].as_str().unwrap());

    // Branch b3 & b4: index only alpha.dme to trigger LRU eviction on alpha.dme (limit = 3).
    repo.run_git(&["checkout", "-b", "b3"]);
    repo.write_file("code/alpha.dm", "/datum/alpha_b3\n");
    repo.run_git(&["add", "."]);
    repo.run_git(&["commit", "-m", "b3"]);
    let idx_a3 = run_json(dm_index_with_xdg(cache.path(), repo.path()).args([
        "--dme",
        "alpha.dme",
        "--json",
        "index",
    ]));
    let db_a3 = PathBuf::from(idx_a3["db"].as_str().unwrap());

    // Ensure deterministic LRU order for alpha caches: a1 < a2 < a3.
    set_mtime_secs(&db_a1, 1_700_001_100);
    set_mtime_secs(&db_a2, 1_700_001_200);
    set_mtime_secs(&db_a3, 1_700_001_300);

    repo.run_git(&["checkout", "-b", "b4"]);
    repo.write_file("code/alpha.dm", "/datum/alpha_b4\n");
    repo.run_git(&["add", "."]);
    repo.run_git(&["commit", "-m", "b4"]);
    let idx_a4 = run_json(dm_index_with_xdg(cache.path(), repo.path()).args([
        "--dme",
        "alpha.dme",
        "--json",
        "index",
    ]));
    let db_a4 = PathBuf::from(idx_a4["db"].as_str().unwrap());

    // alpha.dme keeps its 3 most recent commits (a2, a3, a4) and evicts a1.
    assert!(!db_a1.exists(), "oldest alpha.dme cache must be evicted");
    assert!(db_a2.exists() && db_a3.exists() && db_a4.exists());

    // beta.dme caches must be completely isolated and untouched by alpha.dme eviction.
    assert!(db_b1.exists() && db_b2.exists());

    // Switching back to main (b1) reuses beta.dme's cache immediately with --no-auto-index.
    repo.run_git(&["checkout", "main"]);
    let beta_q = run_json(dm_index_with_xdg(cache.path(), repo.path()).args([
        "--dme",
        "beta.dme",
        "--no-auto-index",
        "--json",
        "type",
        "beta_b1",
    ]));
    assert_eq!(beta_q["items"][0]["path"], "/datum/beta_b1");
}
