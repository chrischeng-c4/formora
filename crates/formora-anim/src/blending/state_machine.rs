//! State machine transition condition parser and evaluator.
//! Reuses `crate::driver::parse_expression` / `eval_expression` for arithmetic sub-expressions,
//! adding comparison operators (`<`, `<=`, `>`, `>=`, `==`, `!=`) and logical `&&` / `||`.
use crate::driver::{Expr, eval_expression, parse_expression};
use formora_core::error::{Code, Error};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Condition {
    Cmp { left: Expr, op: CmpOp, right: Expr },
    And(Box<Condition>, Box<Condition>),
    Or(Box<Condition>, Box<Condition>),
    Value(Expr),
}

/// Parses a boolean transition condition over `allowed_params`.
pub fn parse_condition(
    source: &str,
    path: &str,
    allowed_params: &BTreeSet<String>,
) -> Result<Condition, Error> {
    let trimmed = strip_outer_parens(source.trim());
    if trimmed.is_empty() {
        return Err(Error::new(
            Code::AnimExpressionInvalid,
            path,
            "transition condition cannot be empty",
        ));
    }
    if let Some((lhs, rhs)) = split_top_level(trimmed, "||") {
        let a = parse_condition(lhs, path, allowed_params)?;
        let b = parse_condition(rhs, path, allowed_params)?;
        return Ok(Condition::Or(Box::new(a), Box::new(b)));
    }
    if let Some((lhs, rhs)) = split_top_level(trimmed, "&&") {
        let a = parse_condition(lhs, path, allowed_params)?;
        let b = parse_condition(rhs, path, allowed_params)?;
        return Ok(Condition::And(Box::new(a), Box::new(b)));
    }
    for (tok, op) in [
        ("<=", CmpOp::Le),
        (">=", CmpOp::Ge),
        ("==", CmpOp::Eq),
        ("!=", CmpOp::Ne),
        ("<", CmpOp::Lt),
        (">", CmpOp::Gt),
    ] {
        if let Some((lhs, rhs)) = split_top_level(trimmed, tok) {
            let left = parse_expression(lhs.trim(), path, Some(allowed_params))?;
            let right = parse_expression(rhs.trim(), path, Some(allowed_params))?;
            return Ok(Condition::Cmp { left, op, right });
        }
    }
    // Fallback: nonzero numeric expression is truthy.
    let expr = parse_expression(trimmed, path, Some(allowed_params))?;
    Ok(Condition::Value(expr))
}

/// Evaluates a parsed condition against current parameter values.
pub fn eval_condition(
    cond: &Condition,
    vars: &BTreeMap<String, f64>,
    path: &str,
) -> Result<bool, Error> {
    match cond {
        Condition::Or(a, b) => Ok(eval_condition(a, vars, path)? || eval_condition(b, vars, path)?),
        Condition::And(a, b) => {
            Ok(eval_condition(a, vars, path)? && eval_condition(b, vars, path)?)
        }
        Condition::Cmp { left, op, right } => {
            let a = eval_expression(left, vars, path)?;
            let b = eval_expression(right, vars, path)?;
            Ok(match op {
                CmpOp::Lt => a < b,
                CmpOp::Le => a <= b,
                CmpOp::Gt => a > b,
                CmpOp::Ge => a >= b,
                CmpOp::Eq => libm::fabs(a - b) <= 1e-12,
                CmpOp::Ne => libm::fabs(a - b) > 1e-12,
            })
        }
        Condition::Value(expr) => Ok(libm::fabs(eval_expression(expr, vars, path)?) > 1e-12),
    }
}

/// Strips balanced outer parentheses enclosing the entire expression.
fn strip_outer_parens(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim();
        let bytes = trimmed.as_bytes();
        if bytes.len() < 2 || bytes[0] != b'(' || bytes[bytes.len() - 1] != b')' {
            return trimmed;
        }
        let mut depth = 0usize;
        let mut wraps_all = true;
        for (i, &b) in bytes.iter().enumerate() {
            match b {
                b'(' => depth += 1,
                b')' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 && i + 1 < bytes.len() {
                        wraps_all = false;
                        break;
                    }
                }
                _ => {}
            }
        }
        if wraps_all && depth == 0 {
            s = &trimmed[1..trimmed.len() - 1];
        } else {
            return trimmed;
        }
    }
}

/// Splits `s` on the first top-level (paren-depth 0) occurrence of `op`.
fn split_top_level<'a>(s: &'a str, op: &str) -> Option<(&'a str, &'a str)> {
    let bytes = s.as_bytes();
    let op_bytes = op.as_bytes();
    let mut depth = 0usize;
    let mut i = 0usize;
    while i + op_bytes.len() <= bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            _ if depth == 0 && &bytes[i..i + op_bytes.len()] == op_bytes => {
                // Avoid splitting "<=" on "<" or ">=" on ">".
                if (op == "<" || op == ">") && bytes.get(i + 1) == Some(&b'=') {
                    i += 2;
                    continue;
                }
                return Some((&s[..i], &s[i + op_bytes.len()..]));
            }
            _ => {}
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_evaluates_comparisons_and_logic() {
        let allowed = BTreeSet::from(["speed".to_owned(), "grounded".to_owned()]);
        let vars = BTreeMap::from([("speed".to_owned(), 3.0), ("grounded".to_owned(), 1.0)]);
        let c1 = parse_condition("speed > 2.5 && grounded == 1", "/condition", &allowed).unwrap();
        assert!(eval_condition(&c1, &vars, "/condition").unwrap());
        let c2 = parse_condition("speed <= 2.0 || grounded != 1", "/condition", &allowed).unwrap();
        assert!(!eval_condition(&c2, &vars, "/condition").unwrap());
        let c3 = parse_condition(
            "(speed > 2.5 || grounded == 0) && (speed < 5.0)",
            "/condition",
            &allowed,
        )
        .unwrap();
        assert!(eval_condition(&c3, &vars, "/condition").unwrap());
        let c4 = parse_condition(
            "(speed > 10.0 || grounded == 0) && speed < 5.0",
            "/condition",
            &allowed,
        )
        .unwrap();
        assert!(!eval_condition(&c4, &vars, "/condition").unwrap());
    }
}
