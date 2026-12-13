#[path = "common/anvil_native.rs"]
mod anvil_native;
use anvil_native::{check, native};

fn scalar(src: &str, expected: u64) {
    let (d, _) = check(src, "VERIFIED");
    native(
        d.path(),
        &format!("assert_eq!(run(),{expected});"),
        &format!(
            r#"
define i32 @main(){{
    %r=call i64 @run()
    %ok=icmp eq i64 %r,{expected}
    %rc=select i1 %ok,i32 0,i32 1
    ret i32 %rc
}}"#
        ),
        false,
    );
}

#[test]
fn string_keys_use_all_utf8_bytes_and_length() {
    scalar(
        r#"fn run()->u64 where {result' == 31}{
        let mut m: Map<String,u64> = Map();
        m[""]=1; m["雪"]=2; m["雪\0"]=4; m["雪\0x"]=8;
        m["雪\0y"]+=16;
        assert(m["雪x"]==0);
        m[""]+m["雪"]+m["雪\0"]+m["雪\0x"]+m["雪\0y"]
    }"#,
        31,
    );
}

#[test]
fn nested_arrays_preserve_lengths_and_element_boundaries() {
    scalar(
        r#"fn run()->u64 where {result' == 42}{
        let mut m: Map<[String],Map<[[u8]],u64>> = Map();
        m[["a","bc"]][[[1],[2,3]]]=40;
        m[["ab","c"]][[[1],[2,3]]]=1;
        m[["a","bc"]][[[1,2],[3]]]=1;
        assert(m[["a","bc"]][[]]==0);
        m[["a","bc"]][[[1],[2,3]]]+m[["ab","c"]][[[1],[2,3]]]+m[["a","bc"]][[[1,2],[3]]]
    }"#,
        42,
    );
}

#[test]
fn variable_values_have_independent_lifetimes_and_empty_defaults() {
    scalar(
        r#"fn run()->u64 where {result' == 7}{
        let mut m: Map<String,[u16]> = Map();
        assert(m["absent"]==[]);
        m["a"]=[1,256,65535];
        let saved=m["a"];
        m["b"]=saved;
        m["a"]=m["a"];
        m["a"]=[];
        assert(m["a"]==[]);
        assert(saved==[1,256,65535]);
        assert(m["b"]==saved);
        7
    }"#,
        7,
    );
}

#[test]
fn typed_array_keys_and_large_values_round_trip() {
    scalar(
        r#"fn run()->u64 where {result' == 17}{
        let mut m: Map<[i16],[u256]> = Map();
        m[[-1,255]]=[0,340282366920938463463374607431768211456];
        assert(m[[-1,255]]==[0,340282366920938463463374607431768211456]);
        assert(m[[255,-1]]==[]);
        17
    }"#,
        17,
    );
}

#[test]
fn string_values_survive_local_maps_calls_and_both_return_paths() {
    let src = r#"fn save(mut m:Map<String,String>,k:String,v:String)->String
        where {result'==v,m'[k]==v} {
            if k=="" {m[k]=v;return m[k];}
            m[k]=v; m[k]
        }
        fn persist(k:String,x:String)->String where {result'==x} {
            let mut local:Map<String,String>=Map();
            let saved=save(local,k,x);
            local[k]="later";
            saved
        }"#;
    let (d, _) = check(src, "VERIFIED");
    check(
        &src.replace("saved\n        }", "local[k]\n        }"),
        "REJECTED",
    );
    native(
        d.path(),
        r#"for k in ["","x"]{assert_eq!(persist(k.into(),"a\0b".into()),"a\0b");}"#,
        r#"
@bytes=private constant [3 x i8] c"a\00b"
define i32 @main(){
    %x=call %anvil.seq @persist(%anvil.seq zeroinitializer,%anvil.seq {ptr @bytes,i64 3,i1 false})
    %y=call %anvil.seq @persist(%anvil.seq {ptr @bytes,i64 1,i1 false},%anvil.seq {ptr @bytes,i64 3,i1 false})
    %a=call i1 @anvil.seq.equal(%anvil.seq %x,%anvil.seq {ptr @bytes,i64 3,i1 false})
    %b=call i1 @anvil.seq.equal(%anvil.seq %y,%anvil.seq {ptr @bytes,i64 3,i1 false})
    call void @anvil.seq.drop(%anvil.seq %x)
    call void @anvil.seq.drop(%anvil.seq %y)
    %ok=and i1 %a,%b
    %rc=select i1 %ok,i32 0,i32 1
    ret i32 %rc
}"#,
        false,
    );
}

#[test]
fn content_equality_survives_growth_and_caller_buffer_reuse() {
    let src = r#"fn put(mut m:Map<[u8],[u8]>,k:[u8],x:[u8])->[u8]
        where {m'[k]==x,result'==x} {m[k]=x;m[k]}
        fn get(m:Map<[u8],[u8]>,k:[u8])->[u8] where {result'==m[k]} {m[k]}"#;
    let (d, _) = check(src, "VERIFIED");
    native(
        d.path(),
        r#"
        let mut m=HashMap::new();
        for n in 0..64u8 {let k=vec![0,n]; assert_eq!(put(&mut m,k.clone(),k.clone()),k);}
        let before=get(&m,vec![0,7]);
        put(&mut m,vec![0,7],vec![8;4096]);
        assert_eq!(before,[0,7]);
        assert_eq!(get(&m,vec![0,7]),vec![8;4096]);
        assert_eq!(m.len(),64);
    "#,
        r#"
@probe=private constant [2 x i8] c"\00\07"
@new=private constant [4096 x i8] zeroinitializer
define i32 @main(){
entry:
    %m=alloca {ptr,i64,i64}
    store {ptr,i64,i64} zeroinitializer, ptr %m
    %k=alloca [2 x i8]
    store i8 0,ptr %k
    %p=getelementptr i8,ptr %k,i64 1
    %s=insertvalue %anvil.seq {ptr null,i64 2,i1 false},ptr %k,0
    br label %loop
loop:
    %i=phi i8 [0,%entry],[%next,%loop]
    store i8 %i,ptr %p
    %result=call %anvil.seq @put(ptr %m,%anvil.seq %s,%anvil.seq %s)
    call void @anvil.seq.drop(%anvil.seq %result)
    %next=add i8 %i,1
    %go=icmp ult i8 %next,64
    br i1 %go,label %loop,label %done
done:
    %old=call %anvil.seq @get(ptr %m,%anvil.seq {ptr @probe,i64 2,i1 false})
    %new=call %anvil.seq @put(ptr %m,%anvil.seq {ptr @probe,i64 2,i1 false},%anvil.seq {ptr @new,i64 4096,i1 false})
    %hdr=load {ptr,i64,i64},ptr %m
    %size=extractvalue {ptr,i64,i64} %hdr,1
    %correct=icmp eq i64 %size,64
    call void @anvil.release.seq.seq(ptr %m)
    %p1=extractvalue %anvil.seq %old,0
    %l1=extractvalue %anvil.seq %old,1
    %l2=extractvalue %anvil.seq %new,1
    %a=icmp eq i64 %l1,2
    %b=icmp eq i64 %l2,4096
    %cmp=call i32 @memcmp(ptr %p1,ptr @probe,i64 2)
    %c=icmp eq i32 %cmp,0
    call void @anvil.seq.drop(%anvil.seq %old)
    call void @anvil.seq.drop(%anvil.seq %new)
    %ab=and i1 %a,%b
    %abc=and i1 %ab,%c
    %ok=and i1 %abc,%correct
    %rc=select i1 %ok,i32 0,i32 1
    ret i32 %rc
}"#,
        false,
    );
}

#[test]
fn different_symbolic_keys_require_a_distinctness_proof() {
    let source = r#"fn set(mut m:Map<String,String>,a:String,b:String,v:String)->String
      where {a!=b,m'[a]==v,m'[b]==m[b],result'==v} {m[a]=v;m[a]}"#;
    check(source, "VERIFIED");
    check(&source.replace("a!=b,", ""), "REJECTED");
    check(&source.replace("m[a]=v", "m[a]=\"\""), "REJECTED");
    let source =
        "fn array(mut m:Map<[u8],u64>,x:[u8],y:[u8])->u64 where {x==y,result'==9} {m[x]=9;m[y]}";
    check(source, "VERIFIED");
    check(&source.replace("x==y,", ""), "REJECTED");
}

#[test]
fn rejects_mistyped_sequence_keys_values_and_operations() {
    for s in [
        "fn f(m:Map<String,u64>)->u64 where {result'==0} {m[0]}",
        "fn f(m:Map<[u8],u64>)->u64 where {result'==0} {m[[256]]}",
        "fn f(m:Map<[u8],u64>)->u64 where {result'==m[[256]]} {0}",
        "fn f(mut m:Map<u64,[u8]>)->u64 where {result'==0} {m[1]=[1,true];0}",
        "fn f(mut m:Map<u64,[u16]>)->u64 where {result'==0} {m[1]=[65536];0}",
        "fn f(mut m:Map<u64,String>,s:String)->u64 where {result'==0} {m[1]+=s;0}",
        "fn f(m:Map<u64,String>)->String where {result'==0} {m[0]}",
        "fn f(a:String,b:[u8])->bool where {result'==true} {a==b}",
        "fn f(m:Map<u64,String>,a:String)->bool where {result'==true} {m[1]<a}",
    ] {
        check(s, "TYPE_ERROR");
    }
}
