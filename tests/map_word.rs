#[path = "common/anvil_native.rs"]
mod anvil_native;
use anvil_native::*;

#[test]
fn nested_map_grows_from_empty_and_keeps_high_key_bits() {
    let (d, _) = check(
        r#"
        fn put(mut m:Map<u256,Map<u16,u256>>, k:u256, j:u16, v:u256)->u256
           where {m'[k][j]==v, result'==v} {m[k][j]=v; m[k][j]}
        fn get(m:Map<u256,Map<u16,u256>>, k:u256, j:u16)->u256
           where {result'==m[k][j]} {m[k][j]}
    "#,
        "VERIFIED",
    );
    native(
        d.path(),
        r#"
        let mut m=HashMap::new();
        for n in 0..17 {put(&mut m,U256([0,0,0,n]),2,U256::from(u128::from(n)));}
        put(&mut m,U256::default(),1,U256::from(77));
        for n in 0..17 {assert_eq!(get(&m,U256([0,0,0,n]),2),U256::from(u128::from(n)));}
        assert_eq!(get(&m,U256::default(),3),U256::default());
        assert_eq!(get(&m,U256::default(),1),U256::from(77));
    "#,
        r#"
define i32 @main() {
entry:
    %m=alloca {ptr,i64,i64}
    store {ptr,i64,i64} zeroinitializer, ptr %m
    br label %loop
loop:
    %n=phi i256 [0,%entry],[%next,%loop]
    %key=shl i256 %n,192
    call i256 @put(ptr %m,i256 %key,i16 2,i256 %n)
    %next=add i256 %n,1
    %go=icmp ult i256 %next,17
    br i1 %go,label %loop,label %read
read:
    call i256 @put(ptr %m,i256 0,i16 1,i256 77)
    %a=call i256 @get(ptr %m,i256 0,i16 1)
    %b=call i256 @get(ptr %m,i256 0,i16 3)
    %c=call i256 @get(ptr %m,i256 6277101735386680763835789423207666416102355444464034512896,i16 2)
    %x=icmp eq i256 %a,77
    %y=icmp eq i256 %b,0
    %z=icmp eq i256 %c,1
    %xy=and i1 %x,%y
    %ok=and i1 %xy,%z
    %buf=load ptr,ptr %m
    call void @free(ptr %buf)
    %rc=select i1 %ok,i32 0,i32 1
    ret i32 %rc
}"#,
        false,
    );
}

#[test]
fn borrowed_buffer_grows_without_losing_old_entries() {
    let (d, _) = check(
        "fn grow(mut m:Map<u8,u16>)->u16 where {result'==m[1], m'[2]==42} {m[2]=42; m[1]}",
        "VERIFIED",
    );
    native(
        d.path(),
        "let mut m=HashMap::from([(1,91)]); assert_eq!(grow(&mut m),91); assert_eq!(m[&2],42);",
        r#"
define i32 @main(){
    %m=alloca {ptr,i64,i64}
    %b=alloca {i8,i16}
    store {i8,i16} {i8 1,i16 91},ptr %b
    %init=insertvalue {ptr,i64,i64} {ptr null,i64 1,i64 1},ptr %b,0
    store {ptr,i64,i64} %init,ptr %m
    %v=call i16 @grow(ptr %m)
    %buf=load ptr,ptr %m
    %p=getelementptr {i8,i16},ptr %buf,i64 1,i32 1
    %new=load i16,ptr %p
    %x=icmp eq i16 %v,91
    %y=icmp eq i16 %new,42
    %ok=and i1 %x,%y
    call void @free(ptr %buf)
    %rc=select i1 %ok,i32 0,i32 1
    ret i32 %rc
}"#,
        false,
    );
}

#[test]
fn local_empty_map_compound_operations_and_calls() {
    let src = r#"
    fn update(mut m:Map<u16,u256>,k:u16)->u256 where {m'[k]==11} {
        m[k]=10; m[k]+=2; m[k]-=1; m[k]*=5; m[k]/=2; m[k]%=16;
        m[k]&=15; m[k]|=4; m[k]^=4; m[k]<<=128; m[k]>>=128; m[k]
    }
    fn calc(k:u16)->u256 where {result'==11} {
        let mut m: Map<u16,u256> = Map();
        assert(m[k]==0);
        let x=update(m,k);
        assert(x==m[k]);
        m[k]
    }"#;
    let (d, _) = check(src, "VERIFIED");
    check(&src.replace("result'==11", "result'==12"), "REJECTED");
    native(
        d.path(),
        "assert_eq!(calc(13),U256::from(11));",
        r#"
define i32 @main(){
    %x=call i256 @calc(i16 13)
    %ok=icmp eq i256 %x,11
    %rc=select i1 %ok,i32 0,i32 1
    ret i32 %rc
}"#,
        false,
    );
}

#[test]
fn contract_maps_keep_their_post_state_across_returns() {
    let src = r#"contract Vault {state {m:Map<u64,u256>,}
        fn put(k:u64,v:u256)->u256 where {m'[k]==v, result'==v} {
            if k==0 {m[0]=v; return m[0];}
            m[k]=v; return m[k];
        }
    }"#;
    let (d, _) = check(src, "VERIFIED");
    check(&src.replace("m[0]=v", "m[0]=0"), "REJECTED");
    native(
        d.path(),
        r#"let mut s=vault::State{m:HashMap::new()};
        for k in [0,5] {let v=U256([1,k,2,3]); assert_eq!(vault::put(&mut s,k,v),v); assert_eq!(s.m[&k],v);}"#,
        r#"
define i32 @main(){
    %s=alloca %Vault.State
    %m=alloca {ptr,i64,i64}
    store {ptr,i64,i64} zeroinitializer,ptr %m
    store ptr %m,ptr %s
    %a=call i256 @Vault_put(ptr %s,i64 0,i256 88)
    %b=call i256 @Vault_put(ptr %s,i64 5,i256 42)
    %buf=load ptr,ptr %m
    %p=getelementptr {i64,i256},ptr %buf,i64 0,i32 1
    %c=load i256,ptr %p
    %x=icmp eq i256 %a,88
    %y=icmp eq i256 %b,42
    %z=icmp eq i256 %c,88
    %xy=and i1 %x,%y
    %ok=and i1 %xy,%z
    call void @free(ptr %buf)
    %rc=select i1 %ok,i32 0,i32 1
    ret i32 %rc
}"#,
        false,
    );
}

#[test]
fn signed_and_boolean_maps_wrap_at_the_declared_width() {
    let (d, _) = check(
        "fn flip(k:i16)->i8 where {result' < 0} {
        let mut flags:Map<i16,bool>=Map(); flags[k]=true; assert(flags[k]);
        let mut m:Map<bool,i8>=Map(); m[flags[k]]=127; m[true]+=1; m[true]
    }",
        "VERIFIED",
    );
    native(
        d.path(),
        "assert_eq!(flip(-2),-128);",
        r#"
define i32 @main(){
    %v=call i8 @flip(i16 -2)
    %ok=icmp eq i8 %v,-128
    %rc=select i1 %ok,i32 0,i32 1
    ret i32 %rc
}"#,
        false,
    );
}

#[test]
fn unsigned_mixing_constants_and_branches_keep_all_256_bits() {
    let src = r#"
        const HIGH:u256=1<<200;
        fn plus(x:u256,n:u64)->u256 where {result'==x+n} {x+n}
        fn high(n:u64)->u256 where {result'==(1<<200)+n} {
            let mut x:u256=HIGH;
            if n==0 {return x;}
            x=plus(x,n); x
        }"#;
    let (d, _) = check(src, "VERIFIED");
    check(&src.replace("(1<<200)+n", "(1<<72)+n"), "REJECTED");
    native(
        d.path(),
        "assert_eq!(high(7),U256([7,0,0,256]));assert_eq!(high(0),U256([0,0,0,256]));",
        r#"
define i32 @main(){
    %a=call i256 @high(i64 7)
    %h=shl i256 1,200
    %r=add i256 %h,7
    %ok=icmp eq i256 %a,%r
    %rc=select i1 %ok,i32 0,i32 1
    ret i32 %rc
}"#,
        false,
    );
}

#[test]
fn guarded_wide_division_and_remainder() {
    let (d, _) = check(
        "fn q(x:u256,y:u256)->u256 where {y>0,result'==x/y} {x/y}
        fn r(x:u256,y:u256)->u256 where {y>0,result'==x%y} {x%y}",
        "VERIFIED",
    );
    native(
        d.path(),
        r#"let x=U256([u64::MAX;4]);let y=U256([0,0,1,0]);
        assert_eq!(q(x,y),U256::from(u128::MAX)); assert_eq!(r(x,y),U256::from(u128::MAX));"#,
        r#"
define i32 @main(){
    %y=shl i256 1,128
    %n=sub i256 %y,1
    %a=call i256 @q(i256 -1,i256 %y)
    %b=call i256 @r(i256 -1,i256 %y)
    %x=icmp eq i256 %a,%n
    %z=icmp eq i256 %b,%n
    %ok=and i1 %x,%z
    %rc=select i1 %ok,i32 0,i32 1
    ret i32 %rc
}"#,
        false,
    );
}

#[test]
fn unsafe_divisors_width_errors_and_bad_map_paths_fail_closed() {
    for src in [
        "fn f(mut m:Map<u64,u256>,k:u64)->u256 where {k'==k} {m[k]%=0;m[k]}",
        "fn f(x:u256,y:u256)->u256 where {x'==x} {x/y}",
    ] {
        check(src, "REJECTED");
    }
    for src in [
        "fn f(mut m:Map<u8,u256>)->u256 where {result'==0} {m[256]=0;0}",
        "fn f(mut m:Map<u8,u16>)->u16 where {result'==0} {m[0]=65536;0}",
        "fn f(mut m:Map<u8,Map<u8,u16>>)->u16 where {result'==0} {m[1]=0;0}",
        "fn f(mut m:Map<u8,u16>)->u16 where {result'==0} {m[1][2]=0;0}",
    ] {
        check(src, "TYPE_ERROR");
    }
}

#[test]
fn address_keys_match_their_hex_literals() {
    let (d, _) = check(
        "fn addr(k:Address)->u256 where {result'==3} {
        let mut m: Map<Address,u256> = Map();
        m[k]=9;
        m[0x1234567890abcdef000000000000000000000001]=3;
        m[0x1234567890abcdef000000000000000000000001]
    }",
        "VERIFIED",
    );
    native(
        d.path(),
        "assert_eq!(addr([0;20]),U256::from(3));",
        r#"
define i32 @main(){
    %r=call i256 @addr(i160 0)
    %ok=icmp eq i256 %r,3
    %rc=select i1 %ok,i32 0,i32 1
    ret i32 %rc
}"#,
        false,
    );
}

#[test]
fn loop_invariants_track_indexed_values() {
    let src = "fn count(mut m:Map<u16,u256>,k:u16)->u256 where {result'==3,m'[k]==3} {
        m[k]=0;
        while m[k]<3 where {m[k]<=3} {m[k]+=1;}
        m[k]
    }";
    let (d, _) = check(src, "VERIFIED");
    check(&src.replace("result'==3", "result'==2"), "REJECTED");
    native(
        d.path(),
        "let mut m=HashMap::new();assert_eq!(count(&mut m,8),U256::from(3));",
        r#"
define i32 @main(){
    %m=alloca {ptr,i64,i64}
    store {ptr,i64,i64} zeroinitializer, ptr %m
    %r=call i256 @count(ptr %m,i16 8)
    %buf=load ptr,ptr %m
    call void @free(ptr %buf)
    %ok=icmp eq i256 %r,3
    %rc=select i1 %ok,i32 0,i32 1
    ret i32 %rc
}"#,
        false,
    );
}

#[test]
fn map_key_aliasing_and_operand_mistakes_are_not_silently_truncated() {
    for s in [
        "fn f(m:Map<u8,u256>)->u256 where {result'==m[256]} {m[0]}",
        "fn f(m:Map<u8,u256>,k:u64)->u256 where {result'==m[k]} {m[0]}",
        "fn f(a:u256,b:i64)->u256 where {result'==a} {a+b}",
        "fn f(a:u256)->u256 where {result'==a} {a+true}",
        "fn put(mut m:Map<u8,u256>, k:u8)->u256 where {result'==3} {m[k]=3;3}
         fn call(m:Map<u8,u256>)->u256 where {result'==3} {put(m,2)}",
    ] {
        check(s, "TYPE_ERROR");
    }
    check("fn no()->u256 where {result'==1} {1/0}", "REJECTED");
}
