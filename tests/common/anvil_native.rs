use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

pub const ANVIL: &str = env!("CARGO_BIN_EXE_anvil");

pub fn run(dir: &Path, exe: &str, args: &[&str]) -> Output {
    Command::new(exe)
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("{exe} {args:?}: {e}"))
}

pub fn success(dir: &Path, exe: &str, args: &[&str]) {
    let out = run(dir, exe, args);
    assert!(
        out.status.success(),
        "{exe} {args:?}\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

pub fn check(src: &str, expected: &str) -> (TempDir, Value) {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("input.anv"), src).unwrap();
    let out = run(dir.path(), ANVIL, &["check", "--json", "input.anv"]);
    let json: Value =
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{src}\n{e}\n{out:?}"));
    assert_eq!(json["status"], expected, "{src}\n{json}");
    assert_eq!(out.status.code(), Some(i32::from(expected != "VERIFIED")));
    (dir, json)
}

pub fn native(dir: &Path, rust: &str, llvm: &str, wide: bool) {
    for mode in ["rust", "llvm"] {
        let mut args = vec!["build", "input.anv", "-t", mode, "-o", "unit"];
        if wide {
            args.push("--wide-integers");
        }
        success(dir, ANVIL, &args);
    }
    fs::write(dir.join("run.rs"),format!("mod api {{ include!(\"unit.rs\"); pub fn test() {{ {rust} }} }} fn main() {{ api::test(); }}")).unwrap();
    success(dir, "rustc", &["--edition=2024", "run.rs", "-o", "run_rs"]);
    success(dir, "./run_rs", &[]);
    let mut ir = fs::read_to_string(dir.join("unit.ll")).unwrap();
    ir.push_str(llvm);
    fs::write(dir.join("run.ll"), ir).unwrap();
    success(dir, "clang", &["run.ll", "-o", "run_ll"]);
    success(dir, "./run_ll", &[]);
}
