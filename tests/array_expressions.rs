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
fn runtime_array_keys_and_values_wrap_at_element_width() {
    run(r#"
    fn save(mut m: Map<[u8],[u8]>, k:u8, x:u8) -> [u8]
        where { m'[[k,0]] == [x,x+1], result' == [x,x+1] }
    { m[[k,0]]=[x,x+1]; m[[k,0]] }
    fn run()->u64 where {result'==42} {
        let mut m: Map<[u8],[u8]> = Map();
        let data=save(m,7,255);
        if data==[255,0] && m[[7,0]]==data {return 42;}
        0
    }"#);
}

#[test]
fn nested_runtime_arrays_and_strings_preserve_boundaries() {
    run(r#"
    fn run()->u64 where {result'==42} {
        let mut m: Map<[String],[[u8]]> = Map();
        let s="雪\0"; let a:[u8]=[1,2]; let b:[u8]=[];
        m[[s,""]]=[a,b,[3]];
        let saved=m[["雪\0",""]];
        m[[s,""]]=[b,a];
        if saved==[[1,2],[],[3]] && m[[s,""]]==[[],[1,2]] && m[["雪","\0"]]==[] {return 42;}
        0
    }"#);
}

#[test]
fn a_read_and_a_function_result_can_supply_elements() {
    run(r#"
    fn same(x:u16)->u16 where {result'==x} {x}
    fn run()->u64 where {result'==42} {
        let mut m:Map<u8,u16>=Map(); m[1]=500;
        let key = [same(300),m[1],1];
        m[1]=0;
        let mut dest:Map<[u16],u64>=Map();
        dest[key]=42; dest[[300,500,1]]
    }"#);
}

#[test]
fn equal_inputs_alias_and_different_inputs_stay_separate() {
    let src =
        "fn f(mut m:Map<[u8],u64>,x:u8,y:u8)->u64 where {x==y,result'==42} {m[[x,0]]=42;m[[y,0]]}";
    check(src, "VERIFIED");
    check(&src.replace("x==y,", ""), "REJECTED");
    let src = "fn f(mut m:Map<[u8],u64>,x:u8,y:u8)->u64 where {x!=y,m'[[y]]==m[[y]],result'==42} {m[[x]]=42;m[[x]]}";
    check(src, "VERIFIED");
    check(&src.replace("x!=y,", ""), "REJECTED");
}

#[test]
fn the_same_syntax_is_recomputed_after_assignment() {
    let src = r#"fn run()->u64 where {result'==42} {
        let mut m: Map<[u8],u64> = Map();
        let mut x:u8=4; m[[x]]=42; x=5;
        if m[[x]]==0 && m[[4]]==42 {return 42;}
        0
    }"#;
    run(src);
    check(&src.replace("m[[x]]==0", "m[[x]]==42"), "REJECTED");
}

#[test]
fn signed_boolean_and_wide_elements_match_literal_encodings() {
    run(r#"
    fn run()->u64 where {result'==42} {
        let mut m:Map<[i16], [bool]>=Map();
        let flag=true; let i:i16=-32768;
        m[[i,i-1]]=[flag,false];
        let mut wide:Map<[u256],u64>=Map();
        let k:u256=340282366920938463463374607431768211456;
        wide[[k,1]]=42;
        if m[[-32768,32767]]==[true,false] {return wide[[340282366920938463463374607431768211456,1]];}
        0
    }"#);
}

#[test]
fn post_state_inside_an_array_is_not_a_precondition() {
    let src = "fn f(mut x:u8)->[u8] where {result'==[x']} {x=2; [x]}";
    check(src, "VERIFIED");
    check(&src.replace("[x']", "[x]"), "REJECTED");
}

#[test]
fn rejects_unbound_mixed_and_out_of_range_elements() {
    for s in [
        "fn f(x:u8)->[u8] where {result'==[]} {[x,wrong]}",
        "fn f(x:u8)->[u8] where {result'==[]} {[x,256]}",
        "fn f(x:u8)->[u8] where {result'==[]} {[x,true]}",
        "fn f(x:u8)->[u8] where {result'==[]} {[x+256]}",
        "fn f(x:u8,y:u16)->[u8] where {result'==[]} {[x,y]}",
        "fn f(x:u8,m:Map<[u8],u64>)->u64 where {result'==m[[x,256]]} {0}",
    ] {
        check(s, "TYPE_ERROR");
    }
}

#[test]
fn literal_on_the_left_never_truncates_a_runtime_element() {
    run(r#"fn run()->u64 where {result' == 42} {
        let n:u16=257;
        if [1]==[n] || [n]==[1] {return 0;}
        if [257]==[n] {return 42;}
        0
    }"#);
}

#[test]
fn literal_siblings_inherit_the_nested_element_width() {
    run(r#"fn run()->u64 where {result' == 42} {
        let a:[u16]=[257];
        let b=[a,[3],[]];
        if b==[[257],[3],[]] {return 42;}
        0
    }"#);
}

#[test]
fn runtime_addresses_keep_the_written_byte_order() {
    run(r#"fn run()->u64 where {result' == 42} {
        let addr:Address=0x1234567890abcdef000000000000000000000001;
        let mut m: Map<[Address],u64>=Map();
        m[[addr]]=42;
        m[[0x1234567890abcdef000000000000000000000001]]
    }"#);
}

#[test]
fn arithmetic_and_logical_elements_match_their_declared_widths() {
    run(r#"fn run()->u64 where {result' == 42} {
        let n:i8=-128;
        let flag:bool=false;
        let mut m: Map<[i8],[bool]>=Map();
        m[[-n,1+2,n*(1+1)]]=[!flag,flag];
        if m[[-128,3,0]]==[true,false] {return 42;}
        0
    }"#);
}
