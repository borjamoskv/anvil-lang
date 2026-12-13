#[path = "common/anvil_native.rs"]
mod anvil_native;
use anvil_native::{check, native};

fn run(src: &str) {
    let (d, _) = check(src, "VERIFIED");
    native(
        d.path(),
        "assert_eq!(run(), 42);",
        r#"
define i32 @main() {
    %x = call i64 @run()
    %ok = icmp eq i64 %x, 42
    %rc = select i1 %ok, i32 0, i32 1
    ret i32 %rc
}"#,
        false,
    );
}

#[test]
fn guarded_quotient_and_remainder_are_keys_and_values() {
    run(r#"
    fn save(mut m:Map<[u8],[u8]>,x:u8,y:u8)->[u8]
        where {y!=0,m'[[x/y,x%y]]==[x%y,x/y], result'==[x%y,x/y]} {
        m[[x/y,x%y]]=[x%y,x/y];
        m[[x/y,x%y]]
    }
    fn run()->u64 where {result'==42} {
        let mut m: Map<[u8],[u8]>=Map();
        let data=save(m,255,16);
        if data==[15,15] && m[[15,15]]==data {return 42;}
        0
    }"#);
}

#[test]
fn signed_division_truncates_towards_zero_and_wraps_minimum() {
    run(r#"
    fn run()->u64 where {result'==42} {
        let x:i8=-128; let y:i8=-7;
        let v=[x / -1,x % -1,y / 3,y % 3,7 / y,7 % y];
        if v==[-128,0,-2,-1,-1,0] {return 42;}
        0
    }"#);
}

#[test]
fn wide_and_negative_shift_counts_do_not_wrap_around() {
    run(r#"
    fn run()->u64 where {result'==42} {
        let a:u8=129; let n:u16=256; let x:i8=-8; let k:i8=-1;
        let wide:u256=340282366920938463463374607431768211456;
        let u=[a<<1,a>>1,a<<8,a>>8,a<<n,a>>n,a<<wide,a>>wide,a<<k];
        let s=[x<<1,x>>1,x<<8,x>>8,x<<n,x>>n,x<<k,x>>k];
        if u==[2,64,0,0,0,0,0,0,0] && s==[-16,-4,0,-1,0,-1,0,-1] {return 42;}
        0
    }"#);
}

#[test]
fn comparisons_keep_signedness_and_produce_boolean_keys() {
    run(r#"
    fn run()->u64 where {result'==42} {
        let mut m:Map<[bool],u64>=Map();
        let x:i16=-300; let y:i16=1;
        m[[x==y,x!=y,x<y,x<=y,x>y,x>=y]]=42;
        let v=[x<0,0>x,0==x,0!=x,x<=-300,x>=-300];
        if v==[true,true,false,true,true,true] {return m[[false,true,true,true,false,false]];}
        0
    }"#);
}

#[test]
fn comparison_operands_wrap_before_the_comparison() {
    run(r#"
    fn run()->u64 where {result'==42} {
        let x:u8=255; let y:u8=2;
        let results=[x+1==0,x%y!=0,x/y>126,(x<<1)<x,(x>>8)==0];
        if results==[true,true,true,true,true] {return 42;}
        0
    }"#);
}

#[test]
fn an_unproven_or_wrapped_zero_divisor_blocks_verification() {
    for s in [
        "fn f(x:u8,y:u8)->[u8] where {result'==[x/y]} {[x/y]}",
        "fn f(x:u8,y:u8)->[u8] where {result'==[x%y]} {[x%y]}",
        "fn f(x:u8)->[u8] where {result'==[1]} {[x/0]}",
        "fn f(x:u8)->[u8] where {result'==[x/(x+1)]} {[x/(x+1)]}",
        "fn f(x:u8)->[u8] where {result'==[x%0]} {[x]}",
        "fn f(x:u8)->[u8] where {result'==[x]} {[x/(x<<8)]}",
    ] {
        check(s, "REJECTED");
    }
    check(
        "fn f(x:u8)->[u8] where {x!=255,result'==[x/(x+1)]} {[x/(x+1)]}",
        "VERIFIED",
    );
}

#[test]
fn guards_follow_branches_and_short_circuit_evaluation() {
    run(r#"
    fn pair(x:u8,y:u8)->[bool] where {result'==[y==0 || x/y>0,y!=0 && x%y==0]} {
        [y==0 || x/y>0,y!=0 && x%y==0]
    }
    fn run()->u64 where {result'==42} {
        if pair(8,0)==[true,false] && pair(8,2)==[true,true] {return 42;}
        0
    }"#);
    check(
        "fn f(x:u8,y:u8)->[u8] where {result'!=[]} {if y==0 {return [x];} [x/y,x%y]}",
        "VERIFIED",
    );
    check(
        "fn f(x:u8,y:u8)->[bool] where {result'!=[]} {[y==0 && x/y>0]}",
        "REJECTED",
    );
}

#[test]
fn high_bits_survive_wide_division_shifts_and_comparisons() {
    run(r#"
    fn run()->u64 where {result'==42} {
        let x:u256=340282366920938463463374607431768211457;
        let y:u256=340282366920938463463374607431768211456;
        let k:u8=128;
        let values=[x/y,x%y,x>>k,x<<k,x<<256,x>>256];
        let flags=[x>y,x!=y,x/y==1,x%y==1];
        if values==[1,1,1,340282366920938463463374607431768211456,0,0] && flags==[true,true,true,true] {return 42;}
        0
    }"#);
}

#[test]
fn sequences_compare_by_contents_in_boolean_arrays() {
    run(r#"
    fn run()->u64 where {result'==42} {
        let name="ab\0"; let a:[u16]=[257];
        let flags=[name=="ab\0",name!="ab",a==[257],[1]!=a,[1]!=[257]];
        if flags==[true,true,true,true,true] {return 42;}
        0
    }"#);
}

#[test]
fn operators_reject_bad_types_and_false_properties() {
    for src in [
        "fn f(x:bool)->[bool] where {result'==[]} {[x/true]}",
        "fn f(x:u8)->[u8] where {result'==[]} {[x<<false]}",
        "fn f(x:u8)->[u8] where {result'==[]} {[x==1]}",
        "fn f(x:u8)->[bool] where {result'==[]} {[x==256]}",
        "fn f(x:u8,y:i8)->[bool] where {result'==[]} {[x<y]}",
        "fn f(x:String)->[bool] where {result'==[]} {[x<x]}",
        "fn f(x:u8,y:u8)->[bool] where {result'==[]} {[x&&y]}",
        "fn f(x:u8)->[u8] where {result'==[]} {[x<<1,x==1]}",
    ] {
        check(src, "TYPE_ERROR");
    }
    check(
        "fn f(x:u8)->[bool] where {result'==[x==0]} {[x!=0]}",
        "REJECTED",
    );
}

#[test]
fn postconditions_only_require_a_divisor_on_the_evaluated_branch() {
    let source =
        "fn f(x:u8,y:u8)->[u8] where {y==0 || result'==[x/y,x%y]} {if y==0 {return [];} [x/y,x%y]}";
    check(source, "VERIFIED");
    check(&source.replace("y==0 ||", "y!=0 ||"), "REJECTED");
}

#[test]
fn arrays_can_compare_map_reads_before_and_after_a_write() {
    let src = "fn f(mut m:Map<u8,u8>,k:u8,x:u8)->[bool] where {result'==[m[k]==x,m'[k]==x]} {let old=m[k];m[k]=x;[old==x,m[k]==x]}";
    check(src, "VERIFIED");
    check(&src.replace("m'[k]==x", "m'[k]!=x"), "REJECTED");
    check(&src.replace("m'[k]==x", "m'[256]==x"), "TYPE_ERROR");
}

#[test]
fn nested_divisors_use_the_value_at_the_declared_width() {
    run(r#"fn run()->u64 where {result'==42} {
        let n:u8=255;
        let mut m: Map<[[u8]],[bool]>=Map();
        m[[[n/(n+2),n%(n+2)],[n>>7,n<<1]]]=[n/2==127,n%2==1];
        if m[[[255,0],[1,254]]]==[true,true] {return 42;}
        0
    }"#);
}

#[test]
fn constant_shifts_adapt_to_dynamic_siblings() {
    run(r#"
    fn run()->u64 where {result'==42} {
        let n:u16=257;
        let v=[n,1<<8,512>>1,1<<0];
        let i:i16=-300; let s=[i,-3<<8,-3>>8];
        if s==[-300,-768,-1] && v==[257,256,256,1] {return 42;}
        0
    }
    "#);
}

#[test]
fn calls_in_operands_run_once_in_order_and_skip_inactive_branches() {
    run(r#"
    fn step(mut m:Map<u8,u8>)->u8 where {result'==m[0]} {let k=m[0];m[0]=k+1;k}
    fn run()->u64 where {result'==42} {
        let mut m:Map<u8,u8>=Map();m[0]=1;
        let a=[step(m)<<step(m),step(m)%2,m[0]/2];
        let b=[true || step(m)==0,false && step(m)!=0,step(m)==4];
        if a==[4,1,2] && b==[true,false,true] && m[0]==5 {return 42;}
        0
    }
    "#);
}

#[test]
fn specifications_use_distinct_calls_and_prove_their_preconditions() {
    let source = r#"
    fn keep(x:u8)->u8 where {x!=0,result'==x} {x}
    fn pair(x:u8,y:u8)->[u8] where {y!=0,result'==[x/keep(y),keep(y),keep(2)]} {[x/y,y,2]}
    fn run()->u64 where {result'==42} {if pair(8,4)==[2,4,2] {return 42;} 0}
    "#;
    run(source);
    check(&source.replace("keep(2)", "keep(3)"), "REJECTED");
    check(&source.replace("keep(2)", "keep(0)"), "REJECTED");
    check(
        &source
            .replace("keep(2)", "keep(0)")
            .replace("[x/y,y,2]", "[x/y,y,0]"),
        "REJECTED",
    );
}

#[test]
fn specification_calls_read_selected_snapshots_without_mutating_them() {
    let source = r#"
    fn read(m:Map<u8,u8>)->u8 where {result'==m[0]} {m[0]}
    fn f(mut m:Map<u8,u8>,x:u8)->[u8] where {result'==[read(m),read(m')]} {
        let old=m[0];m[0]=x;[old,x]
    }"#;
    check(source, "VERIFIED");
    check(&source.replace("read(m')", "read(m)"), "REJECTED");
    check(&source.replace("fn read(m:", "fn read(mut m:"), "REJECTED");
}
