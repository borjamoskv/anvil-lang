use crate::core::{ast::*, word::U256};

pub(super) const RUNTIME: &str = include_str!("../../core/word.rs");
pub(super) fn literal(decimal: &str) -> String {
    let value = U256::from_decimal(decimal).expect("checked u256 literal");
    format!("U256({:?})", value.0)
}

pub(super) fn required(program: &Program) -> bool {
    program.items.iter().any(item_uses_u256_or_big_literal)
}

fn item_uses_u256_or_big_literal(item: &Item) -> bool {
    match item {
        Item::Function(f) => {
            f.params.iter().any(|p| type_uses_u256(&p.ty))
                || f.return_type.as_ref().is_some_and(type_uses_u256)
                || block_uses_u256_or_big_literal(&f.body)
        }
        Item::Struct(s) => s.fields.iter().any(|f| type_uses_u256(&f.ty)),
        Item::Const(c) => type_uses_u256(&c.ty) || expr_uses_big_literal(&c.value),
        Item::Contract(c) => {
            c.state_vars.iter().any(|sv| {
                type_uses_u256(&sv.ty) || sv.default.as_ref().is_some_and(expr_uses_big_literal)
            }) || c
                .functions
                .iter()
                .any(|f| item_uses_u256_or_big_literal(&Item::Function(f.clone())))
        }
        Item::GhostVar(g) => type_uses_u256(&g.ty) || expr_uses_big_literal(&g.value),
    }
}

fn type_uses_u256(ty: &Type) -> bool {
    match ty {
        Type::U256 => true,
        Type::Array(inner) | Type::Option(inner) => type_uses_u256(inner),
        Type::Map(key, value) | Type::Result(key, value) => {
            type_uses_u256(key) || type_uses_u256(value)
        }
        _ => false,
    }
}

fn block_uses_u256_or_big_literal(block: &Block) -> bool {
    block.stmts.iter().any(|stmt| match stmt {
        Stmt::Let { ty, value, .. } => {
            ty.as_ref().is_some_and(type_uses_u256) || expr_uses_big_literal(value)
        }
        Stmt::Assign { value, .. } | Stmt::Ghost { value, .. } => expr_uses_big_literal(value),
        Stmt::Return(Some(expr))
        | Stmt::Assert {
            condition: expr, ..
        } => expr_uses_big_literal(expr),
        Stmt::If {
            condition,
            then_block,
            else_block,
        } => {
            expr_uses_big_literal(condition)
                || block_uses_u256_or_big_literal(then_block)
                || else_block
                    .as_ref()
                    .is_some_and(block_uses_u256_or_big_literal)
        }
        Stmt::While {
            condition, body, ..
        } => expr_uses_big_literal(condition) || block_uses_u256_or_big_literal(body),
        Stmt::Emit { args, .. } => args.iter().any(expr_uses_big_literal),
        Stmt::Expr(expr) => expr_uses_big_literal(expr),
        _ => false,
    })
}

fn expr_uses_big_literal(expr: &Expr) -> bool {
    match expr {
        Expr::BigIntLit(_) => true,
        Expr::ArrayLit(xs) => xs.iter().any(expr_uses_big_literal),
        Expr::BinOp { left, right, .. } => {
            expr_uses_big_literal(left) || expr_uses_big_literal(right)
        }
        Expr::UnaryOp { operand, .. } => expr_uses_big_literal(operand),
        Expr::FnCall { args, .. } => args.iter().any(expr_uses_big_literal),
        Expr::MethodCall { object, args, .. } => {
            expr_uses_big_literal(object) || args.iter().any(expr_uses_big_literal)
        }
        Expr::FieldAccess { object, .. } => expr_uses_big_literal(object),
        Expr::Index { object, index } => {
            expr_uses_big_literal(object) || expr_uses_big_literal(index)
        }
        Expr::If {
            condition,
            then_block,
            else_block,
        } => {
            expr_uses_big_literal(condition)
                || block_uses_u256_or_big_literal(then_block)
                || else_block
                    .as_ref()
                    .is_some_and(block_uses_u256_or_big_literal)
        }
        Expr::Block(block) => block_uses_u256_or_big_literal(block),
        _ => false,
    }
}
