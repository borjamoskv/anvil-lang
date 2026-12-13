// ============================================================
// ANVIL PARSER — Pest PEG → AST
// ============================================================

use crate::core::ast::*;
use crate::core::typechecker::format_type;
use pest::Parser;
use pest::iterators::Pairs;
use pest::pratt_parser::{Assoc, Op, PrattParser};
use pest_derive::Parser;
use std::sync::LazyLock;

#[derive(Parser)]
#[grammar = "src/core/grammar.pest"]
pub struct AnvilParser;

// Keep arithmetic in the program and its proof obligations on the same precedence table.
static BINARY_OPS: LazyLock<PrattParser<Rule>> = LazyLock::new(|| {
    let left = |rule| Op::infix(rule, Assoc::Left);
    PrattParser::new()
        .op(left(Rule::or_op))
        .op(left(Rule::and_op))
        .op(left(Rule::cmp_op))
        .op(left(Rule::bit_or_op))
        .op(left(Rule::bit_xor_op))
        .op(left(Rule::bit_and_op))
        .op(left(Rule::shift_op))
        .op(left(Rule::add_expr_op))
        .op(left(Rule::mul_expr_op))
});

fn check_comparison_chains(pairs: Pairs<'_, Rule>) -> Result<(), String> {
    let mut compared = false;
    for pair in pairs {
        match pair.as_rule() {
            Rule::and_op | Rule::or_op => compared = false,
            Rule::cmp_op if compared => {
                let (line, column) = pair.as_span().start_pos().line_col();
                return Err(format!(
                    "Parse error at {line}:{column}: chained comparisons are ambiguous. \
                     Use two comparisons joined by &&, e.g. a < b && b < c."
                ));
            }
            Rule::cmp_op => compared = true,
            _ => {}
        }
    }
    Ok(())
}

/// Parse an Anvil source file into an AST Program
pub fn parse_program(source: &str) -> Result<Program, String> {
    let pairs =
        AnvilParser::parse(Rule::program, source).map_err(|e| format!("Parse error:\n{}", e))?;

    let mut items = Vec::new();
    for pair in pairs.filter(|p| p.as_rule() == Rule::program) {
        for inner in pair.into_inner() {
            match inner.as_rule() {
                Rule::fn_def => items.push(Item::Function(parse_fn_def(inner)?)),
                Rule::struct_def => items.push(Item::Struct(parse_struct_def(inner)?)),
                Rule::const_def => items.push(Item::Const(parse_const_def(inner)?)),
                Rule::contract_def => items.push(Item::Contract(parse_contract_def(inner)?)),
                Rule::ghost_var => items.push(Item::GhostVar(parse_ghost_var_def(inner)?)),
                Rule::EOI => {}
                _ => {}
            }
        }
    }

    Ok(Program { items })
}

fn parse_fn_def(pair: pest::iterators::Pair<Rule>) -> Result<FnDef, String> {
    let mut name = String::new();
    let mut is_pub = false;
    let mut params = Vec::new();
    let mut return_type = None;
    let mut invariants = Vec::new();
    let mut assumes = Vec::new();
    let mut body = Block {
        stmts: vec![],
        expr: None,
    };

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::visibility => is_pub = true,
            Rule::ident => name = inner.as_str().to_string(),
            Rule::param_list => params = parse_param_list(inner)?,
            Rule::type_expr => return_type = Some(parse_type(inner)?),
            Rule::assumes_clause => assumes = parse_assumes_clause(inner)?,
            Rule::where_clause => invariants = parse_where_clause(inner)?,
            Rule::block => body = parse_block(inner)?,
            _ => {}
        }
    }

    // Only the tail of a value-producing function (or its final branches)
    // is an implicit return. A semicolon still denotes an expression statement.
    lower_block_tails(&mut body, !matches!(return_type, None | Some(Type::Unit)));
    Ok(FnDef {
        name,
        is_pub,
        params,
        return_type,
        invariants,
        assumes,
        body,
        span: None,
    })
}

fn parse_param_list(pair: pest::iterators::Pair<Rule>) -> Result<Vec<Param>, String> {
    let mut params = Vec::new();
    for inner in pair.into_inner() {
        if inner.as_rule() == Rule::param {
            params.push(parse_param(inner)?);
        }
    }
    Ok(params)
}

fn parse_param(pair: pest::iterators::Pair<Rule>) -> Result<Param, String> {
    let mut name = String::new();
    let mut ty = Type::Unit;
    let is_mut = pair.as_str().trim_start().starts_with("mut");

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::ident => {
                name = inner.as_str().to_string();
            }
            Rule::type_expr => ty = parse_type(inner)?,
            _ => {}
        }
    }
    Ok(Param { name, ty, is_mut })
}

fn parse_type(pair: pest::iterators::Pair<Rule>) -> Result<Type, String> {
    let inner = pair
        .into_inner()
        .next()
        .ok_or_else(|| "Expected inner type node in AST".to_string())?;
    match inner.as_rule() {
        Rule::base_type => {
            let s = inner.as_str();
            Ok(match s {
                "u8" => Type::U8,
                "u16" => Type::U16,
                "u32" => Type::U32,
                "u64" => Type::U64,
                "u128" => Type::U128,
                "u256" => Type::U256,
                "i8" => Type::I8,
                "i16" => Type::I16,
                "i32" => Type::I32,
                "i64" => Type::I64,
                "i128" => Type::I128,
                "bool" => Type::Bool,
                "Address" => Type::Address,
                "String" => Type::String,
                "Unit" => Type::Unit,
                "Wallet" => Type::Wallet,
                "Signature" => Type::Signature,
                "TxHash" => Type::TxHash,
                "Gas" => Type::Gas,
                other => Type::Named(other.to_string()),
            })
        }
        Rule::array_type => {
            let inner_ty = parse_type(
                inner
                    .into_inner()
                    .next()
                    .ok_or_else(|| "Expected inner type in wrapper".to_string())?,
            )?;
            Ok(Type::Array(Box::new(inner_ty)))
        }
        Rule::pointer_type => {
            let inner_ty = parse_type(
                inner
                    .into_inner()
                    .next()
                    .ok_or_else(|| "Expected inner type in wrapper".to_string())?,
            )?;
            Ok(Type::Named(format!("*{}", format_type(&inner_ty))))
        }
        Rule::map_type => {
            let mut inners = inner.into_inner();
            let key_ty = parse_type(
                inners
                    .next()
                    .ok_or_else(|| "Expected key type in map".to_string())?,
            )?;
            let val_ty = parse_type(
                inners
                    .next()
                    .ok_or_else(|| "Expected val type in map".to_string())?,
            )?;
            Ok(Type::Map(Box::new(key_ty), Box::new(val_ty)))
        }
        Rule::option_type => {
            let inner_ty = parse_type(
                inner
                    .into_inner()
                    .next()
                    .ok_or_else(|| "Expected inner type in wrapper".to_string())?,
            )?;
            Ok(Type::Option(Box::new(inner_ty)))
        }
        Rule::result_type => {
            let mut inners = inner.into_inner();
            let ok_ty = parse_type(
                inners
                    .next()
                    .ok_or_else(|| "Expected ok type in result".to_string())?,
            )?;
            let err_ty = parse_type(
                inners
                    .next()
                    .ok_or_else(|| "Expected err type in result".to_string())?,
            )?;
            Ok(Type::Result(Box::new(ok_ty), Box::new(err_ty)))
        }
        Rule::arena_type => {
            let mut inners = inner.into_inner();
            let size_str = inners
                .next()
                .ok_or_else(|| "Expected arena size node".to_string())?
                .as_str();
            let size = size_str
                .parse::<usize>()
                .map_err(|e| format!("Invalid arena size: {}", e))?;
            Ok(Type::Arena(size))
        }
        _ => Ok(Type::Unit),
    }
}

const U256_MAX_DEC: &str =
    "115792089237316195423570985008687907853269984665640564039457584007913129639935";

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

fn parse_decimal_expr_literal(s: &str) -> Result<Expr, String> {
    let value = canonical_decimal(s);
    if !decimal_lte(&value, U256_MAX_DEC) {
        return Err(format!("Integer literal exceeds u256 range: {}", s));
    }
    match value.parse::<i128>() {
        Ok(n) => Ok(Expr::IntLit(n)),
        Err(_) => Ok(Expr::BigIntLit(value)),
    }
}

fn parse_decimal_inv_literal(s: &str) -> Result<InvTerm, String> {
    let value = canonical_decimal(s);
    if !decimal_lte(&value, U256_MAX_DEC) {
        return Err(format!("Integer literal exceeds u256 range: {}", s));
    }
    match value.parse::<i128>() {
        Ok(n) => Ok(InvTerm::Literal(n)),
        Err(_) => Ok(InvTerm::BigLiteral(value)),
    }
}

pub(crate) fn hex_to_decimal(hex: &str) -> Result<String, String> {
    let digits = hex
        .strip_prefix("0x")
        .or_else(|| hex.strip_prefix("0X"))
        .unwrap_or(hex);
    let canonical_digits = digits.trim_start_matches('0');
    let canonical_digits = if canonical_digits.is_empty() {
        "0"
    } else {
        canonical_digits
    };
    if canonical_digits.len() > 64 {
        return Err(format!("Hex literal exceeds u256 range: {}", hex));
    }

    let mut decimal = vec![0u8];
    for ch in canonical_digits.chars() {
        let value = ch
            .to_digit(16)
            .ok_or_else(|| format!("Invalid hex literal: {}", hex))? as u8;
        let mut carry = value;
        for digit in &mut decimal {
            let next = *digit * 16 + carry;
            *digit = next % 10;
            carry = next / 10;
        }
        while carry > 0 {
            decimal.push(carry % 10);
            carry /= 10;
        }
    }

    let value: String = decimal
        .iter()
        .rev()
        .map(|digit| char::from(b'0' + *digit))
        .collect();
    Ok(canonical_decimal(&value))
}

fn parse_hex_expr_literal(s: &str) -> Result<Expr, String> {
    let digits = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    if digits.len() == 40 {
        return Ok(Expr::AddressLit(s.to_string()));
    }
    let value = hex_to_decimal(s)?;
    match value.parse::<i128>() {
        Ok(n) => Ok(Expr::IntLit(n)),
        Err(_) => Ok(Expr::BigIntLit(value)),
    }
}

fn parse_hex_inv_literal(s: &str) -> Result<InvTerm, String> {
    let value = hex_to_decimal(s)?;
    match value.parse::<i128>() {
        Ok(n) => Ok(InvTerm::Literal(n)),
        Err(_) => Ok(InvTerm::BigLiteral(value)),
    }
}

// THE CORE: Parse where clause into invariants
fn parse_where_clause(pair: pest::iterators::Pair<Rule>) -> Result<Vec<Invariant>, String> {
    let mut invariants = Vec::new();
    for inner in pair.into_inner() {
        if inner.as_rule() == Rule::invariant {
            invariants.push(parse_invariant(inner)?);
        }
    }
    Ok(invariants)
}

/// Parse assumes clause — environment axioms the verifier trusts without proving
fn parse_assumes_clause(pair: pest::iterators::Pair<Rule>) -> Result<Vec<Invariant>, String> {
    let mut invariants = Vec::new();
    for inner in pair.into_inner() {
        if inner.as_rule() == Rule::invariant {
            invariants.push(parse_invariant(inner)?);
        }
    }
    Ok(invariants)
}

/// Parse a top-level ghost variable definition
fn parse_ghost_var_def(pair: pest::iterators::Pair<Rule>) -> Result<GhostVarDef, String> {
    let mut name = String::new();
    let mut ty = Type::Unit;
    let mut value = Expr::IntLit(0);
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::ident => name = inner.as_str().to_string(),
            Rule::type_expr => ty = parse_type(inner)?,
            Rule::expr => value = parse_expr(inner)?,
            _ => {}
        }
    }
    Ok(GhostVarDef {
        name,
        ty,
        value,
        span: None,
    })
}

fn parse_invariant(pair: pest::iterators::Pair<Rule>) -> Result<Invariant, String> {
    let inner = pair
        .into_inner()
        .next()
        .ok_or_else(|| "Expected inner type node in AST".to_string())?;
    let expr = parse_invariant_expr(inner)?;
    Ok(Invariant { expr, span: None })
}

fn parse_invariant_expr(pair: pest::iterators::Pair<Rule>) -> Result<InvariantExpr, String> {
    match pair.as_rule() {
        Rule::logical_or_expr => {
            let mut inners: Vec<_> = pair
                .into_inner()
                .filter(|p| p.as_rule() != Rule::or_inv_op)
                .collect();
            if inners.len() == 1 {
                return parse_invariant_expr(inners.remove(0));
            }
            let mut left = parse_invariant_expr(inners.remove(0))?;
            for inner in inners {
                let right = parse_invariant_expr(inner)?;
                left = InvariantExpr::Or(Box::new(left), Box::new(right));
            }
            Ok(left)
        }
        Rule::logical_and_expr => {
            let mut inners: Vec<_> = pair
                .into_inner()
                .filter(|p| p.as_rule() != Rule::and_inv_op)
                .collect();
            if inners.len() == 1 {
                return parse_invariant_expr(inners.remove(0));
            }
            let mut left = parse_invariant_expr(inners.remove(0))?;
            for inner in inners {
                let right = parse_invariant_expr(inner)?;
                left = InvariantExpr::And(Box::new(left), Box::new(right));
            }
            Ok(left)
        }
        Rule::comparison_expr => {
            let mut inners = pair.into_inner();
            check_comparison_chains(inners.clone())?;
            let left = parse_inv_term(inners.next().ok_or("Expected invariant term")?)?;
            let (op, right) = match inners.next() {
                Some(op) => (
                    parse_cmp_op(op)?,
                    parse_inv_term(inners.next().ok_or("Expected right-hand invariant term")?)?,
                ),
                None => (CmpOp::Neq, InvTerm::Literal(0)),
            };
            Ok(InvariantExpr::Comparison {
                left: Box::new(left),
                op,
                right: Box::new(right),
            })
        }
        Rule::quantifier => {
            let mut inners = pair.into_inner();
            let q_type = inners
                .next()
                .ok_or_else(|| "Expected quantifier type".to_string())?
                .as_str();
            let var = inners
                .next()
                .ok_or_else(|| "Expected quantifier variable".to_string())?
                .as_str()
                .to_string();
            let domain = parse_inv_term(
                inners
                    .next()
                    .ok_or_else(|| "Expected quantifier domain".to_string())?,
            )?;
            let body = parse_invariant_expr(
                inners
                    .next()
                    .ok_or_else(|| "Expected quantifier body".to_string())?,
            )?;
            match q_type {
                "forall" => Ok(InvariantExpr::Forall {
                    var,
                    domain: Box::new(domain),
                    body: Box::new(body),
                }),
                "exists" => Ok(InvariantExpr::Exists {
                    var,
                    domain: Box::new(domain),
                    body: Box::new(body),
                }),
                _ => Err("Unknown quantifier".into()),
            }
        }
        Rule::invariant_expr => {
            let inner = pair
                .into_inner()
                .next()
                .ok_or_else(|| "Expected inner type node in AST".to_string())?;
            parse_invariant_expr(inner)
        }
        _ => Ok(InvariantExpr::True),
    }
}

fn parse_inv_term(pair: pest::iterators::Pair<Rule>) -> Result<InvTerm, String> {
    BINARY_OPS
        .map_primary(parse_inv_primary)
        .map_infix(|left, op, right| {
            let op = match op.as_str() {
                "+" => ArithOp::Add,
                "-" => ArithOp::Sub,
                "*" => ArithOp::Mul,
                "/" => ArithOp::Div,
                "%" => ArithOp::Mod,
                "<<" => ArithOp::Shl,
                ">>" => ArithOp::Shr,
                "&" => ArithOp::BitAnd,
                "^" => ArithOp::BitXor,
                "|" => ArithOp::BitOr,
                other => return Err(format!("Unknown invariant operator '{other}'")),
            };
            Ok(InvTerm::BinOp {
                left: Box::new(left?),
                op,
                right: Box::new(right?),
            })
        })
        .parse(pair.into_inner())
}

fn parse_inv_primary(pair: pest::iterators::Pair<Rule>) -> Result<InvTerm, String> {
    match pair.as_rule() {
        Rule::num_lit => {
            let s = pair.as_str();
            parse_decimal_inv_literal(s)
        }
        Rule::hex_lit => {
            let s = pair.as_str();
            parse_hex_inv_literal(s)
        }
        Rule::array_lit | Rule::string_lit => {
            Ok(InvTerm::Sequence(Box::new(sequence_literal(pair)?)))
        }
        Rule::bool_lit => Ok(InvTerm::Literal(i128::from(pair.as_str() == "true"))),
        Rule::index_inv => {
            let trailing = pair.as_str().ends_with("'");
            let mut parts = pair.into_inner();
            let raw = parts.next().ok_or("Missing map")?.as_str();
            let object = raw.trim_end_matches("'").to_string();
            let is_post = trailing || raw.ends_with("'");
            let indices = parts.map(parse_inv_term).collect::<Result<Vec<_>, _>>()?;
            Ok(InvTerm::Index {
                object,
                is_post,
                indices,
            })
        }
        Rule::ident_post => {
            let s = pair.as_str();
            let is_post = s.ends_with('\'');
            let name = if is_post {
                s.trim_end_matches('\'').to_string()
            } else {
                s.to_string()
            };
            Ok(InvTerm::Var { name, is_post })
        }
        Rule::field_access_inv => {
            let s = pair.as_str();
            let is_post = s.ends_with('\'');
            let clean = s.trim_end_matches('\'');
            let parts: Vec<&str> = clean.split('.').collect();
            if parts.len() >= 2 {
                Ok(InvTerm::FieldAccess {
                    object: parts[0].to_string(),
                    field: parts[1].to_string(),
                    is_post,
                })
            } else {
                Ok(InvTerm::Var {
                    name: clean.to_string(),
                    is_post,
                })
            }
        }
        Rule::paren_inv => {
            let inner = pair
                .into_inner()
                .next()
                .ok_or_else(|| "Expected inner type node in AST".to_string())?;
            parse_inv_term(inner)
        }
        Rule::fn_call_inv => {
            let mut inners = pair.into_inner();
            let name = inners
                .next()
                .ok_or_else(|| "Expected function name in invariant call".to_string())?
                .as_str()
                .to_string();
            let args: Vec<InvTerm> = inners
                .filter(|p| p.as_rule() == Rule::inv_term)
                .map(parse_inv_term)
                .collect::<Result<Vec<_>, _>>()?;
            Ok(InvTerm::FnCall { name, args })
        }
        Rule::neg_inv => {
            let inner = pair
                .into_inner()
                .next()
                .ok_or_else(|| "Expected inner type node in AST".to_string())?;
            let term = parse_inv_primary(inner)?;
            Ok(InvTerm::BinOp {
                left: Box::new(InvTerm::Literal(0)),
                op: ArithOp::Sub,
                right: Box::new(term),
            })
        }
        _ => {
            // Try as literal
            let s = pair.as_str().trim();
            if s.starts_with("0x") || s.starts_with("0X") {
                parse_hex_inv_literal(s)
            } else if s.chars().all(|ch| ch.is_ascii_digit()) {
                parse_decimal_inv_literal(s)
            } else {
                let is_post = s.ends_with('\'');
                let name = s.trim_end_matches('\'').to_string();
                Ok(InvTerm::Var { name, is_post })
            }
        }
    }
}

fn parse_cmp_op(pair: pest::iterators::Pair<Rule>) -> Result<CmpOp, String> {
    Ok(match pair.as_str() {
        "==" => CmpOp::Eq,
        "!=" => CmpOp::Neq,
        "<" => CmpOp::Lt,
        ">" => CmpOp::Gt,
        "<=" => CmpOp::Lte,
        ">=" => CmpOp::Gte,
        op => return Err(format!("Unknown comparison operator '{op}'")),
    })
}

fn lower_block_tails(block: &mut Block, returns_value: bool) {
    let count = block.stmts.len();
    for (index, stmt) in block.stmts.iter_mut().enumerate() {
        match stmt {
            Stmt::If {
                then_block,
                else_block,
                ..
            } => {
                let last = returns_value
                    && index + 1 == count
                    && block.expr.is_none()
                    && else_block.is_some();
                lower_block_tails(then_block, last);
                if let Some(other) = else_block {
                    lower_block_tails(other, last);
                }
            }
            Stmt::While { body, .. } => lower_block_tails(body, false),
            _ => {}
        }
    }
    if let Some(tail) = block.expr.take() {
        block.stmts.push(if returns_value {
            Stmt::Return(Some(*tail))
        } else {
            Stmt::Expr(*tail)
        });
    }
}

fn parse_block(pair: pest::iterators::Pair<Rule>) -> Result<Block, String> {
    let mut stmts = Vec::new();
    let mut expr = None;
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::expr => expr = Some(Box::new(parse_expr(inner)?)),
            Rule::let_stmt => stmts.push(parse_let_stmt(inner)?),
            Rule::assign_stmt => stmts.push(parse_assign_stmt(inner)?),
            Rule::return_stmt => stmts.push(parse_return_stmt(inner)?),
            Rule::assert_stmt => stmts.push(parse_assert_stmt(inner)?),
            Rule::while_stmt => stmts.push(parse_while_stmt(inner)?),
            Rule::if_stmt => stmts.push(parse_if_stmt(inner)?),
            Rule::emit_stmt => stmts.push(parse_emit_stmt(inner)?),
            Rule::ghost_stmt => stmts.push(parse_ghost_stmt(inner)?),
            Rule::expr_stmt => {
                let expr_inner = inner
                    .into_inner()
                    .next()
                    .ok_or_else(|| "Expected inner expression in statement".to_string())?;
                stmts.push(Stmt::Expr(parse_expr(expr_inner)?));
            }
            _ => {}
        }
    }
    Ok(Block { stmts, expr })
}

fn parse_let_stmt(pair: pest::iterators::Pair<Rule>) -> Result<Stmt, String> {
    let mut name = String::new();
    let mut ty = None;
    let is_mut = {
        let trimmed = pair.as_str().trim_start();
        if let Some(stripped) = trimmed.strip_prefix("let") {
            stripped.trim_start().starts_with("mut")
        } else {
            false
        }
    };
    let mut value = Expr::IntLit(0);

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::ident => {
                name = inner.as_str().to_string();
            }
            Rule::type_expr => ty = Some(parse_type(inner)?),
            Rule::expr => value = parse_expr(inner)?,
            _ => {}
        }
    }
    Ok(Stmt::Let {
        name,
        ty,
        is_mut,
        value,
    })
}

fn parse_assign_stmt(pair: pest::iterators::Pair<Rule>) -> Result<Stmt, String> {
    let mut inners: Vec<_> = pair.into_inner().collect();
    let lv = parse_lvalue(inners.remove(0))?;
    let op = match inners.remove(0).as_str() {
        "=" => AssignOp::Assign,
        "+=" => AssignOp::AddAssign,
        "-=" => AssignOp::SubAssign,
        "*=" => AssignOp::MulAssign,
        "/=" => AssignOp::DivAssign,
        "%=" => AssignOp::ModAssign,
        "&=" => AssignOp::BitAndAssign,
        "|=" => AssignOp::BitOrAssign,
        "^=" => AssignOp::BitXorAssign,
        "<<=" => AssignOp::ShlAssign,
        ">>=" => AssignOp::ShrAssign,
        _ => AssignOp::Assign,
    };
    let value = parse_expr(inners.remove(0))?;
    Ok(Stmt::Assign {
        target: lv,
        op,
        value,
    })
}

fn parse_lvalue(pair: pest::iterators::Pair<Rule>) -> Result<LValue, String> {
    let mut parts = pair.into_inner();
    let object = parts
        .next()
        .ok_or("Missing assignment target")?
        .as_str()
        .to_owned();
    let Some(part) = parts.next() else {
        return Ok(LValue::Ident(object));
    };
    match part.as_rule() {
        Rule::expr => {
            let indices = std::iter::once(part)
                .chain(parts)
                .map(|p| {
                    if p.as_rule() != Rule::expr {
                        return Err("Expected map index".into());
                    }
                    parse_expr(p)
                })
                .collect::<Result<Vec<_>, String>>()?;
            Ok(LValue::Index { object, indices })
        }
        Rule::ident if parts.next().is_none() => Ok(LValue::FieldAccess {
            object,
            field: part.as_str().to_owned(),
        }),
        _ => Err("Unsupported assignment target".into()),
    }
}

fn parse_return_stmt(pair: pest::iterators::Pair<Rule>) -> Result<Stmt, String> {
    let expr = pair.into_inner().next().map(parse_expr).transpose()?;
    Ok(Stmt::Return(expr))
}

fn parse_assert_stmt(pair: pest::iterators::Pair<Rule>) -> Result<Stmt, String> {
    let mut inners = pair.into_inner();
    let condition = parse_expr(
        inners
            .next()
            .ok_or_else(|| "Expected assertion condition".to_string())?,
    )?;
    let message = inners
        .next()
        .map(|p| p.as_str().trim_matches('"').to_string());
    Ok(Stmt::Assert { condition, message })
}

/// Parse emit statement — on-chain event emission
fn parse_emit_stmt(pair: pest::iterators::Pair<Rule>) -> Result<Stmt, String> {
    let mut inners = pair.into_inner();
    let event = inners
        .next()
        .ok_or_else(|| "Expected event name in emit statement".to_string())?
        .as_str()
        .to_string();
    let mut args = Vec::new();
    for inner in inners {
        match inner.as_rule() {
            Rule::arg_list => {
                for arg in inner.into_inner() {
                    if arg.as_rule() == Rule::expr {
                        args.push(parse_expr(arg)?);
                    }
                }
            }
            Rule::expr => {
                args.push(parse_expr(inner)?);
            }
            _ => {}
        }
    }
    Ok(Stmt::Emit { event, args })
}

/// Parse ghost statement — proof-only variable binding, stripped from codegen
fn parse_ghost_stmt(pair: pest::iterators::Pair<Rule>) -> Result<Stmt, String> {
    let mut name = String::new();
    let mut ty = Type::Unit;
    let mut value = Expr::IntLit(0);
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::ident => name = inner.as_str().to_string(),
            Rule::type_expr => ty = parse_type(inner)?,
            Rule::expr => value = parse_expr(inner)?,
            _ => {}
        }
    }
    Ok(Stmt::Ghost { name, ty, value })
}

fn parse_while_stmt(pair: pest::iterators::Pair<Rule>) -> Result<Stmt, String> {
    let mut condition = Expr::BoolLit(true);
    let mut invariants = Vec::new();
    let mut body = Block {
        stmts: Vec::new(),
        expr: None,
    };

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::expr => condition = parse_expr(inner)?,
            Rule::where_clause => {
                for wc in inner
                    .into_inner()
                    .filter(|p| p.as_rule() == Rule::invariant)
                {
                    invariants.push(parse_invariant(wc)?);
                }
            }
            Rule::block => body = parse_block(inner)?,
            _ => {}
        }
    }
    Ok(Stmt::While {
        condition,
        invariants,
        body,
    })
}

fn parse_if_stmt(pair: pest::iterators::Pair<Rule>) -> Result<Stmt, String> {
    let mut parts = pair.into_inner();
    let condition = parse_expr(parts.next().ok_or("Expected if condition")?)?;
    let then_block = parse_block(parts.next().ok_or("Expected then block")?)?;
    let else_block = match parts.next() {
        Some(branch) if branch.as_rule() == Rule::if_stmt => {
            // else-if: wrap in a block with a single if statement
            Some(Block {
                stmts: vec![parse_if_stmt(branch)?],
                expr: None,
            })
        }
        Some(branch) => Some(parse_block(branch)?),
        None => None,
    };
    Ok(Stmt::If {
        condition,
        then_block,
        else_block,
    })
}

fn parse_expr(pair: pest::iterators::Pair<Rule>) -> Result<Expr, String> {
    let pairs = pair.into_inner();
    check_comparison_chains(pairs.clone())?;
    BINARY_OPS
        .map_primary(parse_unary)
        .map_infix(|left, op, right| {
            Ok(Expr::BinOp {
                left: Box::new(left?),
                op: parse_bin_op(op)?,
                right: Box::new(right?),
            })
        })
        .parse(pairs)
}

fn parse_unary(pair: pest::iterators::Pair<Rule>) -> Result<Expr, String> {
    match pair.as_rule() {
        Rule::neg => {
            let inner = pair
                .into_inner()
                .next()
                .ok_or_else(|| "Expected inner type node in AST".to_string())?;
            Ok(Expr::UnaryOp {
                op: UnaryOp::Neg,
                operand: Box::new(parse_primary(inner)?),
            })
        }
        Rule::not => {
            let inner = pair
                .into_inner()
                .next()
                .ok_or_else(|| "Expected inner type node in AST".to_string())?;
            Ok(Expr::UnaryOp {
                op: UnaryOp::Not,
                operand: Box::new(parse_primary(inner)?),
            })
        }
        _ => parse_primary(pair),
    }
}

fn parse_primary(pair: pest::iterators::Pair<Rule>) -> Result<Expr, String> {
    match pair.as_rule() {
        Rule::num_lit => {
            let s = pair.as_str();
            if s.contains('.') {
                let value: f64 = s
                    .parse()
                    .map_err(|_| format!("Invalid float literal: {}", s))?;
                if value.is_finite() {
                    Ok(Expr::FloatLit(value))
                } else {
                    Err(format!("Float literal is not finite: {}", s))
                }
            } else {
                parse_decimal_expr_literal(s)
            }
        }
        Rule::bool_lit => Ok(Expr::BoolLit(pair.as_str() == "true")),
        Rule::string_lit | Rule::array_lit => sequence_literal(pair),
        Rule::hex_lit => parse_hex_expr_literal(pair.as_str()),
        Rule::paren_expr => {
            let inner = pair
                .into_inner()
                .next()
                .ok_or_else(|| "Expected inner type node in AST".to_string())?;
            parse_expr(inner)
        }
        Rule::alloc_expr => {
            let mut inners = pair.into_inner();
            let arena_pair = inners
                .next()
                .ok_or_else(|| "Expected arena identifier in alloc expression".to_string())?;
            let value_pair = inners
                .next()
                .ok_or_else(|| "Expected value expression in alloc expression".to_string())?;
            let arena = parse_expr(arena_pair)?;
            let value = parse_expr(value_pair)?;
            Ok(Expr::Alloc {
                arena: Box::new(arena),
                value: Box::new(value),
            })
        }
        Rule::fn_call => {
            let mut inners = pair.into_inner();
            let name = inners
                .next()
                .ok_or_else(|| "Expected function name in function call".to_string())?
                .as_str()
                .to_string();
            let mut args = Vec::new();
            let mut method = None;
            for inner in inners {
                match inner.as_rule() {
                    Rule::ident => method = Some(inner.as_str().to_owned()),
                    Rule::arg_list => {
                        for arg in inner.into_inner() {
                            if arg.as_rule() == Rule::expr {
                                args.push(parse_expr(arg)?);
                            }
                        }
                    }
                    Rule::expr => args.push(parse_expr(inner)?),
                    _ => {}
                }
            }
            Ok(match method {
                Some(method) => Expr::MethodCall {
                    object: Box::new(Expr::Ident(name)),
                    method,
                    args,
                },
                None => Expr::FnCall { name, args },
            })
        }
        Rule::index_expr => {
            let mut parts = pair.into_inner();
            let object = parts.next().ok_or("Missing map name")?.as_str().to_owned();
            parts.try_fold(Expr::Ident(object), |object, index| {
                Ok(Expr::Index {
                    object: Box::new(object),
                    index: Box::new(parse_expr(index)?),
                })
            })
        }
        Rule::ident_expr | Rule::ident | Rule::ident_post => {
            Ok(Expr::Ident(pair.as_str().to_string()))
        }
        Rule::field_access => {
            let s = pair.as_str();
            let parts: Vec<&str> = s.split('.').collect();
            let mut expr = Expr::Ident(parts[0].to_string());
            for &field in &parts[1..] {
                expr = Expr::FieldAccess {
                    object: Box::new(expr),
                    field: field.to_string(),
                };
            }
            Ok(expr)
        }
        _ => Ok(Expr::Ident(pair.as_str().to_string())),
    }
}

fn parse_bin_op(pair: pest::iterators::Pair<Rule>) -> Result<BinOp, String> {
    Ok(match pair.as_str() {
        "+" => BinOp::Add,
        "-" => BinOp::Sub,
        "*" => BinOp::Mul,
        "/" => BinOp::Div,
        "%" => BinOp::Mod,
        "==" => BinOp::Eq,
        "!=" => BinOp::Neq,
        "<" => BinOp::Lt,
        ">" => BinOp::Gt,
        "<=" => BinOp::Lte,
        ">=" => BinOp::Gte,
        "&&" => BinOp::And,
        "||" => BinOp::Or,
        "&" => BinOp::BitAnd,
        "|" => BinOp::BitOr,
        "^" => BinOp::BitXor,
        "<<" => BinOp::Shl,
        ">>" => BinOp::Shr,
        op => return Err(format!("Unknown binary operator '{op}'")),
    })
}

fn parse_struct_def(pair: pest::iterators::Pair<Rule>) -> Result<StructDef, String> {
    let mut name = String::new();
    let mut is_pub = false;
    let mut fields = Vec::new();
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::visibility => is_pub = true,
            Rule::ident => name = inner.as_str().to_string(),
            Rule::field_list => {
                for f in inner.into_inner() {
                    if f.as_rule() == Rule::field {
                        let mut fname = String::new();
                        let mut fty = Type::Unit;
                        let mut fpub = false;
                        for fi in f.into_inner() {
                            match fi.as_rule() {
                                Rule::visibility => fpub = true,
                                Rule::ident => fname = fi.as_str().to_string(),
                                Rule::type_expr => fty = parse_type(fi)?,
                                _ => {}
                            }
                        }
                        fields.push(Field {
                            name: fname,
                            ty: fty,
                            is_pub: fpub,
                        });
                    }
                }
            }
            _ => {}
        }
    }
    Ok(StructDef {
        name,
        is_pub,
        fields,
        span: None,
    })
}

fn parse_const_def(pair: pest::iterators::Pair<Rule>) -> Result<ConstDef, String> {
    let mut name = String::new();
    let mut ty = Type::Unit;
    let mut value = Expr::IntLit(0);
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::ident => name = inner.as_str().to_string(),
            Rule::type_expr => ty = parse_type(inner)?,
            Rule::expr => value = parse_expr(inner)?,
            _ => {}
        }
    }
    Ok(ConstDef {
        name,
        ty,
        value,
        span: None,
    })
}

fn parse_contract_def(pair: pest::iterators::Pair<Rule>) -> Result<ContractDef, String> {
    let mut name = String::new();
    let mut state_vars = Vec::new();
    let mut functions = Vec::new();
    let mut invariants = Vec::new();

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::ident => name = inner.as_str().to_string(),
            Rule::contract_body => {
                for body_item in inner.into_inner() {
                    match body_item.as_rule() {
                        Rule::state_var => {
                            let mut sname = String::new();
                            let mut sty = Type::Unit;
                            let mut sdefault = None;
                            for si in body_item.into_inner() {
                                match si.as_rule() {
                                    Rule::ident => sname = si.as_str().to_string(),
                                    Rule::type_expr => sty = parse_type(si)?,
                                    Rule::expr => sdefault = Some(parse_expr(si)?),
                                    _ => {}
                                }
                            }
                            state_vars.push(StateVar {
                                name: sname,
                                ty: sty,
                                default: sdefault,
                                span: None,
                            });
                        }
                        Rule::fn_def => functions.push(parse_fn_def(body_item)?),
                        Rule::invariant_block => {
                            for inv in body_item
                                .into_inner()
                                .filter(|p| p.as_rule() == Rule::invariant)
                            {
                                invariants.push(parse_invariant(inv)?);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    Ok(ContractDef {
        name,
        state_vars,
        functions,
        invariants,
        span: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operators_group_like_explicit_parentheses() {
        let tree = |expr: &str| {
            let program = parse_program(&format!("fn f() {{ return {expr}; }}")).unwrap();
            serde_json::to_value(program).unwrap()
        };
        for (source, grouped) in [
            ("a + b * c - d % e", "(a + (b * c)) - (d % e)"),
            ("a - b - c", "(a - b) - c"),
            ("a / b * c", "(a / b) * c"),
            ("a << b + c >> d", "(a << (b + c)) >> d"),
            ("a | b ^ c & d << e", "a | (b ^ (c & (d << e)))"),
            ("a & b == c | d", "(a & b) == (c | d)"),
            (
                "a < b || c >= d && e != f",
                "(a < b) || ((c >= d) && (e != f))",
            ),
            ("!a || b && !c", "(!a) || (b && (!c))"),
            (
                "f(-a + b * c, d >> e - 1)",
                "f((-a) + (b * c), d >> (e - 1))",
            ),
            ("(a < b) == (c > d)", "((a < b) == (c > d))"),
        ] {
            assert_eq!(tree(source), tree(grouped), "{source}");
        }
        assert_ne!(tree("a + b * c"), tree("(a + b) * c"));
    }

    #[test]
    fn chained_comparisons_point_to_the_second_operator() {
        for source in [
            "fn f() { if 0 < x <= 9 {} }",
            "fn f() where { 0 < x <= 9 } {}",
            "fn f() assumes { 0 < x <= 9 } {}",
            "fn f() { while x > 0 where { 0 < x <= 9 } {} }",
            "contract C { invariant { 0 < x <= 9 } }",
        ] {
            let col = source.find("<=").unwrap() + 1;
            let error = parse_program(source).unwrap_err();
            assert!(error.contains(&format!("1:{col}")), "{error}");
            assert!(error.contains("&&"), "{error}");
        }
    }

    #[test]
    fn test_parse_simple_fn() {
        let src = r#"
fn add(a: u64, b: u64) -> u64
    where {
        a > 0,
        b > 0
    }
{
    return a;
}
"#;
        let program = parse_program(src);
        assert!(program.is_ok(), "Failed to parse: {:?}", program.err());
        let p = program.unwrap();
        assert_eq!(p.items.len(), 1);
        if let Item::Function(f) = &p.items[0] {
            assert_eq!(f.name, "add");
            assert_eq!(f.params.len(), 2);
            assert_eq!(f.invariants.len(), 2);
        } else {
            panic!("Expected function");
        }
    }

    #[test]
    fn test_parse_sovereign_types() {
        let src = r#"
fn verify_tx(signer: Wallet, hash: TxHash, gas_used: Gas) -> bool
    where {
        gas_used > 0
    }
{
    return true;
}
"#;
        let program = parse_program(src);
        assert!(
            program.is_ok(),
            "Failed to parse sovereign types: {:?}",
            program.err()
        );
        let p = program.unwrap();
        if let Item::Function(f) = &p.items[0] {
            assert_eq!(f.name, "verify_tx");
            assert_eq!(f.params.len(), 3);
            assert!(matches!(f.params[0].ty, Type::Wallet));
            assert!(matches!(f.params[1].ty, Type::TxHash));
            assert!(matches!(f.params[2].ty, Type::Gas));
        } else {
            panic!("Expected function");
        }
    }

    #[test]
    fn test_parse_assumes_clause() {
        let src = r#"
fn transfer(from: Wallet, to: Wallet, amount: u256) -> u256
    assumes {
        from != to
    }
    where {
        amount > 0
    }
{
    return amount;
}
"#;
        let program = parse_program(src);
        assert!(
            program.is_ok(),
            "Failed to parse assumes clause: {:?}",
            program.err()
        );
        let p = program.unwrap();
        if let Item::Function(f) = &p.items[0] {
            assert_eq!(f.name, "transfer");
            assert_eq!(f.assumes.len(), 1, "Expected 1 assumption");
            assert_eq!(f.invariants.len(), 1, "Expected 1 invariant");
        } else {
            panic!("Expected function");
        }
    }

    #[test]
    fn test_parse_emit_statement() {
        let src = r#"
fn send(amount: u64) -> u64
    where { amount > 0 }
{
    emit Transfer(amount);
    return amount;
}
"#;
        let program = parse_program(src);
        assert!(
            program.is_ok(),
            "Failed to parse emit statement: {:?}",
            program.err()
        );
        let p = program.unwrap();
        if let Item::Function(f) = &p.items[0] {
            assert_eq!(f.body.stmts.len(), 2);
            if let Stmt::Emit { event, args } = &f.body.stmts[0] {
                assert_eq!(event, "Transfer");
                assert_eq!(args.len(), 1);
            } else {
                panic!("Expected Emit statement, got: {:?}", f.body.stmts[0]);
            }
        } else {
            panic!("Expected function");
        }
    }

    #[test]
    fn test_parse_ghost_statement() {
        let src = r#"
fn swap(x: u256, y: u256) -> u256
    where { x > 0, y > 0 }
{
    ghost k: u256 = x * y;
    return x;
}
"#;
        let program = parse_program(src);
        assert!(
            program.is_ok(),
            "Failed to parse ghost statement: {:?}",
            program.err()
        );
        let p = program.unwrap();
        if let Item::Function(f) = &p.items[0] {
            assert_eq!(f.body.stmts.len(), 2);
            if let Stmt::Ghost { name, ty, .. } = &f.body.stmts[0] {
                assert_eq!(name, "k");
                assert!(matches!(ty, Type::U256));
            } else {
                panic!("Expected Ghost statement, got: {:?}", f.body.stmts[0]);
            }
        } else {
            panic!("Expected function");
        }
    }
}

fn sequence_literal(pair: pest::iterators::Pair<Rule>) -> Result<Expr, String> {
    match pair.as_rule() {
        Rule::string_lit => {
            let raw = pair.as_str();
            let inner = &raw[1..raw.len() - 1];
            let mut s = String::new();
            let mut chars = inner.chars();
            while let Some(c) = chars.next() {
                if c != '\\' {
                    s.push(c);
                    continue;
                }
                s.push(match chars.next() {
                    Some('n') => '\n',
                    Some('t') => '\t',
                    Some('r') => '\r',
                    Some('0') => '\0',
                    Some('"') => '"',
                    Some('\\') => '\\',
                    Some(other) => return Err(format!("Invalid escape \\{other}")),
                    None => return Err("Incomplete escape".into()),
                });
            }
            Ok(Expr::StringLit(s))
        }
        Rule::array_lit => pair
            .into_inner()
            .map(|pair| {
                let value = parse_expr(pair)?;
                Ok(crate::core::typechecker::fold_array_element(value))
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Expr::ArrayLit),
        _ => Err("Invalid array literal".into()),
    }
}
