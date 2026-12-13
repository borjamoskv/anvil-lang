// ============================================================
// ANVIL TYPE CHECKER — Bidirectional Type Inference
// "Integers have edges. Overflow is not a runtime surprise,
//  it's a compile-time impossibility."
//
// The type checker bridges the gap between mathematical
// abstraction (Z3 Int) and silicon reality (u64 has 2^64 states).
// Every unchecked cast is a thermodynamic lie.
// ============================================================

use crate::core::ast::*;
use crate::core::hott_univalence::InfinityGroupoid;
use colored::Colorize;
use std::collections::HashMap;
use tracing::debug;

/// Type environment: maps variable names to their declared types
#[derive(Debug, Clone)]
pub struct TypeEnv {
    bindings: HashMap<String, Type>,
    scopes: Vec<HashMap<String, Type>>,
    /// Constraints discovered during checking (e.g., "x must be >= 0 for u64")
    pub constraints: Vec<TypeConstraint>,
    /// Errors accumulated during checking
    pub errors: Vec<TypeError>,
    /// Warnings (non-fatal, informational)
    pub warnings: Vec<TypeWarning>,
    pub structs: HashMap<String, StructDef>,
    pub functions: HashMap<String, FnDef>,
    pub constants: HashMap<String, ConstDef>,
    pub sequence_ids: std::collections::BTreeMap<String, u64>,
    pub symbolic_calls: std::collections::BTreeSet<String>,
    mutability: HashMap<String, bool>,
    mutability_scopes: Vec<HashMap<String, bool>>,
    /// C5-REAL: Topological univalence tracker
    pub groupoid: InfinityGroupoid<String>,
}

#[derive(Debug, Clone)]
pub struct TypeConstraint {
    pub var_name: String,
    pub kind: ConstraintKind,
}

#[derive(Debug, Clone)]
pub enum ConstraintKind {
    /// Variable must be >= 0 (unsigned type)
    NonNegative,
    /// Variable must be < 2^bits (bounded unsigned)
    UpperBound { bits: u32 },
    /// Variable must be >= -(2^(bits-1)) and < 2^(bits-1) (signed)
    SignedBound { bits: u32 },
}

#[derive(Debug, Clone)]
pub struct TypeError {
    pub message: String,
    pub location: String,
}

#[derive(Debug, Clone)]
pub struct TypeWarning {
    pub message: String,
    pub location: String,
}

impl TypeEnv {
    pub fn new() -> Self {
        Self {
            bindings: HashMap::new(),
            scopes: Vec::new(),
            constraints: Vec::new(),
            errors: Vec::new(),
            warnings: Vec::new(),
            structs: HashMap::new(),
            functions: HashMap::new(),
            constants: HashMap::new(),
            sequence_ids: Default::default(),
            symbolic_calls: Default::default(),
            mutability: HashMap::new(),
            mutability_scopes: Vec::new(),
            groupoid: InfinityGroupoid::new(),
        }
    }

    fn intern_sequence(&mut self, e: &Expr) {
        let empty = matches!(e,Expr::StringLit(s) if s.is_empty());
        // The verifier only observes equality. Use an injective table over
        // complete literals, reserving zero for the empty value of each type.
        let id = if empty {
            0
        } else {
            self.sequence_ids.len() as u64 + 1
        };
        self.sequence_ids.entry(e.sequence_key()).or_insert(id);
    }

    pub fn bind_mut(&mut self, name: String, ty: Type, is_mut: bool) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.clone(), ty);
        } else {
            self.bindings.insert(name.clone(), ty);
        }
        if let Some(mut_scope) = self.mutability_scopes.last_mut() {
            mut_scope.insert(name, is_mut);
        } else {
            self.mutability.insert(name, is_mut);
        }
    }

    pub fn bind(&mut self, name: String, ty: Type) {
        self.bind_mut(name, ty, false);
    }

    pub fn lookup(&self, name: &str) -> Option<&Type> {
        for scope in self.scopes.iter().rev() {
            if let Some(ty) = scope.get(name) {
                return Some(ty);
            }
        }
        self.bindings.get(name)
    }

    pub fn lookup_mut(&self, name: &str) -> Option<bool> {
        for scope in self.mutability_scopes.iter().rev() {
            if let Some(is_mut) = scope.get(name) {
                return Some(*is_mut);
            }
        }
        self.mutability.get(name).copied()
    }

    fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
        self.mutability_scopes.push(HashMap::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
        self.mutability_scopes.pop();
    }

    /// Register type constraints for Z3 based on the declared type
    fn register_constraints(&mut self, name: &str, ty: &Type) {
        match ty {
            Type::U8 => {
                self.constraints.push(TypeConstraint {
                    var_name: name.to_string(),
                    kind: ConstraintKind::NonNegative,
                });
                self.constraints.push(TypeConstraint {
                    var_name: name.to_string(),
                    kind: ConstraintKind::UpperBound { bits: 8 },
                });
            }
            Type::U16 => {
                self.constraints.push(TypeConstraint {
                    var_name: name.to_string(),
                    kind: ConstraintKind::NonNegative,
                });
                self.constraints.push(TypeConstraint {
                    var_name: name.to_string(),
                    kind: ConstraintKind::UpperBound { bits: 16 },
                });
            }
            Type::U32 => {
                self.constraints.push(TypeConstraint {
                    var_name: name.to_string(),
                    kind: ConstraintKind::NonNegative,
                });
                self.constraints.push(TypeConstraint {
                    var_name: name.to_string(),
                    kind: ConstraintKind::UpperBound { bits: 32 },
                });
            }
            Type::U64 => {
                self.constraints.push(TypeConstraint {
                    var_name: name.to_string(),
                    kind: ConstraintKind::NonNegative,
                });
                self.constraints.push(TypeConstraint {
                    var_name: name.to_string(),
                    kind: ConstraintKind::UpperBound { bits: 64 },
                });
            }
            Type::U128 => {
                self.constraints.push(TypeConstraint {
                    var_name: name.to_string(),
                    kind: ConstraintKind::NonNegative,
                });
                self.constraints.push(TypeConstraint {
                    var_name: name.to_string(),
                    kind: ConstraintKind::UpperBound { bits: 128 },
                });
            }
            Type::U256 => {
                self.constraints.push(TypeConstraint {
                    var_name: name.to_string(),
                    kind: ConstraintKind::NonNegative,
                });
                self.constraints.push(TypeConstraint {
                    var_name: name.to_string(),
                    kind: ConstraintKind::UpperBound { bits: 256 },
                });
            }
            Type::I8 => {
                self.constraints.push(TypeConstraint {
                    var_name: name.to_string(),
                    kind: ConstraintKind::SignedBound { bits: 8 },
                });
            }
            Type::I16 => {
                self.constraints.push(TypeConstraint {
                    var_name: name.to_string(),
                    kind: ConstraintKind::SignedBound { bits: 16 },
                });
            }
            Type::I32 => {
                self.constraints.push(TypeConstraint {
                    var_name: name.to_string(),
                    kind: ConstraintKind::SignedBound { bits: 32 },
                });
            }
            Type::I64 => {
                self.constraints.push(TypeConstraint {
                    var_name: name.to_string(),
                    kind: ConstraintKind::SignedBound { bits: 64 },
                });
            }
            Type::I128 => {
                self.constraints.push(TypeConstraint {
                    var_name: name.to_string(),
                    kind: ConstraintKind::SignedBound { bits: 128 },
                });
            }
            // Bool, Address, String, etc. — no numeric constraints
            // Sovereign on-chain types — mapped to fixed-size byte layouts
            Type::Wallet | Type::TxHash => {
                // 32-byte = 256-bit identifier, treated as u256 for Z3
                self.constraints.push(TypeConstraint {
                    var_name: name.to_string(),
                    kind: ConstraintKind::NonNegative,
                });
                self.constraints.push(TypeConstraint {
                    var_name: name.to_string(),
                    kind: ConstraintKind::UpperBound { bits: 256 },
                });
            }
            Type::Signature => {
                // 65-byte ECDSA signature — no numeric constraints (opaque)
            }
            Type::Gas => {
                // Gas is u64-bounded
                self.constraints.push(TypeConstraint {
                    var_name: name.to_string(),
                    kind: ConstraintKind::NonNegative,
                });
                self.constraints.push(TypeConstraint {
                    var_name: name.to_string(),
                    kind: ConstraintKind::UpperBound { bits: 64 },
                });
            }
            _ => {}
        }
    }
}

impl Default for TypeEnv {
    fn default() -> Self {
        Self::new()
    }
}

/// Check an entire program for type consistency
pub fn check_program(program: &Program) -> TypeEnv {
    let mut env = TypeEnv::new();

    // Collect signatures before bodies so callers may precede their definitions.
    for item in &program.items {
        if let Item::Function(f) = item {
            if env.functions.insert(f.name.clone(), f.clone()).is_some() {
                env.errors.push(TypeError {
                    location: f.name.clone(),
                    message: format!("Duplicate function '{}'", f.name),
                });
            }
        }
    }
    resolve_constants(program, &mut env);
    // Register all struct definitions first
    for item in &program.items {
        if let Item::Struct(s) = item {
            env.structs.insert(s.name.clone(), s.clone());
        }
    }

    for item in &program.items {
        match item {
            Item::Function(f) => check_function(f, &mut env),
            Item::Contract(c) => check_contract(c, &mut env),
            Item::Struct(_) => {} // Struct definitions are type declarations
            Item::Const(_) => {}
            Item::GhostVar(g) => {
                // Ghost variables: bind in proof domain
                check_declared_expr(
                    &g.name,
                    &g.ty,
                    &g.value,
                    &g.name,
                    "Ghost variable",
                    &mut env,
                );
                env.bind(g.name.clone(), g.ty.clone());
                env.register_constraints(&g.name, &g.ty);
            }
        }
    }

    debug!(
        bindings = env.bindings.len(),
        constraints = env.constraints.len(),
        errors = env.errors.len(),
        warnings = env.warnings.len(),
        "Type checking complete"
    );

    env
}

fn check_function(func: &FnDef, env: &mut TypeEnv) {
    env.push_scope();

    // Bind params and register constraints
    let mut names = std::collections::HashSet::new();
    for param in &func.params {
        if !names.insert(&param.name) || env.constants.contains_key(&param.name) {
            env.errors.push(TypeError {
                location: func.name.clone(),
                message: format!("Duplicate parameter or constant binding '{}'", param.name),
            });
        }
        env.bind_mut(param.name.clone(), param.ty.clone(), param.is_mut);
        env.register_constraints(&param.name, &param.ty);
    }

    env.push_scope();
    if let Some(t) = &func.return_type {
        env.bind("result".into(), t.clone());
    }
    for inv in func.assumes.iter().chain(&func.invariants) {
        check_map_terms(&inv.expr, env, &func.name);
    }
    env.pop_scope();
    // Check body statements
    check_block(&func.body, env, &func.name, func.return_type.as_ref());

    // Check for potential overflow in assignments
    check_overflow_safety(func, env);

    // C5-REAL Univalence Hook: Map function invariants to topological paths
    for _inv in &func.invariants {
        env.groupoid.inject_0_cell(format!("inv_{}", func.name));
        env.groupoid
            .establish_1_cell_equivalence(format!("inv_{}", func.name), "True".to_string());
    }

    env.pop_scope();
}

fn check_contract(contract: &ContractDef, env: &mut TypeEnv) {
    env.push_scope();

    // Bind state variables
    let mut fields = std::collections::HashSet::new();
    for sv in &contract.state_vars {
        if !fields.insert(&sv.name) {
            env.errors.push(TypeError {
                location: contract.name.clone(),
                message: format!("Duplicate state field '{}'", sv.name),
            });
        }
        if let Some(default) = &sv.default {
            check_declared_expr(
                &sv.name,
                &sv.ty,
                default,
                &contract.name,
                "State variable",
                env,
            );
        }
        env.bind_mut(sv.name.clone(), sv.ty.clone(), true);
        env.register_constraints(&sv.name, &sv.ty);
    }

    // Check each function
    for func in &contract.functions {
        check_function(func, env);
    }

    // C5-REAL Univalence Hook: Map contract invariants
    for _inv in &contract.invariants {
        check_map_terms(&_inv.expr, env, &contract.name);
        env.groupoid
            .inject_0_cell(format!("contract_inv_{}", contract.name));
        env.groupoid.establish_1_cell_equivalence(
            format!("contract_inv_{}", contract.name),
            "True".to_string(),
        );
    }

    env.pop_scope();
}

// Fold a dependency only after its value and declared bounds are known.
// This gives the solver and both native backends the same immutable value.
fn resolve_constants(program: &Program, env: &mut TypeEnv) {
    let mut pending = Vec::new();
    for item in &program.items {
        if let Item::Const(c) = item {
            if env.lookup(&c.name).is_some() || env.functions.contains_key(&c.name) {
                env.errors.push(TypeError {
                    location: c.name.clone(),
                    message: format!("Duplicate constant '{}'", c.name),
                });
                continue;
            }
            env.bind(c.name.clone(), c.ty.clone());
            pending.push(c);
        }
    }
    while !pending.is_empty() {
        let before = pending.len();
        pending.retain(|c| {
            let resolved = if c.ty == Type::U256 {
                word_constant(&c.value, &env.constants).map(|w| Expr::BigIntLit(w.decimal()))
            } else {
                constant_value(&c.value, &env.constants)
            };
            let Some(value) = resolved else {
                return true;
            };
            if !expr_fits_type(&value, &c.ty) {
                env.errors.push(TypeError {
                    location: c.name.clone(),
                    message: format!("Const '{}' does not fit {}", c.name, format_type(&c.ty)),
                });
            } else {
                env.constants.insert(
                    c.name.clone(),
                    ConstDef {
                        value,
                        ..(*c).clone()
                    },
                );
            }
            false
        });
        if pending.len() == before {
            for c in pending {
                env.errors.push(TypeError {location:c.name.clone(),message:format!("Cannot evaluate constant '{}': unresolved or cyclic dependency, unsupported expression or invalid arithmetic", c.name)});
            }
            break;
        }
    }
}

fn word_constant(e: &Expr, known: &HashMap<String, ConstDef>) -> Option<crate::core::word::U256> {
    use crate::core::word::U256;
    match e {
        Expr::IntLit(n) => Some(U256::from(u128::try_from(*n).ok()?)),
        Expr::BigIntLit(n) => U256::from_decimal(n),
        Expr::Ident(n) => word_constant(&known.get(n)?.value, known),
        Expr::BinOp { left, op, right } => {
            let a = word_constant(left, known)?;
            let b = word_constant(right, known)?;
            Some(match op {
                BinOp::Add => a + b,
                BinOp::Sub => a - b,
                BinOp::Mul => a * b,
                BinOp::Div if b != U256::default() => a / b,
                BinOp::Mod if b != U256::default() => a % b,
                BinOp::BitXor => a ^ b,
                BinOp::BitOr => a | b,
                BinOp::BitAnd => a & b,
                BinOp::Shl => a << b,
                BinOp::Shr => a >> b,
                _ => return None,
            })
        }
        _ => None,
    }
}

pub(crate) fn fold_array_element(mut e: Expr) -> Expr {
    match &mut e {
        Expr::UnaryOp {
            op: UnaryOp::Neg,
            operand,
        } if matches!(operand.as_ref(), Expr::BigIntLit(n) if n==I128_MIN_ABS_DEC) => {
            return Expr::IntLit(i128::MIN);
        }
        Expr::BinOp { left, right, .. } => {
            for arg in [left, right] {
                let child = std::mem::replace(&mut **arg, Expr::IntLit(0));
                **arg = fold_array_element(child);
            }
        }
        Expr::UnaryOp { .. } => {}
        _ => return e,
    }
    // Resolve literal shifts before inferring the width of their siblings.
    // In [n, 1 << 8] the literal 1 alone must not force an eight-bit shift.
    if let Expr::BinOp { left, op, right } = &e {
        if matches!(op, BinOp::Shl | BinOp::Shr | BinOp::Div | BinOp::Mod) {
            if let Some(n) = word_constant(&e, &HashMap::new()) {
                let digits = n.decimal();
                return digits
                    .parse()
                    .map(Expr::IntLit)
                    .unwrap_or(Expr::BigIntLit(digits));
            }
        }
        if let (Expr::IntLit(x), BinOp::Shl | BinOp::Shr, Expr::IntLit(y)) = (&**left, op, &**right)
        {
            let count = u32::try_from(*y).unwrap_or(u32::MAX);
            return Expr::IntLit(if *op == BinOp::Shl {
                x.checked_shl(count).unwrap_or(0)
            } else {
                x.checked_shr(count).unwrap_or(if *x < 0 { -1 } else { 0 })
            });
        }
    }
    constant_value(&e, &HashMap::new()).unwrap_or(e)
}

fn constant_value(e: &Expr, known: &HashMap<String, ConstDef>) -> Option<Expr> {
    match e {
        Expr::IntLit(_) | Expr::BigIntLit(_) | Expr::BoolLit(_) => Some(e.clone()),
        Expr::Ident(n) => known.get(n).map(|c| c.value.clone()),
        Expr::UnaryOp { op, operand } => match (op, constant_value(operand, known)?) {
            (UnaryOp::Neg, Expr::IntLit(n)) => Some(Expr::IntLit(n.checked_neg()?)),
            (UnaryOp::Not, Expr::BoolLit(b)) => Some(Expr::BoolLit(!b)),
            _ => None,
        },
        Expr::BinOp { left, op, right } => {
            let (Expr::IntLit(a), Expr::IntLit(b)) =
                (constant_value(left, known)?, constant_value(right, known)?)
            else {
                return None;
            };
            let n = match op {
                BinOp::Add => a.checked_add(b)?,
                BinOp::Sub => a.checked_sub(b)?,
                BinOp::Mul => a.checked_mul(b)?,
                BinOp::Div => a.checked_div(b)?,
                BinOp::Mod => a.checked_rem(b)?,
                BinOp::BitAnd => a & b,
                BinOp::BitOr => a | b,
                BinOp::BitXor => a ^ b,
                _ => return None,
            };
            Some(Expr::IntLit(n))
        }
        _ => None,
    }
}

fn check_block(block: &Block, env: &mut TypeEnv, fn_name: &str, expected_return: Option<&Type>) {
    env.push_scope();

    for stmt in &block.stmts {
        if let Stmt::Let {
            name,
            ty: Some(ty @ Type::Map(_, _)),
            is_mut,
            value,
        } = stmt
        {
            if !value.empty_map() || env.lookup(name).is_some() {
                env.errors.push(TypeError {
                    location: fn_name.into(),
                    message: format!(
                        "Map '{name}' requires a fresh binding initialized with Map()"
                    ),
                });
            }
            env.bind_mut(name.clone(), ty.clone(), *is_mut);
            continue;
        }
        // Check arguments before a local declaration shadows its initializer.
        check_stmt_exprs(stmt, env, fn_name);
        match stmt {
            Stmt::Let {
                name,
                ty,
                is_mut,
                value,
                ..
            } => {
                if let Some(undefined) = undefined_ident(value, env) {
                    env.errors.push(TypeError {
                        message: format!("Use of undefined variable '{}'", undefined),
                        location: fn_name.to_string(),
                    });
                }
                if let Some(declared) = ty {
                    check_declared_expr(name, declared, value, fn_name, "let", env);
                    env.bind_mut(name.clone(), declared.clone(), *is_mut);
                    env.register_constraints(name, declared);
                } else if let Some(ref inferred) = infer_expr_type(value, env) {
                    env.bind_mut(name.clone(), inferred.clone(), *is_mut);
                    env.register_constraints(name, inferred);
                }
            }
            Stmt::Assign { target, value, op } => {
                if let Some(undefined) = undefined_ident(value, env) {
                    env.errors.push(TypeError {
                        message: format!("Use of undefined variable '{}'", undefined),
                        location: fn_name.to_string(),
                    });
                }
                let base_name = match target {
                    LValue::Ident(n) => n.as_str(),
                    LValue::FieldAccess { object, .. } => object.as_str(),
                    LValue::Index { object, .. } => object.as_str(),
                };
                let target_ty = env.lookup(base_name).cloned();
                match &target_ty {
                    None => env.errors.push(TypeError {
                        message: format!("Assignment to undefined variable '{}'", base_name),
                        location: fn_name.to_string(),
                    }),
                    Some(tt) => {
                        if let LValue::Ident(name) = target {
                            if tt.is_sequence() && *op != AssignOp::Assign {
                                env.errors.push(TypeError {
                                    message: "Sequences only support plain assignment".into(),
                                    location: fn_name.into(),
                                });
                            }
                            check_declared_expr(name, tt, value, fn_name, "Assignment", env);
                        } else if let LValue::Index { object, indices } = target {
                            if let Some(item) =
                                check_indices(object, indices.iter().collect(), env, fn_name)
                            {
                                if *op != AssignOp::Assign
                                    && !is_signed(&item)
                                    && !is_unsigned(&item)
                                {
                                    env.errors.push(TypeError {
                                        location: fn_name.into(),
                                        message: "Compound assignment requires numeric map values"
                                            .into(),
                                    });
                                }
                                check_declared_expr(
                                    object,
                                    &item,
                                    value,
                                    fn_name,
                                    "Map value",
                                    env,
                                );
                            }
                        }
                        if let Some(is_mut) = env.lookup_mut(base_name) {
                            if !is_mut {
                                env.errors.push(TypeError {
                                    message: format!(
                                        "Cannot assign to immutable variable '{}'",
                                        base_name
                                    ),
                                    location: fn_name.to_string(),
                                });
                            }
                        }
                    }
                }
            }
            Stmt::Return(Some(expr)) => {
                if let Some(undefined) = undefined_ident(expr, env) {
                    env.errors.push(TypeError {
                        message: format!("Use of undefined variable '{}'", undefined),
                        location: fn_name.to_string(),
                    });
                }
                if let Some(expected) = expected_return {
                    check_declared_expr(fn_name, expected, expr, fn_name, "Return", env);
                } else {
                    env.errors.push(TypeError {
                        location: fn_name.into(),
                        message: "Cannot return a value from a unit function".into(),
                    });
                }
            }
            Stmt::Ghost {
                name, ty, value, ..
            } => {
                // Ghost variables: bind in proof domain only
                if let Some(undefined) = undefined_ident(value, env) {
                    env.errors.push(TypeError {
                        message: format!("Use of undefined variable '{}'", undefined),
                        location: fn_name.to_string(),
                    });
                }
                check_declared_expr(name, ty, value, fn_name, "Ghost variable", env);
                env.bind(name.clone(), ty.clone());
                env.register_constraints(name, ty);
            }
            Stmt::Emit { .. } => {
                // Emit statements are passthrough for type checking
            }
            Stmt::Assert { condition, .. } => {
                check_bool_expr(condition, env, fn_name, "assert condition");

                // C5-REAL Univalence Hook:
                // In an advanced HoTT configuration, this asserts that
                // condition is topologically equivalent to true.
                env.groupoid.inject_0_cell(format!("assert_{}", fn_name));
                env.groupoid.establish_1_cell_equivalence(
                    format!("assert_{}", fn_name),
                    "True".to_string(),
                );
            }
            Stmt::If {
                condition,
                then_block,
                else_block,
            } => {
                check_bool_expr(condition, env, fn_name, "if condition");
                check_block(then_block, env, fn_name, expected_return);
                if let Some(else_block) = else_block {
                    check_block(else_block, env, fn_name, expected_return);
                }
            }
            Stmt::While {
                condition,
                body,
                invariants,
            } => {
                for inv in invariants {
                    check_map_terms(&inv.expr, env, fn_name);
                }
                check_bool_expr(condition, env, fn_name, "while condition");
                check_block(body, env, fn_name, expected_return);
            }
            _ => {}
        }
    }

    env.pop_scope();
}

fn check_bool_expr(expr: &Expr, env: &mut TypeEnv, fn_name: &str, label: &str) {
    if let Some(undefined) = undefined_ident(expr, env) {
        env.errors.push(TypeError {
            message: format!("Use of undefined variable '{}'", undefined),
            location: fn_name.to_string(),
        });
        return;
    }
    if let Some(ty) = infer_expr_type(expr, env) {
        if !types_compatible(&ty, &Type::Bool) {
            env.errors.push(TypeError {
                message: format!("{} must be bool, got {}", label, format_type(&ty)),
                location: fn_name.to_string(),
            });
        }
    }
}

fn check_declared_expr(
    name: &str,
    expected: &Type,
    expr: &Expr,
    location: &str,
    label: &str,
    env: &mut TypeEnv,
) {
    if expr_fits_type(expr, expected) {
        return;
    }

    if let Some(actual) = infer_expr_type(expr, env) {
        if types_compatible(&actual, expected) {
            return;
        }
        env.errors.push(TypeError {
            message: format!(
                "{} '{}' declared as {} but initialized with {}",
                label,
                name,
                format_type(expected),
                format_type(&actual)
            ),
            location: location.to_string(),
        });
    } else {
        if expr_contains_fncall(expr) {
            return;
        }
        env.errors.push(TypeError {
            message: format!(
                "{} '{}' declared as {} but initialized with incompatible expression",
                label,
                name,
                format_type(expected)
            ),
            location: location.to_string(),
        });
    }
}

fn expr_contains_fncall(expr: &Expr) -> bool {
    match expr {
        Expr::FnCall { .. } => true,
        Expr::BinOp { left, right, .. } => {
            expr_contains_fncall(left) || expr_contains_fncall(right)
        }
        Expr::UnaryOp { operand, .. } => expr_contains_fncall(operand),
        Expr::MethodCall { object, args, .. } => {
            expr_contains_fncall(object) || args.iter().any(expr_contains_fncall)
        }
        Expr::FieldAccess { object, .. } => expr_contains_fncall(object),
        Expr::Index { object, index } => {
            expr_contains_fncall(object) || expr_contains_fncall(index)
        }
        Expr::If {
            condition,
            then_block,
            else_block,
        } => {
            expr_contains_fncall(condition)
                || block_contains_fncall(then_block)
                || else_block.as_ref().is_some_and(block_contains_fncall)
        }
        Expr::Block(block) => block_contains_fncall(block),
        Expr::Alloc { arena, value } => expr_contains_fncall(arena) || expr_contains_fncall(value),
        _ => false,
    }
}

fn block_contains_fncall(block: &Block) -> bool {
    block.stmts.iter().any(|stmt| match stmt {
        Stmt::Let { value, .. } | Stmt::Assign { value, .. } | Stmt::Ghost { value, .. } => {
            expr_contains_fncall(value)
        }
        Stmt::Return(Some(expr))
        | Stmt::Assert {
            condition: expr, ..
        } => expr_contains_fncall(expr),
        Stmt::If {
            condition,
            then_block,
            else_block,
        } => {
            expr_contains_fncall(condition)
                || block_contains_fncall(then_block)
                || else_block.as_ref().is_some_and(block_contains_fncall)
        }
        Stmt::While {
            condition, body, ..
        } => expr_contains_fncall(condition) || block_contains_fncall(body),
        Stmt::Emit { args, .. } => args.iter().any(expr_contains_fncall),
        Stmt::Expr(expr) => expr_contains_fncall(expr),
        _ => false,
    })
}

fn undefined_ident(expr: &Expr, env: &TypeEnv) -> Option<String> {
    match expr {
        Expr::ArrayLit(xs) => xs.iter().find_map(|x| undefined_ident(x, env)),
        Expr::Ident(name) => env.lookup(name).is_none().then(|| name.clone()),
        Expr::BinOp { left, right, .. } => {
            undefined_ident(left, env).or_else(|| undefined_ident(right, env))
        }
        Expr::UnaryOp { operand, .. } => undefined_ident(operand, env),
        Expr::FnCall { args, .. } => args.iter().find_map(|arg| undefined_ident(arg, env)),
        Expr::MethodCall { object, args, .. } => undefined_ident(object, env)
            .or_else(|| args.iter().find_map(|arg| undefined_ident(arg, env))),
        Expr::FieldAccess { object, .. } => undefined_ident(object, env),
        Expr::Index { object, index } => {
            undefined_ident(object, env).or_else(|| undefined_ident(index, env))
        }
        Expr::If {
            condition,
            then_block,
            else_block,
        } => undefined_ident(condition, env)
            .or_else(|| undefined_ident_in_block(then_block, env))
            .or_else(|| {
                else_block
                    .as_ref()
                    .and_then(|block| undefined_ident_in_block(block, env))
            }),
        Expr::Block(block) => undefined_ident_in_block(block, env),
        Expr::Alloc { arena, value } => {
            undefined_ident(arena, env).or_else(|| undefined_ident(value, env))
        }
        _ => None,
    }
}

fn undefined_ident_in_block(block: &Block, env: &TypeEnv) -> Option<String> {
    block.stmts.iter().find_map(|stmt| match stmt {
        Stmt::Let { value, .. } | Stmt::Assign { value, .. } | Stmt::Ghost { value, .. } => {
            undefined_ident(value, env)
        }
        Stmt::Return(Some(expr))
        | Stmt::Assert {
            condition: expr, ..
        } => undefined_ident(expr, env),
        Stmt::If {
            condition,
            then_block,
            else_block,
        } => undefined_ident(condition, env)
            .or_else(|| undefined_ident_in_block(then_block, env))
            .or_else(|| {
                else_block
                    .as_ref()
                    .and_then(|block| undefined_ident_in_block(block, env))
            }),
        Stmt::While {
            condition, body, ..
        } => undefined_ident(condition, env).or_else(|| undefined_ident_in_block(body, env)),
        _ => None,
    })
}

const U256_MAX_DEC: &str =
    "115792089237316195423570985008687907853269984665640564039457584007913129639935";
const I128_MIN_ABS_DEC: &str = "170141183460469231731687303715884105728";

fn decimal_pow2(exp: u32) -> String {
    let mut digits = vec![1u8];
    for _ in 0..exp {
        let mut carry = 0u8;
        for digit in &mut digits {
            let doubled = *digit * 2 + carry;
            *digit = doubled % 10;
            carry = doubled / 10;
        }
        if carry > 0 {
            digits.push(carry);
        }
    }
    digits.iter().rev().map(|d| char::from(b'0' + *d)).collect()
}

fn decimal_minus_one(value: &str) -> String {
    let mut digits: Vec<u8> = value.bytes().rev().map(|b| b - b'0').collect();
    for digit in &mut digits {
        if *digit > 0 {
            *digit -= 1;
            break;
        }
        *digit = 9;
    }
    while digits.len() > 1 && digits.last() == Some(&0) {
        digits.pop();
    }
    digits.iter().rev().map(|d| char::from(b'0' + *d)).collect()
}

fn canonical_decimal(s: &str) -> String {
    let trimmed = s.trim_start_matches('0');
    if trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

fn decimal_lte(a: &str, b: &str) -> bool {
    let a = canonical_decimal(a);
    let b = canonical_decimal(b);
    a.len() < b.len() || (a.len() == b.len() && a <= b)
}

fn literal_decimal_value(expr: &Expr) -> Option<(bool, String)> {
    match expr {
        Expr::IntLit(n) if *n < 0 => Some((true, n.unsigned_abs().to_string())),
        Expr::IntLit(n) => Some((false, n.to_string())),
        Expr::BigIntLit(n) => Some((false, canonical_decimal(n))),
        Expr::UnaryOp {
            op: UnaryOp::Neg,
            operand,
        } => {
            let (negative, magnitude) = literal_decimal_value(operand)?;
            if magnitude == "0" {
                Some((false, magnitude))
            } else {
                Some((!negative, magnitude))
            }
        }
        _ => None,
    }
}

fn unsigned_bits(ty: &Type) -> Option<u32> {
    match ty {
        Type::U8 => Some(8),
        Type::U16 => Some(16),
        Type::U32 => Some(32),
        Type::U64 | Type::Gas => Some(64),
        Type::U128 => Some(128),
        Type::U256 | Type::Wallet | Type::TxHash => Some(256),
        _ => None,
    }
}

fn signed_bits(ty: &Type) -> Option<u32> {
    match ty {
        Type::I8 => Some(8),
        Type::I16 => Some(16),
        Type::I32 => Some(32),
        Type::I64 => Some(64),
        Type::I128 => Some(128),
        _ => None,
    }
}

// Infer a single element type in all three consumers. A variable fixes
// its width. Literals can adapt to that width if every value fits.
pub(crate) fn array_type(elements: &[Expr], infer: &dyn Fn(&Expr) -> Option<Type>) -> Option<Type> {
    let Some(first) = elements.iter().find(|x| !x.is_sequence_literal()) else {
        return array_literal_type(elements);
    };
    let ty = array_element_type(first, infer)?;
    if !ty.is_map_atom()
        || !elements.iter().all(|x| {
            expr_fits_type(x, &ty)
                || (!x.is_sequence_literal() && array_element_type(x, infer).as_ref() == Some(&ty))
        })
    {
        return None;
    }
    Some(Type::Array(Box::new(ty)))
}

pub(crate) fn array_comparison_type(
    left: &Expr,
    right: &Expr,
    lt: Option<Type>,
    rt: Option<Type>,
) -> Option<Type> {
    if let Some(ty) = &rt {
        if expr_fits_type(left, ty) {
            return rt;
        }
    }
    if matches!(right, Expr::ArrayLit(_)) {
        lt
    } else {
        rt
    }
}

// Keep operand widths separate from the result. Comparisons produce bool,
// and a shift count must be checked before narrowing it to the left width.
pub(crate) struct ArrayOperation {
    pub left: Type,
    pub right: Type,
    pub result: Type,
}

pub(crate) fn array_operation(
    left: &Expr,
    op: &BinOp,
    right: &Expr,
    infer: &dyn Fn(&Expr) -> Option<Type>,
) -> Option<ArrayOperation> {
    let numeric = |t: &Type| is_unsigned(t) || is_signed(t);
    if matches!(op, BinOp::Shl | BinOp::Shr) {
        let count = array_element_type(right, infer)?;
        let ty = if !right.is_sequence_literal() && expr_fits_type(left, &count) {
            count.clone()
        } else {
            array_element_type(left, infer)?
        };
        return (numeric(&ty) && numeric(&count)).then(|| ArrayOperation {
            left: ty.clone(),
            right: count,
            result: ty,
        });
    }
    let ty = if left.is_sequence_literal() && right.is_sequence_literal() {
        let Type::Array(inner) = array_literal_type(&[left.clone(), right.clone()])? else {
            return None;
        };
        *inner
    } else {
        let (typed, other) = if left.is_sequence_literal() {
            (right, left)
        } else {
            (left, right)
        };
        let ty = array_element_type(typed, infer)?;
        if !expr_fits_type(other, &ty) && array_element_type(other, infer)? != ty {
            return None;
        }
        ty
    };
    let result = match op {
        BinOp::And | BinOp::Or if ty == Type::Bool => Type::Bool,
        BinOp::Eq | BinOp::Neq if ty.is_map_atom() => Type::Bool,
        BinOp::Lt | BinOp::Lte | BinOp::Gt | BinOp::Gte if numeric(&ty) => Type::Bool,
        BinOp::Add
        | BinOp::Sub
        | BinOp::Mul
        | BinOp::Div
        | BinOp::Mod
        | BinOp::BitXor
        | BinOp::BitAnd
        | BinOp::BitOr
            if numeric(&ty) =>
        {
            ty.clone()
        }
        _ => return None,
    };
    Some(ArrayOperation {
        left: ty.clone(),
        right: ty,
        result,
    })
}

pub(crate) fn array_element_type(e: &Expr, infer: &dyn Fn(&Expr) -> Option<Type>) -> Option<Type> {
    match e {
        Expr::ArrayLit(xs) => array_type(xs, infer),
        Expr::Ident(_) | Expr::Index { .. } | Expr::FnCall { .. } => infer(e),
        Expr::UnaryOp { op, operand } => {
            let ty = array_element_type(operand, infer)?;
            match op {
                UnaryOp::Not if ty == Type::Bool => Some(ty),
                UnaryOp::Neg if is_signed(&ty) => Some(ty),
                _ => None,
            }
        }
        Expr::BinOp { left, op, right } => Some(array_operation(left, op, right, infer)?.result),
        _ if e.is_sequence_literal() => {
            let Type::Array(inner) = array_literal_type(std::slice::from_ref(e))? else {
                return None;
            };
            Some(*inner)
        }
        _ => None,
    }
}

fn array_literal_type(elements: &[Expr]) -> Option<Type> {
    let ty = if elements.is_empty() {
        Type::U8
    } else if let Some(ty) = [
        Type::U8,
        Type::U16,
        Type::U32,
        Type::U64,
        Type::U128,
        Type::U256,
        Type::I8,
        Type::I16,
        Type::I32,
        Type::I64,
        Type::I128,
        Type::Bool,
        Type::String,
        Type::Address,
    ]
    .into_iter()
    .find(|ty| elements.iter().all(|v| expr_fits_type(v, ty)))
    {
        ty
    } else {
        elements
            .iter()
            .filter_map(|v| {
                if let Expr::ArrayLit(xs) = v {
                    array_literal_type(xs)
                } else {
                    None
                }
            })
            .find(|ty| elements.iter().all(|v| expr_fits_type(v, ty)))?
    };
    Some(Type::Array(Box::new(ty)))
}

fn expr_fits_type(expr: &Expr, expected: &Type) -> bool {
    if let (Expr::ArrayLit(xs), Type::Array(ty)) = (expr, expected) {
        return ty.is_map_atom() && xs.iter().all(|v| expr_fits_type(v, ty));
    }
    match (expr, expected) {
        (Expr::BoolLit(_), Type::Bool)
        | (Expr::StringLit(_), Type::String)
        | (Expr::AddressLit(_), Type::Address) => return true,
        _ => {}
    }

    let Some((negative, magnitude)) = literal_decimal_value(expr) else {
        return false;
    };

    if let Some(bits) = unsigned_bits(expected) {
        if negative {
            return false;
        }
        let max = if bits == 256 {
            U256_MAX_DEC.to_string()
        } else {
            decimal_minus_one(&decimal_pow2(bits))
        };
        return decimal_lte(&magnitude, &max);
    }

    if let Some(bits) = signed_bits(expected) {
        let min_abs = if bits == 128 {
            I128_MIN_ABS_DEC.to_string()
        } else {
            decimal_pow2(bits - 1)
        };
        if negative {
            return decimal_lte(&magnitude, &min_abs);
        }
        return decimal_lte(&magnitude, &decimal_minus_one(&min_abs));
    }

    false
}

/// Infer the type of an expression from the environment
fn infer_expr_type(expr: &Expr, env: &TypeEnv) -> Option<Type> {
    match expr {
        Expr::IntLit(n) => {
            // Infer minimal type from literal value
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
        Expr::BigIntLit(_) => Some(Type::U256),
        Expr::FloatLit(_) => None, // No float type yet
        Expr::BoolLit(_) => Some(Type::Bool),
        Expr::ArrayLit(xs) => array_type(xs, &|e| infer_expr_type(e, env)),
        Expr::StringLit(_) => Some(Type::String),
        Expr::AddressLit(_) => Some(Type::Address),
        Expr::HexLit(_) => Some(Type::U256),
        Expr::Ident(name) => env.lookup(name.trim_end_matches('\'')).cloned(),
        Expr::Index { object, .. } => match infer_expr_type(object, env)? {
            Type::Map(_, value) => Some(*value),
            _ => None,
        },
        Expr::BinOp { left, op, right } => {
            let lt = infer_expr_type(left, env);
            let rt = infer_expr_type(right, env);
            match op {
                BinOp::Eq
                | BinOp::Neq
                | BinOp::Lt
                | BinOp::Gt
                | BinOp::Lte
                | BinOp::Gte
                | BinOp::And
                | BinOp::Or => Some(Type::Bool),
                _ => {
                    // Arithmetic: promote to wider type
                    match (lt, rt) {
                        (Some(l), Some(r)) => Some(promote_types(&l, &r)),
                        (Some(t), None) | (None, Some(t)) => Some(t),
                        _ => None,
                    }
                }
            }
        }
        Expr::UnaryOp { op, operand } => match op {
            UnaryOp::Not => Some(Type::Bool),
            UnaryOp::Neg => infer_negated_expr_type(operand, env),
        },
        Expr::FnCall { name, .. } => env
            .functions
            .get(name)
            .map(|f| f.return_type.clone().unwrap_or(Type::Unit)),
        Expr::Alloc { arena, value } => {
            let arena_ty = infer_expr_type(arena, env);
            match arena_ty {
                Some(Type::Arena(_)) => infer_expr_type(value, env)
                    .map(|value_ty| Type::Named(format!("*{}", format_type(&value_ty)))),
                _ => None,
            }
        }
        _ => None,
    }
}

fn infer_negated_expr_type(expr: &Expr, env: &TypeEnv) -> Option<Type> {
    match expr {
        Expr::IntLit(n) if *n >= 0 && *n <= 128 => Some(Type::I8),
        Expr::IntLit(n) if *n >= 0 && *n <= 32768 => Some(Type::I16),
        Expr::IntLit(n) if *n >= 0 && *n <= 2147483648 => Some(Type::I32),
        Expr::IntLit(n) if *n >= 0 && *n <= 9223372036854775808_i128 => Some(Type::I64),
        Expr::IntLit(_) => Some(Type::I128),
        Expr::BigIntLit(n) if decimal_lte(n, I128_MIN_ABS_DEC) => Some(Type::I128),
        Expr::BigIntLit(_) => None,
        _ => infer_expr_type(expr, env).filter(is_signed),
    }
}

/// Check for potential overflow in arithmetic operations on unsigned types
fn check_overflow_safety(func: &FnDef, env: &mut TypeEnv) {
    for stmt in &func.body.stmts {
        if let Stmt::Assign { target, op, value } = stmt {
            let target_name = match target {
                LValue::Ident(n) => n.clone(),
                LValue::FieldAccess { object, field } => format!("{}.{}", object, field),
                _ => continue,
            };

            let target_ty = env.lookup(&target_name).cloned();

            // Check SubAssign on unsigned types — potential underflow
            if matches!(op, AssignOp::SubAssign) {
                if let Some(ty) = target_ty.as_ref().filter(|t| is_unsigned(t)) {
                    // Check if the invariants already guard against this
                    let has_guard = func
                        .invariants
                        .iter()
                        .any(|inv| invariant_guards_underflow(&inv.expr, &target_name, value));

                    if !has_guard {
                        env.warnings.push(TypeWarning {
                            message: format!(
                                "Potential underflow: '{} -= ...' on {} without explicit guard. \
                                 Consider adding '{} >= <value>' to where clause.",
                                target_name,
                                format_type(ty),
                                target_name,
                            ),
                            location: func.name.clone(),
                        });
                    }
                }
            }

            // Check AddAssign on unsigned types — potential overflow
            if matches!(op, AssignOp::AddAssign) {
                if let Some(ty) = target_ty.as_ref().filter(|t| is_unsigned(t)) {
                    env.warnings.push(TypeWarning {
                        message: format!(
                            "Potential overflow: '{} += ...' on {}. \
                             Post-state will be bounded by Z3 type constraints.",
                            target_name,
                            format_type(ty),
                        ),
                        location: func.name.clone(),
                    });
                }
            }
        }
    }
}

/// Check if an invariant expression guards against underflow for a given variable
fn invariant_guards_underflow(inv: &InvariantExpr, var_name: &str, _value: &Expr) -> bool {
    match inv {
        InvariantExpr::Comparison { left, op, right } => {
            // Pattern: var >= value (guards underflow)
            match (left.as_ref(), op, right.as_ref()) {
                (
                    InvTerm::Var {
                        name,
                        is_post: false,
                    },
                    CmpOp::Gte,
                    _,
                ) if name == var_name => true,
                (
                    _,
                    CmpOp::Lte,
                    InvTerm::Var {
                        name,
                        is_post: false,
                    },
                ) if name == var_name => true,
                _ => false,
            }
        }
        InvariantExpr::And(a, b) => {
            invariant_guards_underflow(a, var_name, _value)
                || invariant_guards_underflow(b, var_name, _value)
        }
        _ => false,
    }
}

// --- Type utilities ---

fn is_unsigned(ty: &Type) -> bool {
    matches!(
        ty,
        Type::U8 | Type::U16 | Type::U32 | Type::U64 | Type::U128 | Type::U256 | Type::Gas
    )
}

fn types_compatible(got: &Type, expected: &Type) -> bool {
    if got == expected {
        return true;
    }
    // Allow implicit widening: u8 → u16 → u32 → u64 → u128
    let got_rank = type_rank(got);
    let expected_rank = type_rank(expected);
    if got_rank > 0 && expected_rank > 0 {
        // Both are numeric — allow widening
        return got_rank <= expected_rank && same_signedness(got, expected);
    }
    false
}

fn same_signedness(a: &Type, b: &Type) -> bool {
    (is_unsigned(a) && is_unsigned(b)) || (is_signed(a) && is_signed(b))
}

fn is_signed(ty: &Type) -> bool {
    matches!(
        ty,
        Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::I128
    )
}

fn type_rank(ty: &Type) -> u32 {
    match ty {
        Type::U8 | Type::I8 => 1,
        Type::U16 | Type::I16 => 2,
        Type::U32 | Type::I32 => 3,
        Type::U64 | Type::I64 => 4,
        Type::U128 | Type::I128 => 5,
        Type::U256 => 6,
        Type::Bool => 0,
        _ => 0,
    }
}

fn promote_types(a: &Type, b: &Type) -> Type {
    let ra = type_rank(a);
    let rb = type_rank(b);
    if ra >= rb { a.clone() } else { b.clone() }
}

pub fn format_type(ty: &Type) -> String {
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
        Type::Array(t) => format!("[{}]", format_type(t)),
        Type::Map(k, v) => format!("Map<{}, {}>", format_type(k), format_type(v)),
        Type::Option(t) => format!("Option<{}>", format_type(t)),
        Type::Result(t, e) => format!("Result<{}, {}>", format_type(t), format_type(e)),
        Type::Arena(size) => format!("Arena<{}>", size),
        Type::Named(n) => n.clone(),
    }
}

fn type_is_fixed_size(ty: &Type, env: &TypeEnv) -> bool {
    fn check_recursive(
        ty: &Type,
        env: &TypeEnv,
        visited: &mut std::collections::HashSet<String>,
    ) -> bool {
        match ty {
            Type::Array(_)
            | Type::Map(_, _)
            | Type::Option(_)
            | Type::Result(_, _)
            | Type::Arena(_) => false,
            Type::Named(name) => {
                if name.starts_with('*') {
                    return true; // Pointer is always fixed size
                }
                if !visited.insert(name.clone()) {
                    return false; // Loop/Self-referential struct not behind pointer is not fixed-size/invalid
                }
                let is_fixed = if let Some(struct_def) = env.structs.get(name) {
                    struct_def
                        .fields
                        .iter()
                        .all(|field| check_recursive(&field.ty, env, visited))
                } else {
                    true
                };
                visited.remove(name);
                is_fixed
            }
            _ => true,
        }
    }
    let mut visited = std::collections::HashSet::new();
    check_recursive(ty, env, &mut visited)
}

// Never silently truncate a key in a specification to the map's key width.
fn check_map_terms(inv: &InvariantExpr, env: &mut TypeEnv, location: &str) {
    fn term_type(t: &InvTerm, env: &TypeEnv) -> Option<Type> {
        match t {
            InvTerm::Var { name, .. } => env.lookup(name).cloned(),
            InvTerm::Index { object, .. } => Some(env.lookup(object)?.map_parts().1.clone()),
            InvTerm::Sequence(e) => infer_expr_type(e, env),
            _ => None,
        }
    }
    // Type-check both snapshots through the same declared bindings without
    // accepting post-state names in executable code.
    fn binding_names(e: &mut Expr) {
        match e {
            Expr::Ident(n) if n.ends_with('\'') => {
                n.pop();
            }
            Expr::ArrayLit(xs) | Expr::FnCall { args: xs, .. } => {
                xs.iter_mut().for_each(binding_names)
            }
            Expr::BinOp { left, right, .. }
            | Expr::Index {
                object: left,
                index: right,
            } => {
                binding_names(left);
                binding_names(right);
            }
            Expr::UnaryOp { operand, .. } => binding_names(operand),
            _ => {}
        }
    }

    fn term(t: &InvTerm, env: &mut TypeEnv, location: &str) {
        match t {
            InvTerm::Sequence(e) => {
                let mut value = e.clone();
                binding_names(&mut value);
                check_expr(&value, env, location);
            }
            InvTerm::Index {
                object, indices, ..
            } => {
                let ty = env.lookup(object).cloned().unwrap_or(Type::Unit);
                let (keys, _) = ty.map_parts();
                if keys.is_empty() || keys.len() != indices.len() {
                    env.errors.push(TypeError {
                        location: location.into(),
                        message: format!("Invalid map path for '{object}'"),
                    });
                    return;
                }
                for (idx, key) in indices.iter().zip(keys) {
                    term(idx, env, location);
                    let valid = match idx {
                        InvTerm::Sequence(e) => {
                            expr_fits_type(e, key) || infer_expr_type(e, env).as_ref() == Some(key)
                        }
                        _ if key.is_sequence() => term_type(idx, env).as_ref() == Some(key),
                        InvTerm::Literal(n) if *key == Type::Bool => matches!(n, 0 | 1),
                        InvTerm::Literal(n) if *key == Type::Address => *n >= 0,
                        InvTerm::Literal(n) => expr_fits_type(&Expr::IntLit(*n), key),
                        InvTerm::BigLiteral(n) if *key == Type::Address => {
                            decimal_lte(n, &decimal_minus_one(&decimal_pow2(160)))
                        }
                        InvTerm::BigLiteral(n) => expr_fits_type(&Expr::BigIntLit(n.clone()), key),
                        InvTerm::Var { name, .. } => {
                            env.lookup(name).is_none_or(|t| types_compatible(t, key))
                        }
                        _ => true,
                    };
                    if !valid {
                        env.errors.push(TypeError {
                            location: location.into(),
                            message: format!("Invalid {} key for map '{object}'", format_type(key)),
                        });
                    }
                }
            }
            InvTerm::BinOp { left, right, .. } => {
                if [left, right]
                    .iter()
                    .any(|e| term_type(e, env).is_some_and(|t| t.is_sequence()))
                {
                    env.errors.push(TypeError {
                        message: "Arithmetic on sequences is undefined".into(),
                        location: location.into(),
                    });
                }
                term(left, env, location);
                term(right, env, location);
            }
            InvTerm::FnCall { args, .. } => {
                for arg in args {
                    term(arg, env, location);
                }
            }
            _ => {}
        }
    }
    match inv {
        InvariantExpr::Comparison { left, right, op } => {
            let a = term_type(left, env);
            let b = term_type(right, env);
            if a.as_ref().is_some_and(Type::is_sequence)
                || b.as_ref().is_some_and(Type::is_sequence)
            {
                let compatible = matches!((&**left,&b),(InvTerm::Sequence(e),Some(t)) if expr_fits_type(e,t))
                    || matches!((&**right,&a),(InvTerm::Sequence(e),Some(t)) if expr_fits_type(e,t))
                    || a == b;
                if !compatible || !matches!(op, CmpOp::Eq | CmpOp::Neq) {
                    env.errors.push(TypeError {
                        message: "Expected equality of compatible sequence types".into(),
                        location: location.into(),
                    });
                }
            }
            term(left, env, location);
            term(right, env, location);
        }
        InvariantExpr::And(a, b) | InvariantExpr::Or(a, b) => {
            check_map_terms(a, env, location);
            check_map_terms(b, env, location);
        }
        InvariantExpr::Not(a) => check_map_terms(a, env, location),
        InvariantExpr::Forall { domain, body, .. } | InvariantExpr::Exists { domain, body, .. } => {
            if term_type(domain, env).is_some_and(|t| t.is_sequence()) {
                env.errors.push(TypeError {
                    message: "Expected a numeric quantifier bound".into(),
                    location: location.into(),
                });
            }
            term(domain, env, location);
            check_map_terms(body, env, location);
        }
        InvariantExpr::True => {}
    }
}

fn check_indices(
    object: &str,
    indices: Vec<&Expr>,
    env: &mut TypeEnv,
    location: &str,
) -> Option<Type> {
    let ty = env.lookup(object).cloned().unwrap_or(Type::Unit);
    let (keys, leaf) = ty.map_parts();
    if keys.len() != indices.len() || keys.is_empty() {
        env.errors.push(TypeError {
            message: format!(
                "'{object}' expects {} map indices, got {}",
                keys.len(),
                indices.len()
            ),
            location: location.into(),
        });
        return None;
    }
    for (index, key) in indices.into_iter().zip(keys) {
        check_expr(index, env, location);
        if let Some(name) = undefined_ident(index, env) {
            env.errors.push(TypeError {
                message: format!("Undefined map key '{name}'"),
                location: location.into(),
            });
        }
        check_declared_expr(object, key, index, location, "Map key", env);
    }
    Some(leaf.clone())
}

fn check_expr(expr: &Expr, env: &mut TypeEnv, location: &str) {
    match expr {
        Expr::StringLit(_) => env.intern_sequence(expr),
        Expr::ArrayLit(xs) => {
            for x in xs {
                check_expr(x, env, location);
            }
            if infer_expr_type(expr, env).is_none() {
                env.errors.push(TypeError {
                    message:
                        "Expected uniform array elements with a known type and compatible operands"
                            .into(),
                    location: location.into(),
                });
            }
        }
        Expr::Alloc { arena, value } => {
            check_expr(arena, env, location);
            check_expr(value, env, location);

            let arena_ty = infer_expr_type(arena, env);
            match arena_ty {
                Some(Type::Arena(_)) => {
                    if let Some(value_ty) = infer_expr_type(value, env) {
                        if !type_is_fixed_size(&value_ty, env) {
                            env.errors.push(TypeError {
                                message: format!(
                                    "Cannot allocate dynamic type '{}' on Arena",
                                    format_type(&value_ty)
                                ),
                                location: location.to_string(),
                            });
                        }
                    }
                    if let Expr::Ident(arena_name) = &**arena {
                        if let Some(is_mut) = env.lookup_mut(arena_name) {
                            if !is_mut {
                                env.errors.push(TypeError {
                                    message: format!(
                                        "Cannot allocate on immutable Arena '{}'",
                                        arena_name
                                    ),
                                    location: location.to_string(),
                                });
                            }
                        }
                    }
                }
                Some(other) => {
                    env.errors.push(TypeError {
                        message: format!(
                            "Allocation source must be an Arena, got '{}'",
                            format_type(&other)
                        ),
                        location: location.to_string(),
                    });
                }
                None => {
                    env.errors.push(TypeError {
                        message: "Allocation source must be an Arena".to_string(),
                        location: location.to_string(),
                    });
                }
            }
        }
        Expr::BinOp { left, op, right } => {
            check_expr(left, env, location);
            check_expr(right, env, location);
            if let (Some(a), Some(b)) = (infer_expr_type(left, env), infer_expr_type(right, env)) {
                if (a.is_sequence() || b.is_sequence())
                    && (!matches!(op, BinOp::Eq | BinOp::Neq)
                        || !(a == b || expr_fits_type(left, &b) || expr_fits_type(right, &a)))
                {
                    env.errors.push(TypeError {
                        message: "Expected equality of compatible sequence types".into(),
                        location: location.into(),
                    });
                }
                if (a == Type::U256 || b == Type::U256)
                    && (!is_unsigned(&a)
                        || !is_unsigned(&b)
                        || matches!(op, BinOp::And | BinOp::Or))
                {
                    env.errors.push(TypeError {
                        message: "u256 requires unsigned integer operands".into(),
                        location: location.into(),
                    });
                }
            }
        }
        Expr::UnaryOp { operand, .. } => {
            check_expr(operand, env, location);
            if infer_expr_type(operand, env).is_some_and(|t| t.is_sequence()) {
                env.errors.push(TypeError {
                    message: "Invalid unary operator for a sequence".into(),
                    location: location.into(),
                });
            }
            if infer_expr_type(operand, env) == Some(Type::U256)
                && !matches!(operand.as_ref(), Expr::BigIntLit(_))
            {
                env.errors.push(TypeError {
                    message: "Invalid unary operator for u256".into(),
                    location: location.into(),
                });
            }
        }
        Expr::FnCall { name, args } => {
            for arg in args {
                check_expr(arg, env, location);
            }
            let Some(f) = env.functions.get(name) else {
                // Uninterpreted calls retain congruence in proofs, but have no runtime body.
                if env.symbolic_calls.insert(name.clone()) {
                    env.warnings.push(TypeWarning {
                        location: location.into(),
                        message: format!(
                            "Unresolved function '{name}' is symbolic only and cannot be emitted"
                        ),
                    });
                }
                return;
            };
            if args.len() != f.params.len() {
                env.errors.push(TypeError {
                    location: location.into(),
                    message: format!(
                        "Function '{name}' expects {} argument(s), got {}",
                        f.params.len(),
                        args.len()
                    ),
                });
                return;
            }
            let mut borrowed = HashMap::new();
            for (index, (arg, param)) in args.iter().zip(&f.params).enumerate() {
                if let Type::Map(_, _) = &param.ty {
                    let Expr::Ident(n) = arg else {
                        env.errors.push(TypeError {
                            message: "Pass a map by name".into(),
                            location: location.into(),
                        });
                        continue;
                    };
                    if (param.is_mut && env.lookup_mut(n) != Some(true))
                        || borrowed
                            .insert(n, param.is_mut)
                            .is_some_and(|prior| prior || param.is_mut)
                    {
                        env.errors.push(TypeError {
                            message: format!("Map '{n}' requires an exclusive mutable binding"),
                            location: location.into(),
                        });
                    }
                }
                if expr_fits_type(arg, &param.ty)
                    || (matches!(arg, Expr::BinOp { .. })
                        && constant_value(arg, &HashMap::new())
                            .is_some_and(|literal| expr_fits_type(&literal, &param.ty)))
                {
                    continue;
                }
                let actual = infer_expr_type(arg, env);
                if param.ty == Type::U256 && actual.as_ref().is_some_and(is_unsigned) {
                    continue;
                }
                if actual.as_ref() != Some(&param.ty) {
                    let got = actual
                        .as_ref()
                        .map(format_type)
                        .unwrap_or_else(|| "unknown".into());
                    env.errors.push(TypeError {
                        location: location.into(),
                        message: format!(
                            "Argument {} of '{name}' expects {}, got {got}",
                            index + 1,
                            format_type(&param.ty)
                        ),
                    });
                }
            }
        }
        Expr::MethodCall {
            object,
            method,
            args,
        } => {
            check_expr(object, env, location);
            for arg in args {
                check_expr(arg, env, location);
            }
            let receiver = infer_expr_type(object, env)
                .as_ref()
                .map(format_type)
                .unwrap_or_else(|| "unknown".into());
            env.errors.push(TypeError {
                location: location.into(),
                message: format!("No method '{method}' defined for receiver of type {receiver}"),
            });
        }
        Expr::FieldAccess { object, .. } => {
            check_expr(object, env, location);
        }
        Expr::Index { .. } => {
            if let Some((name, keys)) = expr.map_path() {
                check_indices(name, keys, env, location);
            }
        }
        Expr::If {
            condition,
            then_block,
            else_block,
        } => {
            check_expr(condition, env, location);
            check_block_exprs(then_block, env, location);
            if let Some(eb) = else_block {
                check_block_exprs(eb, env, location);
            }
        }
        Expr::Block(block) => {
            check_block_exprs(block, env, location);
        }
        _ => {}
    }
}

fn check_block_exprs(block: &Block, env: &mut TypeEnv, location: &str) {
    for stmt in &block.stmts {
        check_stmt_exprs(stmt, env, location);
    }
}

fn check_stmt_exprs(stmt: &Stmt, env: &mut TypeEnv, location: &str) {
    match stmt {
        Stmt::Let { value, .. }
        | Stmt::Assign { value, .. }
        | Stmt::Ghost { value, .. }
        | Stmt::Return(Some(value))
        | Stmt::Expr(value)
        | Stmt::Assert {
            condition: value, ..
        }
        | Stmt::If {
            condition: value, ..
        }
        | Stmt::While {
            condition: value, ..
        } => check_expr(value, env, location),
        Stmt::Emit { args, .. } => {
            for arg in args {
                check_expr(arg, env, location);
            }
        }
        Stmt::Return(None) => {}
    }
}

// --- Pretty printing ---

pub fn print_type_report(env: &TypeEnv) {
    if !env.errors.is_empty() {
        eprintln!();
        eprintln!(
            "{}",
            "╔══════════════════════════════════════════════════╗".bright_red()
        );
        eprintln!(
            "{}",
            "║         ANVIL TYPE ERRORS                        ║".bright_red()
        );
        eprintln!(
            "{}",
            "╚══════════════════════════════════════════════════╝".bright_red()
        );
        eprintln!();
        for err in &env.errors {
            eprintln!(
                "  {} [{}] {}",
                "✗".bright_red().bold(),
                err.location,
                err.message
            );
        }
    }

    if !env.warnings.is_empty() {
        eprintln!();
        for warn in &env.warnings {
            eprintln!(
                "  {} [{}] {}",
                "⚠".bright_yellow(),
                warn.location,
                warn.message
            );
        }
    }

    if !env.constraints.is_empty() && env.errors.is_empty() {
        eprintln!(
            "  {} {} type constraints registered for Z3",
            "✓".bright_green(),
            env.constraints.len()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::parser;

    #[test]
    fn test_type_check_transfer() {
        let src = r#"
fn transfer(mut sender_balance: u64, mut receiver_balance: u64, amount: u64) -> u64
    where {
        amount > 0,
        sender_balance >= amount,
        sender_balance' + receiver_balance' == sender_balance + receiver_balance,
        sender_balance' == sender_balance - amount,
        receiver_balance' == receiver_balance + amount
    }
{
    sender_balance -= amount;
    receiver_balance += amount;
    return sender_balance;
}
"#;
        let program = parser::parse_program(src).unwrap();
        let env = check_program(&program);
        assert!(
            env.errors.is_empty(),
            "Unexpected type errors: {:?}",
            env.errors
        );
        // Should have constraints for sender_balance, receiver_balance, amount (2 each: non-neg + upper bound)
        assert!(
            env.constraints.len() >= 6,
            "Expected >= 6 constraints, got {}",
            env.constraints.len()
        );
    }

    #[test]
    fn test_unsigned_constraints() {
        let src = r#"
fn simple(x: u64) -> u64
    where { x > 0 }
{
    return x;
}
"#;
        let program = parser::parse_program(src).unwrap();
        let env = check_program(&program);
        assert!(env.errors.is_empty());
        // u64 generates NonNegative + UpperBound(64)
        assert_eq!(env.constraints.len(), 2);
    }
}
