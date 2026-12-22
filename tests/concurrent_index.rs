use std::fs;
use std::process::Command;
use std::sync::{Arc, Barrier};

#[test]
fn concurrent_cli_invocations_build_index_only_once() {
    let dir = tempfile::tempdir().expect("create temp dir");
    fs::write(
        dir.path().join("a.dm"),
        "/datum/alpha\n/datum/beta\n/datum/gamma\n",
    )
    .unwrap();
    fs::write(dir.path().join("a.dme"), "#include \"a.dm\"\n").unwrap();
    let db_path = dir.path().join("idx.sqlite");

    let bin = env!("CARGO_BIN_EXE_dm-index");
    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();

    for query in ["alpha", "beta"] {
        let root = dir.path().to_path_buf();
        let db = db_path.clone();
        let b = Arc::clone(&barrier);
        let q = query.to_owned();
        handles.push(std::thread::spawn(move || {
            b.wait();
            Command::new(bin)
                .args(["--root"])
                .arg(&root)
                .args(["--db"])
                .arg(&db)
                .args(["find", &q])
                .output()
                .expect("spawn dm-index")
        }));
    }

    let mut build_starts = 0usize;
    for (handle, expected) in handles.into_iter().zip(["alpha", "beta"]) {
        let output = handle.join().unwrap();
        assert!(
            output.status.success(),
            "dm-index failed: stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains(expected),
            "expected stdout to contain {expected:?}, got: {stdout}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("building index at") {
            build_starts += 1;
        }
    }

    assert_eq!(
        build_starts, 1,
        "expected exactly one process to build the index"
    );
}
