use std::fs;
use std::path::Path;
use std::process::{Command, Output};

const ANVIL: &str = env!("CARGO_BIN_EXE_anvil");

fn run(dir: &Path, program: &str, args: &[&str]) -> Output {
    Command::new(program)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("cannot run {program} {args:?}: {e}"))
}

fn success(dir: &Path, program: &str, args: &[&str]) {
    let output = run(dir, program, args);
    assert!(
        output.status.success(),
        "{program} {args:?}\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn check(source: &str, verified: bool) {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    fs::write(dir.join("case.anv"), source).unwrap();
    let out = run(dir, ANVIL, &["check", "--json", "case.anv"]);
    let json: serde_json::Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{source}\n{e}\n{}", String::from_utf8_lossy(&out.stderr)));
    assert_eq!(
        json["status"],
        if verified { "VERIFIED" } else { "REJECTED" },
        "{source}\n{json}"
    );
    assert_eq!(out.status.code(), Some(if verified { 0 } else { 1 }));
    assert_eq!(json["all_verified"], verified);
    if !verified {
        for (target, ext) in [("rust", "rs"), ("llvm", "ll")] {
            let build = run(
                dir,
                ANVIL,
                &["build", "case.anv", "-t", target, "-o", "artifact"],
            );
            assert_eq!(build.status.code(), Some(1), "{source}\n{build:?}");
            assert!(!dir.join(format!("artifact.{ext}")).exists());
        }
    }
}

#[test]
fn first_return_wins_over_dead_statements() {
    check(
        "fn f(x:u64)->u64 where { result' == 2 } {return 1; return 2;}",
        false,
    );
    check(
        "fn f(x:u64)->u64 where { result' == 1 } {return 1; assert(x != x); return 2;}",
        true,
    );
}

#[test]
fn only_fallthrough_paths_reach_the_next_return() {
    for tail in ["", "return 2;"] {
        check(
            &format!(
                "fn f(x:u64)->u64 where {{ result' == 2 }} {{ if x == 0 {{return 1;}} else {{return 2;}} {tail} }}"
            ),
            false,
        );
    }
    check(
        "fn f(x:u64)->u64 where { result' == 2 } {if x == 0 {return 1;} return 2;}",
        false,
    );
    check(
        "fn f(x:u64)->u64 where { x == 0, result' == 1 } {if x == 0 {return 1;} return 2;}",
        true,
    );
    check(
        "fn f(x:u64)->u64 where { result' == x } {if x != 0 {} else {return 0;} assert(x != 0); return x;}",
        true,
    );
}

#[test]
fn nested_returns_keep_their_own_result_and_parameter_state() {
    let body = "if x < 3 { if x == 0 { x = 7; return x; } x = 4; } else { x = 2; } return x;";
    check(
        &format!("fn f(mut x:u64)->u64 where {{ result' == x' }} {{ {body} }}"),
        true,
    );
    check(
        &format!("fn f(mut x:u64)->u64 where {{ x' <= 4 }} {{ {body} }}"),
        false,
    );
    check(
        "fn f(mut x:u64)->u64 where { x == 2, result' == 5 } { x = 4; return x + 1; }",
        true,
    );
}

#[test]
fn non_unit_functions_require_a_return_value_on_each_path() {
    check("fn f(x:u64)->u64 where { x' == x } { return; }", false);
    check(
        "fn f(x:u64)->u64 where { x' == x } { if x == 1 {return 1;} }",
        false,
    );
    check(
        "fn f(x:u64)->u64 where { x' == x } { let result: u64 = 2; }",
        false,
    );
}

#[test]
fn loop_cannot_hide_a_contradictory_return() {
    check(
        "fn f(mut x:u64)->u64 where { x <= 2, result' == 0 } {while x > 0 where {x <= 2} {return 1;} return 0;}",
        false,
    );
    check(
        "fn f(mut x:u64)->u64 where { x <= 2, result' == 1 } {while x > 0 where {x <= 2} {return 1;} return 1;}",
        true,
    );
    let loop_body = "while x > 0 where {x <= 4} { if x == 2 {return 2;} x -= 1; } return 0;";
    check(
        &format!("fn f(mut x:u64)->u64 where {{ x <= 4, result' <= 2 }} {{ {loop_body} }}"),
        true,
    );
    check(
        &format!("fn f(mut x:u64)->u64 where {{ x <= 4, result' == 0 }} {{ {loop_body} }}"),
        false,
    );
}

#[test]
fn signed_division_rounds_towards_zero_even_for_powers_of_two() {
    check(
        "fn f(x:i64)->i64 where { x == -7, result' == -4 } {return x / 2;}",
        false,
    );
    check(
        "fn f(x:i64)->i64 where { x == -7, result' == -3 } {return x / 2;}",
        true,
    );
    check(
        "fn f(x:i64)->i64 where { x == -7, result' == x / 2 } {return -3;}",
        true,
    );
}

#[test]
fn rust_and_llvm_match_truth_tables_return_paths_and_integer_boundaries() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let source = r#"
fn both(x: u64) -> u64 where { x' == x } {
    if (x & 1) == 1 && (x & 2) == 2 { return 1; }
    return 0;
}
fn either(x: u64) -> u64 where { x' == x } {
    if (x & 1) == 1 || (x & 2) == 2 { return 1; }
    return 0;
}
fn nested(x: u64) -> u64 where { x' == x } {
    let a: bool = x == 1;
    if !a && (x == 2 || x == 3) { return 1; } else { return 0; }
}
fn positive(x: u64) -> u64 where { x' == x } {
    if x > 0 { return 1; }
    return 0;
}
fn negative(x: i64) -> i64 where { x' == x } {
    if 0 > x { return 1; }
    return 0;
}
fn third(x: i64) -> i64 where { x == -6, result' == -2 } {
    return x / 3;
}
fn half(x: i64) -> i64 where { x == -7, result' == -3 } {
    return x / 2;
}
fn quarter(mut x: i64) -> i64 where { x == -9, result' == -2 } {
    x /= 4;
    return x;
}
fn modulo(x: i64) -> i64 where { x == -7, result' == -1 } {
    return x % 3;
}
fn shift(x: i64) -> i64 where { x == -7, result' == -4 } {
    return x >> 1;
}
fn unshift(x: u64) -> u64 where { x' == x } {
    return x >> 1;
}
fn unsigned_half(x: u64) -> u64 where { x' == x } {
    return x / 2;
}
fn loop_return(mut x: u64) -> u64 where { x <= 4, result' <= 2 } {
    while x > 0 where { x <= 4 } {
        if x == 2 { return 2; }
        x -= 1;
    }
    return 0;
}
fn guarded(x: u64) -> u64 where { x' == x } {
    if x != 0 && 9 / x > 0 { return 1; }
    return 0;
}
fn local(x: u64) -> u64 where { x' == x } {
    let a = 1;
    if x > a { return 1; }
    return 0;
}
fn narrow(x: i32) -> i32 where { x == -6, result' == -2 } {
    if 0 > x { return x / 3; }
    return 0;
}
fn high(x: u32) -> u32 where { x' == x } {
    if 0 < x { return 1; }
    return 0;
}
fn exclusive(x: i64) -> i64 where { x' == x } {
    if x <= -1 || x >= 1 { return 1; }
    return 0;
}
fn choose(x: u64) -> u64 where { x == 0, result' == 1 } {
    if x == 0 { return 1; }
    return 2;
}
"#;
    fs::write(dir.join("native.anv"), source).unwrap();
    for target in ["rust", "llvm"] {
        success(
            dir,
            ANVIL,
            &["build", "native.anv", "-t", target, "-o", "generated"],
        );
    }
    success(dir, "clang", &["-c", "generated.ll", "-o", "generated.o"]);
    // Compile one set of expectations against both outputs. A successful
    // compilation alone cannot distinguish AND or OR from inequality.
    let harness = r#"
#![allow(unused_parens)]
mod generated {
    include!("generated.rs");
    macro_rules! compare {
        ($name:ident, $ty:ty, $arg:expr, $expected:expr) => {{
            unsafe extern "C" { fn $name(x:$ty)->$ty; }
            let arg:$ty=$arg;
            let expected:$ty=$expected;
            assert_eq!(self::$name(arg),expected,"Rust {}({arg})",stringify!($name));
            assert_eq!(unsafe { $name(arg) },expected,"LLVM {}({arg})",stringify!($name));
        }};
    }
    pub fn exercise() {
        for x in 0..4 {
            compare!(both,u64,x,u64::from(x==3));
            compare!(either,u64,x,u64::from(x!=0));
            compare!(nested,u64,x,u64::from(x>=2));
            compare!(loop_return,u64,x,if x>=2 {2} else {0});
            compare!(guarded,u64,x,u64::from(x!=0));
        }
        for x in [0,1,(1u64<<63)-1,1u64<<63,(1u64<<63)+1,u64::MAX] {
            compare!(positive,u64,x,u64::from(x>0));
            compare!(local,u64,x,u64::from(x>1));
            compare!(unsigned_half,u64,x,x/2);
            compare!(unshift,u64,x,x>>1);
        }
        for x in [i64::MIN,-1,0,1,i64::MAX] {
            compare!(negative,i64,x,i64::from(x<0));
            compare!(exclusive,i64,x,i64::from(x!=0));
        }
        compare!(narrow,i32,-6,-2);
        compare!(high,u32,1u32<<31,1);
        compare!(third,i64,-6,-2);
        compare!(half,i64,-7,-3);
        compare!(quarter,i64,-9,-2);
        compare!(modulo,i64,-7,-1);
        compare!(shift,i64,-7,-4);
        compare!(choose,u64,0,1);
    }
}
fn main() {generated::exercise();}
"#;
    fs::write(dir.join("run.rs"), harness).unwrap();
    success(
        dir,
        "rustc",
        &[
            "--edition=2024",
            "run.rs",
            "-C",
            "link-arg=generated.o",
            "-o",
            "compare",
        ],
    );
    success(dir, "./compare", &[]);
}
