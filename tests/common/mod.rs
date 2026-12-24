use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

pub struct TempRepo(tempfile::TempDir);

impl TempRepo {
    pub fn new(name: &str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix(&format!("dm_index_it_{name}_"))
            .tempdir()
            .expect("create temp repo");
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        self.0.path()
    }

    #[allow(dead_code)]
    pub fn db_path(&self) -> PathBuf {
        self.0.path().join(".dm-index.sqlite")
    }

    pub fn write_file(&self, rel: &str, content: &str) {
        let full = self.0.path().join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(full, content).unwrap();
    }

    pub fn write_dme(&self, name: &str, includes: &[&str]) {
        let mut content = String::new();
        for rel in includes {
            content.push_str(&format!("#include \"{}\"\n", rel.replace('/', "\\")));
        }
        self.write_file(name, &content);
    }

    pub fn run_git(&self, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(self.0.path())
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
}

#[allow(dead_code)]
pub fn dm_index_cmd(root: &Path, db: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_dm-index"));
    cmd.arg("--root").arg(root).arg("--db").arg(db);
    cmd
}

pub fn run_cmd(cmd: &mut Command) -> Output {
    cmd.output().expect("failed to execute dm-index binary")
}

pub fn run_ok(cmd: &mut Command) -> String {
    let output = run_cmd(cmd);
    assert!(
        output.status.success(),
        "dm-index failed ({:?}):\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("stdout must be UTF-8")
}

pub fn run_json(cmd: &mut Command) -> Value {
    let out = run_ok(cmd);
    assert!(
        out.ends_with('\n'),
        "JSON output missing trailing newline: {out:?}"
    );
    serde_json::from_str(&out).unwrap_or_else(|e| panic!("invalid JSON ({e}):\n{out}"))
}
