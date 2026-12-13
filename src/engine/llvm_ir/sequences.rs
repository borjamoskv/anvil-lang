use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

#[derive(Default)]
pub(super) struct Sequences {
    blobs: BTreeMap<Vec<u8>, usize>,
    layouts: BTreeSet<Vec<String>>,
}

fn layout(ty: &Type) -> Vec<String> {
    let (keys, leaf) = ty.map_parts();
    keys.into_iter().chain([leaf]).map(llvm_ty).collect()
}

fn release_name(fields: &[String]) -> String {
    format!(
        "@anvil.release.{}",
        fields.join(".").replace("%anvil.seq", "seq")
    )
}

impl Sequences {
    pub(super) fn register(&mut self, ty: &Type) {
        if matches!(ty, Type::Map(_, _)) {
            let fields = layout(ty);
            if fields.iter().any(|f| f == "%anvil.seq") {
                self.layouts.insert(fields);
            }
        }
    }

    pub(super) fn emit(self, out: &mut String, symbols: &mut std::collections::HashSet<String>) {
        if self.layouts.is_empty() && !out.contains("%anvil.seq") {
            return;
        }
        // Register each runtime definition separately from the verified user functions.
        symbols.extend(
            [
                "anvil.seq.add",
                "anvil.seq.equal",
                "anvil.seq.copy",
                "anvil.seq.drop",
            ]
            .map(String::from),
        );
        let header = out
            .find("declare void @llvm.trap")
            .expect("LLVM module header");
        out.insert_str(header, "%anvil.seq = type {ptr, i64, i1}\n");
        for (bytes, id) in self.blobs {
            write!(
                out,
                "@anvil.data.{id} = private unnamed_addr constant [{} x i8] c\"",
                bytes.len()
            )
            .unwrap();
            for byte in bytes {
                write!(out, "\\{byte:02X}").unwrap();
            }
            out.push_str("\"\n");
        }
        out.push_str(RUNTIME);
        for fields in self.layouts {
            let record = format!("{{{}}}", fields.join(","));
            let release = release_name(&fields);
            symbols.insert(release[1..].into());
            writeln!(
                out,
                "define void {release}(ptr %map) {{
entry:
  %header = load {{ptr,i64,i64}}, ptr %map
  %data = extractvalue {{ptr,i64,i64}} %header, 0
  %len = extractvalue {{ptr,i64,i64}} %header, 1
  %cap = extractvalue {{ptr,i64,i64}} %header, 2
  br label %loop
loop:
  %i = phi i64 [0,%entry],[%next,%body]
  %more = icmp ult i64 %i,%len
  br i1 %more,label %body,label %done
body:"
            )
            .unwrap();
            for (i, t) in fields.iter().enumerate() {
                if t == "%anvil.seq" {
                    writeln!(
                        out,
                        "  %p{i} = getelementptr {record}, ptr %data, i64 %i, i32 {i}
  %s{i} = load %anvil.seq, ptr %p{i}
  call void @anvil.seq.drop(%anvil.seq %s{i})"
                    )
                    .unwrap();
                }
            }
            out.push_str(
                "  %next = add i64 %i,1
  br label %loop
done:
  %owned = icmp slt i64 %cap,0
  %buf = select i1 %owned,ptr %data,ptr null
  call void @free(ptr %buf)
  store {ptr,i64,i64} zeroinitializer, ptr %map
  ret void
}\n",
            );
        }
    }
}

// Encode array elements without padding. A nested sequence needs a length
// prefix so that ["ab","c"] and ["a","bc"] are different keys.
fn pack(e: &Expr, ty: &Type, bytes: &mut Vec<u8>) {
    match (e, ty) {
        (Expr::StringLit(s), Type::String) => bytes.extend(s.as_bytes()),
        (Expr::ArrayLit(xs), Type::Array(inner)) => {
            for x in xs {
                if inner.is_sequence() {
                    let prefix = bytes.len();
                    bytes.extend([0; 8]);
                    pack(x, inner, bytes);
                    let size = (bytes.len() - prefix - 8) as u64;
                    bytes[prefix..prefix + 8].copy_from_slice(&size.to_le_bytes());
                } else {
                    pack(x, inner, bytes);
                }
            }
        }
        (Expr::BoolLit(b), Type::Bool) => bytes.push(u8::from(*b)),
        (Expr::AddressLit(a), Type::Address) => {
            for i in (2..a.len()).step_by(2) {
                bytes.push(u8::from_str_radix(&a[i..i + 2], 16).expect("parsed address"));
            }
        }
        (Expr::IntLit(n), _) => {
            let width = ty.word_bits().expect("checked integer") as usize / 8;
            bytes.extend(&n.to_le_bytes()[..width.min(16)]);
            if width > 16 {
                bytes.extend([0; 16]);
            }
        }
        (Expr::BigIntLit(n), _) => {
            let x = crate::core::word::U256::from_decimal(n).expect("checked integer");
            let limbs = ty.word_bits().unwrap() as usize / 64;
            for limb in &x.0[..limbs] {
                bytes.extend(limb.to_le_bytes());
            }
        }
        _ => unreachable!("checked sequence literal"),
    }
}

impl FunctionEmitter<'_> {
    pub(super) fn literal_sequence(&mut self, e: &Expr, ty: &Type) -> String {
        let mut bytes = Vec::new();
        pack(e, ty, &mut bytes);
        if bytes.is_empty() {
            return "zeroinitializer".into();
        }
        let n = bytes.len();
        let id = self.sequences.blobs.len();
        let id = self.sequences.blobs.entry(bytes).or_insert(id);
        format!("{{ptr @anvil.data.{id},i64 {n},i1 false}}")
    }

    // Evaluate each expression once before allocating. A later element may
    // update a map from which an earlier element was read.
    pub(super) fn build_array(&mut self, xs: &[Expr], ty: &Type) -> String {
        let Type::Array(inner) = ty else {
            unreachable!("typed array")
        };
        let values: Vec<_> = xs.iter().map(|x| self.expr_mode(x, inner, true)).collect();
        let stride = inner.word_bits().map(|bits| bits.div_ceil(8)).unwrap_or(8);
        let mut bytes = (xs.len() * stride as usize).to_string();
        let mut sizes = Vec::new();
        if inner.is_sequence() {
            for item in &values {
                let n = self.emit(format!("extractvalue %anvil.seq {item}, 1"));
                bytes = self.emit(format!("call i64 @anvil.seq.add(i64 {bytes},i64 {n})"));
                sizes.push(n);
            }
        }
        let buf = self.emit(format!("call ptr @malloc(i64 {bytes})"));
        let failed = self.emit(format!("icmp eq ptr {buf},null"));
        let trap = self.fresh("array.fail");
        let init = self.fresh("array.init");
        self.branch(&failed, &trap, &init);
        self.label(&trap);
        self.out
            .push_str("  call void @llvm.trap()\n  unreachable\n");
        self.label(&init);
        let mut p = buf.clone();
        for (i, mut v) in values.into_iter().enumerate() {
            if inner.is_sequence() {
                let n = &sizes[i];
                writeln!(self.out, "  store i64 {n}, ptr {p}, align 1").unwrap();
                let dst = self.emit(format!("getelementptr i8,ptr {p},i64 8"));
                let src = self.emit(format!("extractvalue %anvil.seq {v}, 0"));
                writeln!(
                    self.out,
                    "  call void @llvm.memcpy.p0.p0.i64(ptr {dst}, ptr {src}, i64 {n}, i1 false)"
                )
                .unwrap();
                self.drop_sequence(&v);
                p = self.emit(format!("getelementptr i8,ptr {dst},i64 {n}"));
            } else {
                let mut ir = llvm_ty(inner);
                // Match the packed literal ABI, including address byte order.
                if **inner == Type::Address {
                    v = self.emit(format!("call i160 @llvm.bswap.i160(i160 {v})"));
                } else if **inner == Type::Bool {
                    v = self.emit(format!("zext i1 {v} to i8"));
                    ir = "i8".into();
                }
                writeln!(self.out, "  store {ir} {v}, ptr {p}, align 1").unwrap();
                p = self.emit(format!("getelementptr i8,ptr {p},i64 {stride}"));
            }
        }
        let seq = self.emit(format!(
            "insertvalue %anvil.seq zeroinitializer, ptr {buf}, 0"
        ));
        let seq = self.emit(format!("insertvalue %anvil.seq {seq}, i64 {bytes}, 1"));
        self.emit(format!("insertvalue %anvil.seq {seq}, i1 true, 2"))
    }

    pub(super) fn copy_sequence(&mut self, value: &str) -> String {
        self.emit(format!(
            "call %anvil.seq @anvil.seq.copy(%anvil.seq {value})"
        ))
    }

    pub(super) fn drop_sequence(&mut self, value: &str) {
        writeln!(self.out, "  call void @anvil.seq.drop(%anvil.seq {value})").unwrap();
    }

    pub(super) fn equal_sequences(&mut self, a: &str, b: &str) -> String {
        self.emit(format!(
            "call i1 @anvil.seq.equal(%anvil.seq {a},%anvil.seq {b})"
        ))
    }

    pub(super) fn cleanup(&mut self, from: usize) {
        for (ptr, ty) in self.owned[from..].to_vec().into_iter().rev() {
            if ty.is_sequence() {
                let v = self.emit(format!("load %anvil.seq,ptr {ptr}"));
                self.drop_sequence(&v);
            } else {
                let fields = layout(&ty);
                if self.sequences.layouts.contains(&fields) {
                    writeln!(self.out, "  call void {}(ptr {ptr})", release_name(&fields)).unwrap();
                } else {
                    let data = self.emit(format!("load ptr,ptr {ptr}"));
                    writeln!(self.out, "  call void @free(ptr {data})").unwrap();
                }
            }
        }
    }
}

// Parameters are borrowed. Slots, temporaries and results own copies or
// immortal literals. Never inspect a zero-length pointer or use strlen.
const RUNTIME: &str = r#"
declare i32 @memcmp(ptr,ptr,i64)
declare i160 @llvm.bswap.i160(i160)

define i64 @anvil.seq.add(i64 %size, i64 %extra) {
entry:
  %sum = add i64 %size, %extra
  %wrap = icmp ult i64 %sum, %size
  %large = icmp slt i64 %sum, 0
  %bad = or i1 %wrap, %large
  br i1 %bad, label %trap, label %done
trap:
  call void @llvm.trap()
  unreachable
done:
  ret i64 %sum
}

define i1 @anvil.seq.equal(%anvil.seq %a,%anvil.seq %b) {
entry:
  %na = extractvalue %anvil.seq %a,1
  %nb = extractvalue %anvil.seq %b,1
  %same = icmp eq i64 %na,%nb
  br i1 %same,label %check,label %no
no:
  ret i1 false
check:
  %empty = icmp eq i64 %na,0
  br i1 %empty,label %yes,label %compare
yes:
  ret i1 true
compare:
  %pa = extractvalue %anvil.seq %a,0
  %pb = extractvalue %anvil.seq %b,0
  %cmp = call i32 @memcmp(ptr %pa,ptr %pb,i64 %na)
  %equal = icmp eq i32 %cmp,0
  ret i1 %equal
}

define %anvil.seq @anvil.seq.copy(%anvil.seq %s) {
entry:
  %len = extractvalue %anvil.seq %s,1
  %empty = icmp eq i64 %len,0
  br i1 %empty,label %zero,label %allocate
zero:
  ret %anvil.seq zeroinitializer
allocate:
  %p = call ptr @malloc(i64 %len)
  %failed = icmp eq ptr %p,null
  br i1 %failed,label %trap,label %copy
trap:
  call void @llvm.trap()
  unreachable
copy:
  %src = extractvalue %anvil.seq %s,0
  call void @llvm.memcpy.p0.p0.i64(ptr %p,ptr %src,i64 %len,i1 false)
  %a = insertvalue %anvil.seq %s,ptr %p,0
  %b = insertvalue %anvil.seq %a,i1 true,2
  ret %anvil.seq %b
}

define void @anvil.seq.drop(%anvil.seq %s) {
entry:
  %owned = extractvalue %anvil.seq %s,2
  br i1 %owned,label %release,label %done
release:
  %data = extractvalue %anvil.seq %s,0
  call void @free(ptr %data)
  br label %done
done:
  ret void
}
"#;
