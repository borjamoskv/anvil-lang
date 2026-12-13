// ============================================================
// ANVIL LLVM IR GENERATOR (Direct-Silicon JIT)
// Bypasses the Rust compiler entirely.
// Emits raw LLVM Intermediate Representation (.ll)
// Only called AFTER Z3 guarantees the invariants.
// Support for Structs, Arrays, and HashMaps via Alloca/Ptr.
// ============================================================

mod sequences;
use crate::core::ast::*;
use crate::core::typechecker::TypeEnv;
use sequences::Sequences;
use std::collections::HashMap;

pub(super) fn generate_llvm_ir(
    program: &Program,
    env: &TypeEnv,
    emitted: &mut Vec<String>,
    symbols: &mut std::collections::HashSet<String>,
) -> String {
    let struct_sizes = calculate_llvm_struct_sizes(program);
    let mut out = String::new();
    out.push_str("; ==========================================\n");
    out.push_str("; ANVIL DIRECT-SILICON JIT EMITTER v0.6\n");
    out.push_str("; Verified functions with checked map growth and division.\n");
    out.push_str("; Architecture: eBPF / RISC-V / x86 Ready\n");
    out.push_str("; ==========================================\n\n");
    out.push_str("source_filename = \"anvil_module\"\n");
    out.push_str("; Target triple can be set via: --target=riscv64 | bpf | x86_64\n");
    out.push_str("; target triple = \"riscv64-unknown-elf\"\n\n");
    // Declare llvm.trap for assert failure paths
    out.push_str("declare void @llvm.trap() noreturn nounwind\n\n");

    // 1. Emit Complex Structures (Structs)
    out.push_str("; --- Struct Definitions ---\n");
    for item in &program.items {
        match item {
            Item::Struct(s) => out.push_str(&gen_llvm_struct(s)),
            Item::Contract(c) if !c.state_vars.is_empty() => {
                let fields = c
                    .state_vars
                    .iter()
                    .map(|v| llvm_ty(&v.ty))
                    .collect::<Vec<_>>()
                    .join(", ");
                out.push_str(&format!("%{}.State = type {{ {fields} }}\n", c.name));
            }
            Item::Const(c) => {
                let value = match &env.constants[&c.name].value {
                    Expr::IntLit(n) => n.to_string(),
                    Expr::BigIntLit(n) => n.clone(),
                    Expr::BoolLit(v) => v.to_string(),
                    _ => unreachable!("constant resolution must produce a scalar literal"),
                };
                out.push_str(&format!(
                    "@{} = internal constant {} {value}\n",
                    c.name,
                    llvm_ty(&c.ty)
                ));
            }
            _ => {}
        }
    }
    out.push('\n');

    let mut sequences = Sequences::default();
    // 2. Emit Functions
    for item in &program.items {
        match item {
            Item::Function(f) => out.push_str(&gen_llvm_function(
                f,
                None,
                &struct_sizes,
                env,
                emitted,
                &mut sequences,
            )),
            Item::Contract(c) => {
                for f in &c.functions {
                    out.push_str(&gen_llvm_function(
                        f,
                        Some(c),
                        &struct_sizes,
                        env,
                        emitted,
                        &mut sequences,
                    ));
                }
            }
            _ => {}
        }
    }

    sequences.emit(&mut out, symbols);
    if out.contains("call ptr @malloc(") || out.contains("call void @free(") {
        out.push_str("declare ptr @malloc(i64)\ndeclare void @free(ptr)\ndeclare void @llvm.memcpy.p0.p0.i64(ptr,ptr,i64,i1 immarg)\n");
    }
    out
}

fn gen_llvm_struct(s: &StructDef) -> String {
    let fields: Vec<String> = s.fields.iter().map(|f| llvm_ty(&f.ty)).collect();
    format!("%{} = type {{ {} }}\n", s.name, fields.join(", "))
}

fn gen_llvm_function(
    f: &FnDef,
    contract: Option<&ContractDef>,
    struct_sizes: &HashMap<String, usize>,
    env: &TypeEnv,
    emitted: &mut Vec<String>,
    sequences: &mut Sequences,
) -> String {
    let ret = f.return_type.clone().unwrap_or(Type::Unit);
    let mut params: Vec<_> = f
        .params
        .iter()
        .map(|p| format!("{} %{}", llvm_ty(&p.ty), p.name))
        .collect();
    let symbol = if let Some(c) = contract {
        if !c.state_vars.is_empty() {
            params.insert(0, "ptr %anvil.state".to_string());
        }
        emitted.push(format!("{}::{}", c.name, f.name));
        format!("{}_{}", c.name, f.name)
    } else {
        emitted.push(f.name.clone());
        f.name.clone()
    };
    let mut emitter = FunctionEmitter {
        env,
        out: format!(
            "define {} @{}({}) {{\nentry:\n",
            llvm_ty(&ret),
            symbol,
            params.join(", ")
        ),
        ret,
        next: 0,
        current: "entry".into(),
        sequences,
        owned: Vec::new(),
        var_types: HashMap::new(),
        slots: HashMap::new(),
        arena_offsets: HashMap::new(),
        struct_sizes,
    };
    for (name, constant) in &env.constants {
        emitter.var_types.insert(name.clone(), constant.ty.clone());
        emitter.slots.insert(name.clone(), format!("@{name}"));
    }
    if let Some(c) = contract {
        for (index, field) in c.state_vars.iter().enumerate() {
            emitter.sequences.register(&field.ty);
            let ptr = emitter.emit(format!(
                "getelementptr %{}.State, ptr %anvil.state, i32 0, i32 {index}",
                c.name
            ));
            emitter
                .var_types
                .insert(field.name.clone(), field.ty.clone());
            emitter.slots.insert(field.name.clone(), ptr);
        }
    }
    for p in &f.params {
        emitter.sequences.register(&p.ty);
        let mut value = format!("%{}", p.name);
        if p.ty.is_sequence() {
            value = emitter.copy_sequence(&value);
        }
        emitter.bind(&p.name, p.ty.clone(), &value);
    }
    if !emitter.block(&f.body) && emitter.ret == Type::Unit {
        emitter.cleanup(0);
        emitter.out.push_str("  ret void\n");
    }
    emitter.out.push_str("}\n\n");
    emitter.out
}

struct FunctionEmitter<'a> {
    env: &'a TypeEnv,
    out: String,
    ret: Type,
    next: usize,
    current: String,
    sequences: &'a mut Sequences,
    owned: Vec<(String, Type)>,
    var_types: HashMap<String, Type>,
    slots: HashMap<String, String>,
    arena_offsets: HashMap<String, usize>,
    struct_sizes: &'a HashMap<String, usize>,
}

impl FunctionEmitter<'_> {
    fn fresh(&mut self, prefix: &str) -> String {
        self.next += 1;
        format!("{prefix}.{}", self.next)
    }

    fn emit(&mut self, instruction: String) -> String {
        let reg = self.fresh("%v");
        self.out.push_str(&format!("  {reg} = {instruction}\n"));
        reg
    }

    fn label(&mut self, name: &str) {
        self.current = name.to_owned();
        self.out.push_str(&format!("{name}:\n"));
    }

    fn jump(&mut self, target: &str) {
        self.out.push_str(&format!("  br label %{target}\n"));
    }

    fn branch(&mut self, cond: &str, yes: &str, no: &str) {
        self.out
            .push_str(&format!("  br i1 {cond}, label %{yes}, label %{no}\n"));
    }

    fn bind(&mut self, name: &str, ty: Type, value: &str) {
        let ir = llvm_ty(&ty);
        let slot = self.emit(format!("alloca {ir}"));
        self.out
            .push_str(&format!("  store {ir} {value}, ptr {slot}\n"));
        if ty.is_sequence() {
            self.owned.push((slot.clone(), ty.clone()));
        }
        self.slots.insert(name.into(), slot);
        self.var_types.insert(name.into(), ty);
    }

    fn slot(&self, name: &str) -> String {
        self.slots
            .get(name)
            .cloned()
            .unwrap_or_else(|| format!("%_{name}"))
    }

    // True means every path in this block already has a terminator.
    fn block(&mut self, block: &Block) -> bool {
        let types = self.var_types.clone();
        let slots = self.slots.clone();
        let depth = self.owned.len();
        let terminated = block.stmts.iter().any(|stmt| self.stmt(stmt));
        if !terminated {
            self.cleanup(depth);
        }
        self.owned.truncate(depth);
        self.var_types = types;
        self.slots = slots;
        terminated
    }

    // Each entry contains the typed key path followed by its scalar value.
    // The high capacity bit distinguishes owned storage from a caller's buffer.
    fn reserve(&mut self, map: &str, entries: &str, len: &str, record: &str) {
        let size = self.emit(format!(
            "getelementptr {{ptr,i64,i64}}, ptr {map}, i32 0, i32 2"
        ));
        let tagged = self.emit(format!("load i64, ptr {size}"));
        let cap = self.emit(format!("and i64 {tagged}, 9223372036854775807"));
        let room = self.emit(format!("icmp ult i64 {len}, {cap}"));
        let grow = self.fresh("map.grow");
        let alloc = self.fresh("map.alloc");
        let copy = self.fresh("map.copy");
        let fail = self.fresh("map.failed");
        let done = self.fresh("map.ready");
        self.branch(&room, &done, &grow);
        self.label(&grow);
        let empty = self.emit(format!("icmp eq i64 {cap}, 0"));
        let twice = self.emit(format!("shl i64 {cap},1"));
        let newcap = self.emit(format!("select i1 {empty}, i64 4, i64 {twice}"));
        let stride = self.emit(format!(
            "ptrtoint ptr getelementptr ({record}, ptr null, i64 1) to i64"
        ));
        let max = self.emit(format!("udiv i64 9223372036854775807, {stride}"));
        let safe = self.emit(format!("icmp ule i64 {newcap}, {max}"));
        self.branch(&safe, &alloc, &fail);
        self.label(&fail);
        self.out
            .push_str("  call void @llvm.trap()\n  unreachable\n");
        self.label(&alloc);
        let bytes = self.emit(format!("mul i64 {newcap}, {stride}"));
        let mem = self.emit(format!("call ptr @malloc(i64 {bytes})"));
        let valid = self.emit(format!("icmp ne ptr {mem}, null"));
        self.branch(&valid, &copy, &fail);
        self.label(&copy);
        let oldbytes = self.emit(format!("mul i64 {len}, {stride}"));
        let owned = self.emit(format!("icmp slt i64 {tagged}, 0"));
        let old = self.emit(format!("select i1 {owned}, ptr {entries}, ptr null"));
        let tag = self.emit(format!("or i64 {newcap}, -9223372036854775808"));
        self.out.push_str(&format!("  call void @llvm.memcpy.p0.p0.i64(ptr {mem}, ptr {entries}, i64 {oldbytes}, i1 false)\n  call void @free(ptr {old})\n  store ptr {mem}, ptr {map}\n  store i64 {tag}, ptr {size}\n"));
        self.jump(&done);
        self.label(&done);
    }

    fn map_access(
        &mut self,
        name: &str,
        indices: Vec<&Expr>,
        write: Option<(&AssignOp, &Expr)>,
    ) -> String {
        let ty = self.var_types[name].clone();
        let (keys, leaf) = ty.map_parts();
        let value = write.map(|(op, e)| (op, self.expr(e, leaf)));
        let ir = llvm_ty(leaf);
        let args: Vec<_> = keys
            .iter()
            .zip(indices)
            .map(|(k, e)| (llvm_ty(k), self.expr(e, k)))
            .collect();
        let fields = keys
            .iter()
            .map(|t| llvm_ty(t))
            .chain([ir.clone()])
            .collect::<Vec<_>>()
            .join(",");
        let record = format!("{{{fields}}}");
        let map = self.emit(format!("load ptr, ptr {}", self.slot(name)));
        let entries = self.emit(format!("load ptr, ptr {map}"));
        let size = self.emit(format!(
            "getelementptr {{ptr,i64,i64}}, ptr {map}, i32 0, i32 1"
        ));
        let len = self.emit(format!("load i64, ptr {size}"));
        let entry = self.current.clone();
        let head = self.fresh("map.search");
        let probe = self.fresh("map.probe");
        let hit = self.fresh("map.hit");
        let miss = self.fresh("map.miss");
        let done = self.fresh("map.done");
        let next = self.fresh("%map.next");
        self.jump(&head);
        self.label(&head);
        let i = self.emit(format!("phi i64 [0, %{entry}], [{next}, %{probe}]"));
        let more = self.emit(format!("icmp ult i64 {i}, {len}"));
        self.branch(&more, &probe, &miss);
        self.label(&probe);
        let mut matched = "true".to_string();
        for (j, (k, arg)) in args.iter().enumerate() {
            let slot = self.emit(format!(
                "getelementptr {record}, ptr {entries}, i64 {i}, i32 {j}"
            ));
            let old = self.emit(format!("load {k}, ptr {slot}"));
            let eq = if keys[j].is_sequence() {
                self.equal_sequences(&old, arg)
            } else {
                self.emit(format!("icmp eq {k} {old}, {arg}"))
            };
            matched = self.emit(format!("and i1 {matched}, {eq}"));
        }
        self.out.push_str(&format!("  {next} = add i64 {i}, 1\n"));
        self.branch(&matched, &hit, &head);
        self.label(&hit);
        let field = self.emit(format!(
            "getelementptr {record}, ptr {entries}, i64 {i}, i32 {}",
            keys.len()
        ));
        let old = self.emit(format!("load {ir}, ptr {field}"));
        // On a miss the new record takes ownership of all key temporaries.
        if value.is_some() {
            for (key, (_, arg)) in keys.iter().zip(&args) {
                if key.is_sequence() {
                    self.drop_sequence(arg);
                }
            }
        }
        self.jump(&done);
        self.label(&miss);
        if value.is_some() {
            self.reserve(&map, &entries, &len, &record);
            let fresh = self.emit(format!("load ptr, ptr {map}"));
            for (j, (k, arg)) in args.iter().enumerate() {
                let slot = self.emit(format!(
                    "getelementptr {record}, ptr {fresh}, i64 {i}, i32 {j}"
                ));
                self.out
                    .push_str(&format!("  store {k} {arg}, ptr {slot}\n"));
            }
            let newlen = self.emit(format!("add i64 {len},1"));
            self.out
                .push_str(&format!("  store i64 {newlen}, ptr {size}\n"));
        }
        let absent = self.current.clone();
        self.jump(&done);
        self.label(&done);
        let zero = if leaf.is_sequence() {
            "zeroinitializer"
        } else {
            "0"
        };
        let current = self.emit(format!("phi {ir} [{zero}, %{absent}], [{old}, %{hit}]"));
        if let Some((op, rhs)) = value {
            let result = if let Some(bin) = op.binary() {
                self.element_binary(&bin, leaf, &current, &rhs)
            } else {
                rhs
            };
            let fresh = self.emit(format!("load ptr, ptr {map}"));
            let slot = self.emit(format!(
                "getelementptr {record}, ptr {fresh}, i64 {i}, i32 {}",
                keys.len()
            ));
            if leaf.is_sequence() {
                self.drop_sequence(&current);
            }
            self.out
                .push_str(&format!("  store {ir} {result}, ptr {slot}\n"));
            result
        } else {
            for (key, (_, arg)) in keys.iter().zip(&args) {
                if key.is_sequence() {
                    self.drop_sequence(arg);
                }
            }
            if leaf.is_sequence() {
                self.copy_sequence(&current)
            } else {
                current
            }
        }
    }

    // Clang does not provide a portable 256-bit unsigned division libcall.
    fn div_rem(&mut self, x: &str, y: &str, remainder: bool) -> String {
        let start = self.current.clone();
        let head = self.fresh("div.loop");
        let done = self.fresh("div.done");
        let trap = self.fresh("div.zero");
        let valid = self.emit(format!("icmp ne i256 {y},0"));
        self.branch(&valid, &head, &trap);
        self.label(&trap);
        self.out
            .push_str("  call void @llvm.trap()\n  unreachable\n");
        self.label(&head);
        let a = self.fresh("%div.a");
        let q = self.fresh("%div.q");
        let r = self.fresh("%div.r");
        let n = self.fresh("%div.n");
        let bits = self.emit(format!("phi i256 [{x}, %{start}], [{a}, %{head}]"));
        let quotient = self.emit(format!("phi i256 [0, %{start}], [{q}, %{head}]"));
        let rest = self.emit(format!("phi i256 [0, %{start}], [{r}, %{head}]"));
        let count = self.emit(format!("phi i32 [256, %{start}], [{n}, %{head}]"));
        let high = self.emit(format!("lshr i256 {bits},255"));
        let twice = self.emit(format!("shl i256 {rest},1"));
        let trial = self.emit(format!("or i256 {twice},{high}"));
        let ge = self.emit(format!("icmp uge i256 {trial},{y}"));
        let diff = self.emit(format!("sub i256 {trial},{y}"));
        let q2 = self.emit(format!("shl i256 {quotient},1"));
        let inc = self.emit(format!("zext i1 {ge} to i256"));
        self.out.push_str(&format!("  {r} = select i1 {ge}, i256 {diff}, i256 {trial}\n  {q} = or i256 {q2}, {inc}\n  {a} = shl i256 {bits}, 1\n  {n} = sub i32 {count}, 1\n"));
        let more = self.emit(format!("icmp ne i32 {n},0"));
        self.branch(&more, &head, &done);
        self.label(&done);
        if remainder { r } else { q }
    }

    fn widen(&mut self, v: String, from: &Type, to: &Type) -> String {
        let (Some(a), Some(b)) = (from.word_bits(), to.word_bits()) else {
            return v;
        };
        if a == b {
            return v;
        }
        let op = if a > b {
            "trunc"
        } else if is_signed_llvm(from) {
            "sext"
        } else {
            "zext"
        };
        self.emit(format!("{op} i{a} {v} to i{b}"))
    }

    fn stmt(&mut self, stmt: &Stmt) -> bool {
        match stmt {
            Stmt::Let {
                name, ty, value, ..
            } => {
                let ty = ty
                    .clone()
                    .or_else(|| infer_expr_type_llvm(value, &self.var_types, self.env))
                    .unwrap_or(Type::U64);
                let val = if matches!(ty, Type::Map(_, _)) && value.empty_map() {
                    let ptr = self.emit("alloca {ptr,i64,i64}".into());
                    self.out.push_str(&format!(
                        "  store {{ptr,i64,i64}} zeroinitializer, ptr {ptr}\n"
                    ));
                    self.sequences.register(&ty);
                    self.owned.push((ptr.clone(), ty.clone()));
                    ptr
                } else {
                    self.expr(value, &ty)
                };
                self.bind(name, ty, &val);
            }
            Stmt::Assign {
                target: LValue::Index { object, indices },
                op,
                value,
            } => {
                self.map_access(object, indices.iter().collect(), Some((op, value)));
            }
            Stmt::Assign { target, op, value } => {
                let name = match target {
                    LValue::Ident(n) => n.clone(),
                    LValue::FieldAccess { object, field } => format!("{object}_{field}"),
                    LValue::Index { .. } => unreachable!("map write emitted separately"),
                };
                let ty = self.var_types.get(&name).cloned().unwrap_or(Type::U64);
                let ir = llvm_ty(&ty);
                let slot = self.slot(&name);
                let rhs = self.expr(value, &ty);
                if ty.is_sequence() {
                    let old = self.emit(format!("load %anvil.seq, ptr {slot}"));
                    self.drop_sequence(&old);
                }
                let bin = op.binary();
                let result = if let Some(bin) = bin {
                    let lhs = self.emit(format!("load {ir}, ptr {slot}"));
                    self.binary(&bin, &ty, &lhs, &rhs)
                } else {
                    rhs
                };
                self.out
                    .push_str(&format!("  store {ir} {result}, ptr {slot}\n"));
            }
            Stmt::Return(value) => {
                if let Some(e) = value {
                    let ty = self.ret.clone();
                    let val = self.expr(e, &ty);
                    self.cleanup(0);
                    self.out
                        .push_str(&format!("  ret {} {val}\n", llvm_ty(&ty)));
                } else {
                    self.cleanup(0);
                    self.out.push_str("  ret void\n");
                }
                return true;
            }
            Stmt::If {
                condition,
                then_block,
                else_block,
            } => {
                if let Expr::BoolLit(always) = condition {
                    return if *always {
                        self.block(then_block)
                    } else {
                        else_block.as_ref().is_some_and(|block| self.block(block))
                    };
                }
                let yes = self.fresh("then");
                let no = self.fresh("else");
                let end = self.fresh("merge");
                let cond = self.expr(condition, &Type::Bool);
                self.branch(&cond, &yes, if else_block.is_some() { &no } else { &end });
                self.label(&yes);
                let yes_done = self.block(then_block);
                if !yes_done {
                    self.jump(&end);
                }
                if let Some(block) = else_block {
                    self.label(&no);
                    let no_done = self.block(block);
                    if !no_done {
                        self.jump(&end);
                    }
                    if yes_done && no_done {
                        return true;
                    }
                }
                self.label(&end);
            }
            Stmt::While {
                condition, body, ..
            } => {
                let head = self.fresh("loop.header");
                let run = self.fresh("loop.body");
                let end = self.fresh("loop.exit");
                self.jump(&head);
                self.label(&head);
                let cond = self.expr(condition, &Type::Bool);
                self.branch(&cond, &run, &end);
                self.label(&run);
                if !self.block(body) {
                    self.jump(&head);
                }
                self.label(&end);
            }
            Stmt::Assert { condition, .. } => {
                let ok = self.fresh("assert.ok");
                let fail = self.fresh("assert.fail");
                let cond = self.expr(condition, &Type::Bool);
                self.branch(&cond, &ok, &fail);
                self.label(&fail);
                self.out
                    .push_str("  call void @llvm.trap()\n  unreachable\n");
                self.label(&ok);
            }
            Stmt::Emit { event, .. } => self.out.push_str(&format!(
                "  ; EMIT event: {event} (compiled to LOG opcode in EVM target)\n"
            )),
            Stmt::Ghost { name, .. } => self.out.push_str(&format!(
                "  ; GHOST: {name} (proof-domain only, stripped from silicon)\n"
            )),
            Stmt::Expr(e) => {
                if let Some(t) = infer_expr_type_llvm(e, &self.var_types, self.env) {
                    let v = self.expr(e, &t);
                    if t.is_sequence() {
                        self.drop_sequence(&v);
                    }
                }
            }
        }
        false
    }

    // A nested expression may introduce its own blocks. Phi inputs must name
    // the blocks in which the two operands actually finished evaluating.
    fn logical(&mut self, left: &Expr, op: &BinOp, right: &Expr, element: bool) -> String {
        let lhs = self.expr_mode(left, &Type::Bool, element);
        let from_left = self.current.clone();
        let rhs_label = self.fresh("logic.rhs");
        let end = self.fresh("logic.end");
        let short = if *op == BinOp::And {
            self.branch(&lhs, &rhs_label, &end);
            "false"
        } else {
            self.branch(&lhs, &end, &rhs_label);
            "true"
        };
        self.label(&rhs_label);
        let rhs = self.expr_mode(right, &Type::Bool, element);
        let from_right = self.current.clone();
        self.jump(&end);
        self.label(&end);
        self.emit(format!(
            "phi i1 [ {short}, %{from_left} ], [ {rhs}, %{from_right} ]"
        ))
    }

    fn element_binary(&mut self, op: &BinOp, ty: &Type, lhs: &str, rhs: &str) -> String {
        if *ty == Type::U256 || !matches!(op, BinOp::Div | BinOp::Mod) {
            return self.binary(op, ty, lhs, rhs);
        }
        let ir = llvm_ty(ty);
        let valid = self.emit(format!("icmp ne {ir} {rhs},0"));
        let pass = self.fresh("element.nonzero");
        let trap = self.fresh("element.zero");
        self.branch(&valid, &pass, &trap);
        self.label(&trap);
        self.out
            .push_str("  call void @llvm.trap()\n  unreachable\n");
        self.label(&pass);
        if !is_signed_llvm(ty) {
            return self.binary(op, ty, lhs, rhs);
        }
        // MIN / -1 would produce poison. Negating MIN instead wraps at its width.
        let neg = self.emit(format!("icmp eq {ir} {rhs},-1"));
        let divisor = self.emit(format!("select i1 {neg},{ir} 1,{ir} {rhs}"));
        let regular = self.binary(op, ty, lhs, &divisor);
        let alt = if *op == BinOp::Div {
            self.emit(format!("sub {ir} 0,{lhs}"))
        } else {
            "0".into()
        };
        self.emit(format!("select i1 {neg},{ir} {alt},{ir} {regular}"))
    }

    fn binary(&mut self, op: &BinOp, ty: &Type, lhs: &str, rhs: &str) -> String {
        let signed = is_signed_llvm(ty);
        if *ty == Type::U256 && matches!(op, BinOp::Div | BinOp::Mod) {
            return self.div_rem(lhs, rhs, *op == BinOp::Mod);
        }
        if matches!(op, BinOp::Shl | BinOp::Shr) && ty.word_bits().is_some() {
            let bits = ty.word_bits().unwrap();
            let overshift = self.emit(format!("icmp uge i{bits} {rhs}, {bits}"));
            let count = self.emit(format!(
                "select i1 {overshift}, i{bits} {}, i{bits} {rhs}",
                bits - 1
            ));
            let instr = if *op == BinOp::Shl {
                "shl"
            } else if signed {
                "ashr"
            } else {
                "lshr"
            };
            let shifted = self.emit(format!("{instr} i{bits} {lhs}, {count}"));
            if signed && *op == BinOp::Shr {
                return shifted;
            }
            return self.emit(format!(
                "select i1 {overshift}, i{bits} 0, i{bits} {shifted}"
            ));
        }
        let instruction = match op {
            BinOp::Add => "add",
            BinOp::Sub => "sub",
            BinOp::Mul => "mul",
            BinOp::Div => {
                if signed {
                    "sdiv"
                } else {
                    "udiv"
                }
            }
            BinOp::Mod => {
                if signed {
                    "srem"
                } else {
                    "urem"
                }
            }
            BinOp::BitAnd => "and",
            BinOp::BitOr => "or",
            BinOp::BitXor => "xor",
            BinOp::Shl => "shl",
            BinOp::Shr => {
                if signed {
                    "ashr"
                } else {
                    "lshr"
                }
            }
            BinOp::Eq => "icmp eq",
            BinOp::Neq => "icmp ne",
            BinOp::Lt => {
                if signed {
                    "icmp slt"
                } else {
                    "icmp ult"
                }
            }
            BinOp::Gt => {
                if signed {
                    "icmp sgt"
                } else {
                    "icmp ugt"
                }
            }
            BinOp::Lte => {
                if signed {
                    "icmp sle"
                } else {
                    "icmp ule"
                }
            }
            BinOp::Gte => {
                if signed {
                    "icmp sge"
                } else {
                    "icmp uge"
                }
            }
            BinOp::And | BinOp::Or => {
                unreachable!("logical operators require short circuit evaluation")
            }
        };
        self.emit(format!("{instruction} {} {lhs}, {rhs}", llvm_ty(ty)))
    }

    // Integer literals take their width from the typed operand, even when
    // the literal appears first. A comparison's result is always i1.
    fn operand_type(&self, left: &Expr, right: &Expr) -> Type {
        let lt = infer_expr_type_llvm(left, &self.var_types, self.env);
        let rt = infer_expr_type_llvm(right, &self.var_types, self.env);
        if matches!(left, Expr::ArrayLit(_)) || matches!(right, Expr::ArrayLit(_)) {
            return crate::core::typechecker::array_comparison_type(left, right, lt, rt)
                .expect("checked comparison");
        }
        if lt == Some(Type::U256) || rt == Some(Type::U256) {
            return Type::U256;
        }
        match (lt, rt) {
            (Some(_), Some(r)) if is_number(left) && !is_number(right) => r,
            (Some(l), Some(_)) if is_number(right) && !is_number(left) => l,
            (Some(l), Some(r)) => promote_types_llvm(&l, &r),
            (Some(t), None) | (None, Some(t)) => t,
            _ => Type::U64,
        }
    }

    fn expr(&mut self, expr: &Expr, expected: &Type) -> String {
        self.expr_mode(expr, expected, false)
    }

    fn expr_mode(&mut self, expr: &Expr, expected: &Type, element: bool) -> String {
        match expr {
            Expr::ArrayLit(xs) if !expr.is_sequence_literal() => self.build_array(xs, expected),
            Expr::StringLit(_) | Expr::ArrayLit(_) => self.literal_sequence(expr, expected),
            Expr::IntLit(n) => n.to_string(),
            Expr::BigIntLit(n) => n.clone(),
            Expr::AddressLit(a) => crate::core::parser::hex_to_decimal(a).expect("parsed address"),
            Expr::Index { .. } => {
                let (name, keys) = expr.map_path().unwrap();
                let ty = self.var_types[name].map_parts().1.clone();
                let val = self.map_access(name, keys, None);
                self.widen(val, &ty, expected)
            }
            Expr::BoolLit(b) => b.to_string(),
            Expr::Ident(name) => {
                // Identifier values must be loaded from their alloca pointer
                let ty = self.var_types.get(name).unwrap_or(expected).clone();
                let slot = self.slot(name);
                let ir = llvm_ty(&ty);
                let value = self.emit(format!("load {ir}, ptr {slot}"));
                if ty.is_sequence() {
                    return self.copy_sequence(&value);
                }
                // An inferred integer local may be narrower than the other operand.
                let from = type_rank_llvm(&ty);
                let to = type_rank_llvm(expected);
                if from == 0 || to == 0 || from == to {
                    return value;
                }
                let cast = if from > to {
                    "trunc"
                } else if is_signed_llvm(&ty) {
                    "sext"
                } else {
                    "zext"
                };
                self.emit(format!("{cast} {ir} {value} to {}", llvm_ty(expected)))
            }
            Expr::BinOp { left, op, right } => {
                if matches!(op, BinOp::And | BinOp::Or) {
                    return self.logical(left, op, right, element);
                }
                let (ty, rhs_ty) = if element {
                    let types = crate::core::typechecker::array_operation(left, op, right, &|x| {
                        infer_expr_type_llvm(x, &self.var_types, self.env)
                    })
                    .expect("checked array operation");
                    (types.left, types.right)
                } else {
                    let ty = if matches!(
                        op,
                        BinOp::Eq | BinOp::Neq | BinOp::Lt | BinOp::Gt | BinOp::Lte | BinOp::Gte
                    ) {
                        self.operand_type(left, right)
                    } else {
                        expected.clone()
                    };
                    (ty.clone(), ty)
                };
                let lhs = self.expr_mode(left, &ty, element);
                let mut rhs = self.expr_mode(right, &rhs_ty, element);
                if matches!(op, BinOp::Shl | BinOp::Shr) && rhs_ty != ty {
                    // Saturate while all bits of the original count are still available.
                    let width = ty.word_bits().unwrap();
                    if rhs_ty.word_bits().unwrap() > width {
                        let ir = llvm_ty(&rhs_ty);
                        let large = self.emit(format!("icmp uge {ir} {rhs},{width}"));
                        rhs = self.emit(format!("select i1 {large},{ir} {width},{ir} {rhs}"));
                    }
                    rhs = self.widen(rhs, &rhs_ty, &ty);
                }
                if ty.is_sequence() {
                    let eq = self.equal_sequences(&lhs, &rhs);
                    self.drop_sequence(&lhs);
                    self.drop_sequence(&rhs);
                    if *op == BinOp::Neq {
                        self.emit(format!("xor i1 {eq},true"))
                    } else {
                        eq
                    }
                } else if element {
                    self.element_binary(op, &ty, &lhs, &rhs)
                } else {
                    self.binary(op, &ty, &lhs, &rhs)
                }
            }
            Expr::UnaryOp { op, operand } => {
                let value = self.expr_mode(operand, expected, element);
                match op {
                    UnaryOp::Neg => self.emit(format!("sub {} 0, {value}", llvm_ty(expected))),
                    UnaryOp::Not => self.emit(format!("xor i1 {value}, true")),
                }
            }
            Expr::FnCall { name, args } => {
                // Both the literal argument widths and the return type belong to
                // the declared signature, independent of the enclosing expression.
                let f = &self.env.functions[name];
                let ret = llvm_ty(&f.return_type.clone().unwrap_or(Type::Unit));
                let mut values = Vec::new();
                let mut temps = Vec::new();
                for (arg, param) in args.iter().zip(&f.params) {
                    let value = self.expr(arg, &param.ty);
                    if param.ty.is_sequence() {
                        temps.push(value.clone());
                    }
                    values.push(format!("{} {value}", llvm_ty(&param.ty)));
                }
                let ty = f.return_type.clone().unwrap_or(Type::Unit);
                let result = self.emit(format!("call {ret} @{name}({})", values.join(", ")));
                for tmp in temps {
                    self.drop_sequence(&tmp);
                }
                self.widen(result, &ty, expected)
            }
            Expr::FieldAccess { object, field } => {
                // Simplified getelementptr simulation
                let obj = match &**object {
                    Expr::Ident(n) => n.as_str(),
                    _ => "unknown",
                };
                self.out
                    .push_str(&format!("  ; getelementptr simulation for {obj}.{field}\n"));
                self.emit(format!("load {}, ptr %_{obj}_{field}", llvm_ty(expected)))
            }
            Expr::Alloc { arena, value } => {
                let name = match &**arena {
                    Expr::Ident(n) => n.as_str(),
                    _ => "unknown",
                };
                let offset = *self.arena_offsets.get(name).unwrap_or(&0);
                let ty =
                    infer_expr_type_llvm(value, &self.var_types, self.env).unwrap_or(Type::U64);
                let size = llvm_type_size(&ty, self.struct_sizes);
                let aligned_size = (size + 7) & !7;
                self.arena_offsets
                    .insert(name.into(), offset + aligned_size);
                let val = self.expr(value, &ty);
                let slot = self.slot(name);
                let ptr = self.emit(format!("getelementptr i8, ptr {slot}, i32 {offset}"));
                self.out
                    .push_str(&format!("  store {} {val}, ptr {ptr}\n", llvm_ty(&ty)));
                ptr
            }
            _ => "0".to_owned(), // Remaining edge cases
        }
    }
}

fn is_number(expr: &Expr) -> bool {
    match expr {
        Expr::IntLit(_) | Expr::BigIntLit(_) | Expr::HexLit(_) => true,
        Expr::UnaryOp {
            op: UnaryOp::Neg,
            operand,
        } => is_number(operand),
        _ => false,
    }
}

fn llvm_ty(ty: &Type) -> String {
    match ty {
        Type::U64 | Type::I64 => "i64".into(),
        Type::U128 | Type::I128 => "i128".into(),
        Type::U256 => "i256".into(),
        Type::U32 | Type::I32 => "i32".into(),
        Type::U16 | Type::I16 => "i16".into(),
        Type::U8 | Type::I8 => "i8".into(),
        Type::Bool => "i1".into(),
        Type::Unit => "void".into(),
        Type::Wallet | Type::TxHash => "i256".into(),
        Type::Signature => "ptr".into(),
        Type::Gas => "i64".into(),
        Type::Arena(size) => format!("[{} x i8]", size),
        Type::Named(name) => {
            if name.starts_with('*') {
                "ptr".into()
            } else {
                format!("%{}", name)
            }
        }
        Type::Array(_) | Type::String => "%anvil.seq".into(),
        Type::Map(_, _) => "ptr".into(),
        Type::Address => "i160".into(),

        _ => "i64".into(),
    }
}

fn calculate_llvm_struct_sizes(program: &Program) -> HashMap<String, usize> {
    let mut sizes = HashMap::new();
    let mut pending: Vec<&StructDef> = program
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Struct(s) => Some(s),
            _ => None,
        })
        .collect();

    // Fixed-point iteration
    let mut progress = true;
    while progress && !pending.is_empty() {
        progress = false;
        let mut next_pending = Vec::new();
        for s in pending {
            let mut size = 0;
            let mut resolved = true;
            for f in &s.fields {
                if let Some(f_size) = type_size_helper_llvm(&f.ty, &sizes) {
                    size += f_size;
                } else {
                    resolved = false;
                    break;
                }
            }
            if resolved {
                sizes.insert(s.name.clone(), size);
                progress = true;
            } else {
                next_pending.push(s);
            }
        }
        pending = next_pending;
    }
    sizes
}

fn type_size_helper_llvm(ty: &Type, struct_sizes: &HashMap<String, usize>) -> Option<usize> {
    match ty {
        Type::U8 | Type::I8 | Type::Bool | Type::Unit => Some(1),
        Type::U16 | Type::I16 => Some(2),
        Type::U32 | Type::I32 => Some(4),
        Type::U64 | Type::I64 | Type::Gas => Some(8),
        Type::U128 | Type::I128 => Some(16),
        Type::U256 | Type::Wallet | Type::TxHash => Some(32),
        Type::Address => Some(20),
        Type::Signature => Some(65),
        Type::Named(name) => {
            if name.starts_with('*') {
                Some(8)
            } else {
                struct_sizes.get(name).cloned()
            }
        }
        _ => None,
    }
}

fn llvm_type_size(ty: &Type, struct_sizes: &HashMap<String, usize>) -> usize {
    match ty {
        Type::U8 | Type::I8 | Type::Bool | Type::Unit => 1,
        Type::U16 | Type::I16 => 2,
        Type::U32 | Type::I32 => 4,
        Type::U64 | Type::I64 | Type::Gas => 8,
        Type::U128 | Type::I128 => 16,
        Type::U256 | Type::Wallet | Type::TxHash => 32,
        Type::Address => 20,
        Type::Signature => 65,
        Type::Named(name) => {
            if name.starts_with('*') {
                8
            } else {
                struct_sizes.get(name).cloned().unwrap_or(8)
            }
        }
        _ => 8,
    }
}

pub(super) fn infer_expr_type_llvm(
    expr: &Expr,
    var_types: &HashMap<String, Type>,
    env: &TypeEnv,
) -> Option<Type> {
    match expr {
        Expr::IntLit(n) => {
            if *n >= 0 && *n <= 255 {
                Some(Type::U8)
            } else if *n >= 0 && *n <= 65535 {
                Some(Type::U16)
            } else if *n >= 0 && *n <= 4294967295 {
                Some(Type::U32)
            } else if *n >= 0 && *n <= u64::MAX as i128 {
                Some(Type::U64)
            } else if *n >= 0 {
                Some(Type::U128)
            } else if *n >= i64::MIN as i128 {
                Some(Type::I64)
            } else {
                Some(Type::I128)
            }
        }
        Expr::BigIntLit(_) | Expr::HexLit(_) => Some(Type::U256),
        Expr::BoolLit(_) => Some(Type::Bool),
        Expr::ArrayLit(xs) => {
            crate::core::typechecker::array_type(xs, &|e| infer_expr_type_llvm(e, var_types, env))
        }
        Expr::StringLit(_) => Some(Type::String),
        Expr::AddressLit(_) => Some(Type::Address),
        Expr::Ident(name) => var_types.get(name.trim()).cloned(),
        Expr::Index { object, .. } => match infer_expr_type_llvm(object, var_types, env)? {
            Type::Map(_, v) => Some(*v),
            _ => None,
        },
        Expr::FnCall { name, .. } => env.functions.get(name)?.return_type.clone(),
        Expr::BinOp { left, op, right } => match op {
            BinOp::Eq
            | BinOp::Neq
            | BinOp::Lt
            | BinOp::Gt
            | BinOp::Lte
            | BinOp::Gte
            | BinOp::And
            | BinOp::Or => Some(Type::Bool),
            _ => {
                if is_number(left) && !is_number(right) {
                    return infer_expr_type_llvm(right, var_types, env);
                }
                if is_number(right) && !is_number(left) {
                    return infer_expr_type_llvm(left, var_types, env);
                }
                let lt = infer_expr_type_llvm(left, var_types, env);
                let rt = infer_expr_type_llvm(right, var_types, env);
                match (lt, rt) {
                    (Some(l), Some(r)) => Some(promote_types_llvm(&l, &r)),
                    (Some(t), None) | (None, Some(t)) => Some(t),
                    _ => None,
                }
            }
        },
        Expr::UnaryOp { op, operand } => match op {
            UnaryOp::Not => Some(Type::Bool),
            UnaryOp::Neg => {
                let inner = infer_expr_type_llvm(operand, var_types, env)?;
                if is_signed_llvm(&inner) {
                    Some(inner)
                } else {
                    Some(Type::I64)
                }
            }
        },
        Expr::Alloc { arena, value } => {
            let arena_ty = infer_expr_type_llvm(arena, var_types, env);
            match arena_ty {
                Some(Type::Arena(_)) => {
                    let val_ty = infer_expr_type_llvm(value, var_types, env)?;
                    Some(Type::Named(format!("*{}", format_type_llvm(&val_ty))))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn promote_types_llvm(a: &Type, b: &Type) -> Type {
    let ra = type_rank_llvm(a);
    let rb = type_rank_llvm(b);
    if ra >= rb { a.clone() } else { b.clone() }
}

fn type_rank_llvm(ty: &Type) -> u32 {
    match ty {
        Type::U8 | Type::I8 => 1,
        Type::U16 | Type::I16 => 2,
        Type::U32 | Type::I32 => 3,
        Type::U64 | Type::I64 | Type::Gas => 4,
        Type::U128 | Type::I128 => 5,
        Type::U256 => 6,
        _ => 0,
    }
}

fn is_signed_llvm(ty: &Type) -> bool {
    matches!(
        ty,
        Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::I128
    )
}

fn format_type_llvm(ty: &Type) -> String {
    match ty {
        Type::U8 => "u8".into(),
        Type::U16 => "u16".into(),
        Type::U32 => "u32".into(),
        Type::U64 => "u64".into(),
        Type::U128 => "u128".into(),
        Type::U256 => "u256".into(),
        Type::I8 => "i8".into(),
        Type::I16 => "i16".into(),
        Type::I32 => "i32".into(),
        Type::I64 => "i64".into(),
        Type::I128 => "i128".into(),
        Type::Bool => "bool".into(),
        Type::Address => "Address".into(),
        Type::String => "String".into(),
        Type::Unit => "()".into(),
        Type::Wallet => "Wallet".into(),
        Type::Signature => "Signature".into(),
        Type::TxHash => "TxHash".into(),
        Type::Gas => "Gas".into(),
        Type::Array(t) => format!("[{}]", format_type_llvm(t)),
        Type::Map(k, v) => format!("Map<{}, {}>", format_type_llvm(k), format_type_llvm(v)),
        Type::Option(t) => format!("Option<{}>", format_type_llvm(t)),
        Type::Result(t, e) => format!("Result<{}, {}>", format_type_llvm(t), format_type_llvm(e)),
        Type::Arena(size) => format!("Arena<{}>", size),
        Type::Named(n) => n.clone(),
    }
}
