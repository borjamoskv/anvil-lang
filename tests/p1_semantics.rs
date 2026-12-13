use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ANVIL: &str = env!("CARGO_BIN_EXE_anvil");

fn run(dir: &Path, exe: &str, args: &[&str]) -> Output {
    Command::new(exe)
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("{exe} {args:?}: {e}"))
}

fn success(dir: &Path, exe: &str, args: &[&str]) {
    let out = run(dir, exe, args);
    assert!(
        out.status.success(),
        "{exe} {args:?}\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn check(src: &str, expected: &str) -> (TempDir, Value) {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("input.anv"), src).unwrap();
    let out = run(dir.path(), ANVIL, &["check", "--json", "input.anv"]);
    let json: Value =
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{src}\n{e}\n{out:?}"));
    assert_eq!(json["status"], expected, "{src}\n{json}");
    assert_eq!(out.status.code(), Some(i32::from(expected != "VERIFIED")));
    (dir, json)
}

fn blocked(dir: &Path, diagnostic: &str) {
    for (target, ext) in [("rust", "rs"), ("llvm", "ll")] {
        let out = run(
            dir,
            ANVIL,
            &["build", "input.anv", "-t", target, "-o", "unit"],
        );
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(diagnostic),
            "{out:?}"
        );
        assert!(!dir.join(format!("unit.{ext}")).exists());
        assert!(!dir.join("unit.cortex_manifest.json").exists());
    }
}

#[test]
fn arity_and_argument_types_are_checked_before_emission() {
    check(
        "fn id(x:u64, x:u64)->u64 where { result' == x } {x}",
        "TYPE_ERROR",
    );
    check(
        "contract C {state x:u64; state x:u64; fn f()->u64 where {result' == x} {x}}",
        "TYPE_ERROR",
    );
    check(
        "fn id(x:u64)->u64 where {result' == x} {x} fn value()->u64 where {result' == 3} {id(1+2)}",
        "VERIFIED",
    );
    for (args, message) in [
        ("x, x", "expects 1"),
        ("", "expects 1"),
        ("true", "expects u64"),
    ] {
        let (dir, report) = check(
            &format!(
                "fn caller(x:u64)->u64 where {{ x' == x }} {{ return id({args}); }} fn id(x:u64)->u64 where {{result' == x}} {{x}}"
            ),
            "TYPE_ERROR",
        );
        assert!(
            report["errors"][0]["message"]
                .as_str()
                .unwrap()
                .contains(message)
        );
        blocked(dir.path(), "Type checking failed");
    }
}

#[test]
fn method_receiver_survives_parsing_and_invalid_method_is_diagnosed() {
    let (dir, report) = check(
        "fn apply(x:u64)->u64 where { x' == x } { return x.value(); }",
        "TYPE_ERROR",
    );
    let ast = run(dir.path(), ANVIL, &["ast", "input.anv"]);
    let ast: Value = serde_json::from_slice(&ast.stdout).unwrap();
    let method = &ast["items"][0]["Function"]["body"]["stmts"][0]["Return"]["MethodCall"];
    assert_eq!(method["object"]["Ident"], "x");
    assert_eq!(method["method"], "value");
    let msg = report["errors"][0]["message"].as_str().unwrap();
    assert!(msg.contains("value") && msg.contains("u64"));
    blocked(dir.path(), "Type checking failed");
}

#[test]
fn only_value_tails_can_satisfy_the_return_contract() {
    check("fn tail(x:u64)->u64 where {result' == x} { x }", "VERIFIED");
    check(
        "fn tail(x:u64)->u64 where {result' == x} { if x == 0 {0} else {x} }",
        "VERIFIED",
    );
    check(
        "fn tail(x:u64)->u64 where {result' == x} { x + 1 }",
        "REJECTED",
    );
    check("fn tail(x:u64)->u64 where {x' == x} { true }", "TYPE_ERROR");
    for body in ["x;", "return;"] {
        let (dir, report) = check(
            &format!("fn tail(x:u64)->u64 where {{x' == x}} {{ {body} }}"),
            "REJECTED",
        );
        assert!(
            report["results"][0]["counterexample"]
                .as_str()
                .unwrap()
                .contains("Missing value")
        );
        blocked(dir.path(), "verification failed");
    }
}

#[test]
fn a_local_call_must_prove_its_callee_precondition_on_the_active_path() {
    let callee = "fn double(n:u64)->u64 where {n==2, result'==4} { n+n }";
    check(
        &format!(
            "{callee} fn good(x:u64)->u64 where {{result'==4}} {{ if x==2 {{return double(x);}} return 4; }}"
        ),
        "VERIFIED",
    );
    let (_, report) = check(
        &format!("{callee} fn bad(x:u64)->u64 where {{x==3, result'==6}} {{ double(x) }}"),
        "REJECTED",
    );
    assert!(
        !report["results"][1]["counterexample"]
            .as_str()
            .unwrap()
            .contains("Missing value")
    );
    assert!(
        report["results"][1]["counterexample"]
            .as_str()
            .unwrap()
            .contains("precondition")
    );
    check(
        &format!("{callee} fn wrong(x:u64)->u64 where {{x==2, result'==5}} {{ double(x) }}"),
        "REJECTED",
    );
}

#[test]
fn recursive_calls_and_invalid_constants_have_explicit_diagnostics() {
    let (_, report) = check(
        "fn recurse(x:u64)->u64 where {x' == x} {recurse(x)}",
        "REJECTED",
    );
    assert!(
        report["results"][0]["counterexample"]
            .as_str()
            .unwrap()
            .contains("Recursive")
    );
    for def in [
        "const A:u64=B; const B:u64=A;",
        "const A:u64=UNSET;",
        "const A:u64=10/0;",
        "const A:u8=256;",
    ] {
        let (_, report) = check(
            &format!("{def} fn f()->u64 where {{result'==1}} {{ A }}"),
            "TYPE_ERROR",
        );
        assert!(
            report["errors"][0]["message"]
                .as_str()
                .unwrap()
                .contains("A")
        );
    }
}

#[test]
fn proof_only_symbols_cannot_be_linked_as_executable_code() {
    let (dir, _) = check(
        "fn symbolic(x:u64)->u64 where {x' == x} { opaque(x) }",
        "VERIFIED",
    );
    blocked(dir.path(), "symbolic only");
}

#[test]
fn ambiguous_native_names_do_not_emit_partial_contracts() {
    let (dir, _) = check(
        "fn Counter_read(x:u64)->u64 where {result'==x} {x} contract Counter { state value:u64; fn read()->u64 where {result'==value} {value} }",
        "VERIFIED",
    );
    blocked(dir.path(), "Duplicate native symbol");
}

#[test]
fn both_backends_execute_scoped_calls_constants_and_persistent_contract_state() {
    let src = r#"
fn caller(x:u64)->u64 where {x==2, result'==7} {
    let y = double(x);
    return id(y) + SIZE;
}
fn double(x:u64)->u64 where {x==2, result'==4} {x+x}
fn id(y:u64)->u64 where {result'==y} {y}
const SIZE:u64=BASE+1;
const BASE:u64=2;
fn narrow(x:i32)->i32 where {x == -6, result' == -2} {third(x)}
fn third(x:i32)->i32 where {x == -6, result' == -2} { x / 3 }
contract Counter {
    state tag: u64;
    state value: u64;
    fn read()->u64 where {value' == value, result' == value} {value}
    fn set(n:u64)->u64 where {value' == n, tag' == tag, result' == n} {
        value = n;
        return value;
    }
}
contract Other {
    state value:u64;
    fn read()->u64 where {result' == value} {value}
}
"#;
    let (tmp, report) = check(src, "VERIFIED");
    let dir = tmp.path();
    for target in ["rust", "llvm"] {
        success(
            dir,
            ANVIL,
            &["build", "input.anv", "-t", target, "-o", "unit"],
        );
    }
    let ir = fs::read_to_string(dir.join("unit.ll")).unwrap();
    assert_eq!(
        ir.lines().filter(|l| l.starts_with("define ")).count(),
        report["functions"].as_u64().unwrap() as usize
    );
    assert_eq!(report["functions"], 8);
    success(dir, "clang", &["-c", "unit.ll", "-o", "unit.o"]);
    let driver = r#"
#![allow(unused_parens)]
mod generated {
    include!("unit.rs");
    pub fn exercise() {
        assert_eq!(caller(2),7);
        assert_eq!(narrow(-6),-2);
        let mut state=counter::State{tag:99,value:17};
        assert_eq!(counter::read(&mut state),17);
        assert_eq!(counter::set(&mut state,42),42);
        assert_eq!(counter::read(&mut state),42);
        assert_eq!(state.tag,99);
        assert_eq!(other::read(&mut other::State{value:3}),3);
    }
}
unsafe extern "C" {
    fn caller(x:u64)->u64;
    fn narrow(x:i32)->i32;
    fn Counter_read(state:*mut u64)->u64;
    fn Counter_set(state:*mut u64,n:u64)->u64;
    fn Other_read(state:*mut u64)->u64;
}
fn main() {
    generated::exercise();
    let mut state=[99u64,17];
    unsafe {
        assert_eq!(caller(2),7);
        assert_eq!(narrow(-6),-2);
        assert_eq!(Counter_read(state.as_mut_ptr()),17);
        assert_eq!(Counter_set(state.as_mut_ptr(),42),42);
        assert_eq!(Counter_read(state.as_mut_ptr()),42);
        assert_eq!(Other_read(&mut 3u64),3);
    }
    assert_eq!(state,[99,42]);
}
"#;
    fs::write(dir.join("run.rs"), driver).unwrap();
    success(
        dir,
        "rustc",
        &[
            "--edition=2024",
            "run.rs",
            "-C",
            "link-arg=unit.o",
            "-o",
            "compare",
        ],
    );
    success(dir, "./compare", &[]);
}

#[test]
fn an_entry_witness_never_limits_the_inputs_checked_by_the_postcondition() {
    // At most one of these two claims can agree with any single entry model.
    // Each has a counterexample when the full input domain is restored.
    for expected in [0, 1] {
        let (_, report) = check(
            &format!("fn f(x:u64)->u64 where {{ x <= 1, result' == {expected} }} {{ x }}"),
            "REJECTED",
        );
        assert!(
            report["results"][0]["counterexample"]
                .as_str()
                .unwrap()
                .contains("Postcondition")
        );
    }
    check(
        "fn guarded(x:u64)->u64 where { x' == x } {if x != 0 && 9 / x > 0 {return 1;} return 0;}",
        "VERIFIED",
    );
}
