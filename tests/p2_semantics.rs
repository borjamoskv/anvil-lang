#[path = "common/anvil_native.rs"]
mod anvil_native;
use anvil_native::*;
use serde_json::Value;

#[test]
fn same_key_reads_latest_write_and_other_keys_survive() {
    let source = r#"fn save(mut m:Map<u64,u64>, k:u64, v:u64)->u64
        where {result' == v} {
            m[k]=3; m[k]=v; assert(m[k]==v); return m[k];
        }
        fn lookup(m:Map<u64,u64>, k:u64)->u64 where { k' == k } {m[k]}"#;
    let (d, _) = check(source, "VERIFIED");
    check(&source.replace("result' == v", "result' == 3"), "REJECTED");
    native(
        d.path(),
        r#"
        let mut map=HashMap::from([(1,9)]);
        assert_eq!(lookup(&map,2),0);
        assert_eq!(save(&mut map,2,42),42);
        assert_eq!(lookup(&map,1),9);
        assert_eq!(lookup(&map,2),42);
    "#,
        r#"
define i32 @main() {
    %items = alloca [2 x {i64,i64}]
    %m = alloca {ptr,i64,i64}
    %a = insertvalue {ptr,i64,i64} {ptr null,i64 0,i64 2}, ptr %items, 0
    store {ptr,i64,i64} %a, ptr %m
    %z = call i64 @lookup(ptr %m,i64 2)
    %r = call i64 @save(ptr %m,i64 1,i64 9)
    %s = call i64 @save(ptr %m,i64 2,i64 42)
    %t = call i64 @lookup(ptr %m,i64 1)
    %u = call i64 @lookup(ptr %m,i64 2)
    %i = icmp eq i64 %z,0
    %j = icmp eq i64 %r,9
    %k = icmp eq i64 %s,42
    %l = icmp eq i64 %t,9
    %n = icmp eq i64 %u,42
    %p = and i1 %i,%j
    %q = and i1 %k,%l
    %b = and i1 %p,%q
    %c = and i1 %b,%n
    %rc = select i1 %c, i32 0, i32 1
    ret i32 %rc
}"#,
        false,
    );
}

#[test]
fn map_keys_alias_by_value_and_branch_effects_merge() {
    let src = "fn f(mut m:Map<u64,u64>, x:u64, y:u64)->u64 where {x==y,result'==7} {m[x]=1; if x==0 {m[y]=7;} else {m[x]=7;} return m[y];}";
    check(src, "VERIFIED");
    check(&src.replace("x==y,", ""), "REJECTED");
    check(&src.replace("m[y]=7", "m[y]=8"), "REJECTED");
}

#[test]
fn invalid_index_and_mutability_are_diagnosed() {
    for stmt in [
        "m[true]=1;",
        "m[k]=true;",
        "k[1]=1;",
        "m[missing]=1;",
        "let v=m[true];",
        "let v=k[1];",
    ] {
        check(
            &format!(
                "fn f(mut m:Map<u64,u64>,mut k:u64)->u64 where {{k'==k}} {{{stmt} return k;}}"
            ),
            "TYPE_ERROR",
        );
    }
    check(
        "fn f(m:Map<u64,u64>,k:u64)->u64 where {k'==k} {m[k]=3; return k;}",
        "TYPE_ERROR",
    );
}

#[test]
fn quantifier_ast_and_scoped_bounds_are_preserved() {
    let src = "fn f(x:u64)->u64 where {forall i in x+1: exists j in i+1: j==i, result'==x} {x}";
    let (d, _) = check(src, "VERIFIED");
    let out = run(d.path(), ANVIL, &["ast", "input.anv"]);
    assert!(out.status.success());
    let ast: Value = serde_json::from_slice(&out.stdout).unwrap();
    let q = &ast["items"][0]["Function"]["invariants"][0]["expr"]["Forall"];
    assert_eq!(q["var"], "i");
    assert_eq!(q["body"]["Exists"]["var"], "j");
    check(
        "fn f(i:u64)->u64 where {i==2, forall i in i: i<2, result'==2} {i}",
        "VERIFIED",
    );
}

#[test]
fn empty_ranges_and_false_quantified_postconditions_are_not_assumed() {
    for (q, status) in [
        ("forall i in 0: i!=i", "VERIFIED"),
        ("exists i in 0: i==i", "REJECTED"),
        ("forall i in result': i<2", "REJECTED"),
        ("exists i in 3: i==result'", "REJECTED"),
        ("exists i in 4: i==result'", "VERIFIED"),
        ("forall i in 2: i==result'", "REJECTED"),
    ] {
        check(
            &format!("fn f(x:u64)->u64 where {{ x==3, result'==3, {q} }} {{x}}"),
            status,
        );
    }
}

#[test]
fn grouped_and_individual_state_share_type_checks() {
    check(
        "contract C {state { a:u64, b:u64, } state c:u64; fn get()->u64 where { result'==b } { b }}",
        "VERIFIED",
    );
    check(
        "contract C {state { a:u64 } state a:u64; fn get()->u64 where { result'==a } { a }}",
        "TYPE_ERROR",
    );
}

#[test]
fn guide_programs_have_the_documented_verdicts() {
    let guide = include_str!("../docs/getting-started.md");
    let mut count = 0;
    for block in guide.split("```anvil\n").skip(1) {
        let (src, _) = block.split_once("```").unwrap();
        let bad = src.starts_with("fn broken_transfer");
        let (dir, _) = check(src, if bad { "REJECTED" } else { "VERIFIED" });
        if !bad {
            for target in ["rust", "llvm"] {
                let mut args = vec!["build", "input.anv", "-t", target, "-o", "guide"];
                if src.contains("u256") {
                    args.push("--wide-integers");
                }
                success(dir.path(), ANVIL, &args);
            }
            success(
                dir.path(),
                "rustc",
                &[
                    "--edition=2024",
                    "--crate-type=lib",
                    "--emit=metadata",
                    "guide.rs",
                ],
            );
            success(dir.path(), "clang", &["-c", "guide.ll", "-o", "guide.o"]);
        }
        count += 1;
    }
    assert!(count >= 7);
}

#[test]
fn wide_values_round_trip_without_truncating_the_high_limbs() {
    let max = "115792089237316195423570985008687907853269984665640564039457584007913129639935";
    let (d, _) = check(
        &format!(
            "fn wide(mut x:u256)->u256 where {{ x'==18446744073709551616 }} {{x=18446744073709551616;return x;}} fn top()->u256 where {{ result'=={max} }} {{ {max} }} fn keep(x:u256)->u256 where {{result'==x}} {{x}}"
        ),
        "VERIFIED",
    );
    native(
        d.path(),
        "assert_eq!(wide(U256([0;4])).0,[0,1,0,0]); assert_eq!(keep(top()).0,[u64::MAX;4]);",
        r#"
define i32 @main() {
    %a = call i256 @wide(i256 0)
    %b = call i256 @top()
    %c = call i256 @keep(i256 %b)
    %x = icmp eq i256 %a,18446744073709551616
    %y = icmp eq i256 %c,-1
    %ok = and i1 %x,%y
    %rc = select i1 %ok,i32 0,i32 1
    ret i32 %rc
}"#,
        true,
    );
}

#[test]
fn wide_carry_borrow_and_overflow_match_modulo_256_bits() {
    let (d,_) = check("fn inc(x:u256)->u256 where { result'==x+1 } { x+1 }
        fn dec(x:u256)->u256 where { result'==x-1 } { x-1 }
        fn high()->u256 where { result'==170141183460469231731687303715884105728 } { 170141183460469231731687303715884105727+1 }","VERIFIED");
    native(
        d.path(),
        r#"
        assert_eq!(inc(U256([u64::MAX,0,0,0])).0,[0,1,0,0]);
        assert_eq!(dec(U256([0,1,0,0])).0,[u64::MAX,0,0,0]);
        assert_eq!(inc(U256([u64::MAX;4])).0,[0;4]);
        assert_eq!(dec(U256([0;4])).0,[u64::MAX;4]);
        assert_eq!(high().0,[0,1<<63,0,0]);
    "#,
        r#"
define i32 @main() {
    %a = call i256 @inc(i256 18446744073709551615)
    %b = call i256 @dec(i256 %a)
    %c = call i256 @inc(i256 -1)
    %d = call i256 @dec(i256 0)
    %e = call i256 @high()
    %v = icmp eq i256 %a,18446744073709551616
    %w = icmp eq i256 %b,18446744073709551615
    %x = icmp eq i256 %c,0
    %y = icmp eq i256 %d,-1
    %z = icmp eq i256 %e,170141183460469231731687303715884105728
    %ab = and i1 %v,%w
    %cd = and i1 %x,%y
    %abcd = and i1 %ab,%cd
    %ok = and i1 %abcd,%z
    %rc = select i1 %ok,i32 0,i32 1
    ret i32 %rc
}"#,
        true,
    );
}

#[test]
fn wide_square_executes_in_both_backends_with_the_legacy_flag() {
    let (d, _) = check(
        "fn square(x:u256)->u256 where {x==2,result'==4} {x*x}",
        "VERIFIED",
    );
    native(
        d.path(),
        "assert_eq!(square(U256::from(2)),U256::from(4));",
        r#"
define i32 @main(){
    %r=call i256 @square(i256 2)
    %ok=icmp eq i256 %r,4
    %rc=select i1 %ok,i32 0,i32 1
    ret i32 %rc
}"#,
        true,
    );
}

#[test]
fn negative_signed_upper_bound_does_not_create_a_large_unsigned_interval() {
    check(
        "fn f(n:i64)->i64 where {n==-1,forall i in n: i!=i, result'==n} {n}",
        "VERIFIED",
    );
    check(
        "fn f(n:i64)->i64 where {n==-1,exists i in n: i==0, result'==n} {n}",
        "REJECTED",
    );
}
