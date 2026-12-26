//! Recursive-descent safe expression parser, evaluator and driver cycle detection.
//! See `docs/animation.md#drivers`.
use formora_core::anim::{Driver, MAX_EXPRESSION_CHARS, MAX_EXPRESSION_DEPTH};
use formora_core::error::{Code, Error, quoted};
use serde_json::{Map, json};
use std::collections::{BTreeMap, BTreeSet};

/// Compiled expression AST.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Number(f64),
    Var(String),
    Neg(Box<Expr>),
    BinOp {
        op: BinOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Call {
        func: Func,
        args: Vec<Expr>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Func {
    Min,
    Max,
    Abs,
    Clamp,
    Sin,
    Cos,
}

impl Func {
    fn from_name(name: &str) -> Option<(Self, usize)> {
        match name {
            "min" => Some((Self::Min, 2)),
            "max" => Some((Self::Max, 2)),
            "abs" => Some((Self::Abs, 1)),
            "clamp" => Some((Self::Clamp, 3)),
            "sin" => Some((Self::Sin, 1)),
            "cos" => Some((Self::Cos, 1)),
            _ => None,
        }
    }
}

fn expr_err(path: &str, offset: usize, message: impl Into<String>) -> Error {
    let message = message.into();
    Error::new(
        Code::AnimExpressionInvalid,
        path,
        format!("expression error at offset {offset}: {message}"),
    )
    .details(Map::from_iter([("offset".into(), json!(offset))]))
}

struct Parser<'a> {
    src: &'a str,
    pos: usize,
    depth: usize,
    path: &'a str,
    allowed_vars: Option<&'a BTreeSet<String>>,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str, path: &'a str, allowed_vars: Option<&'a BTreeSet<String>>) -> Self {
        Self {
            src,
            pos: 0,
            depth: 0,
            path,
            allowed_vars,
        }
    }

    fn char_offset(&self) -> usize {
        self.src[..self.pos].chars().count()
    }

    fn skip_ws(&mut self) {
        while let Some(ch) = self.peek_char() {
            if ch.is_ascii_whitespace() {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
    }

    fn peek_char(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn enter_depth(&mut self, offset: usize) -> Result<(), Error> {
        self.depth += 1;
        if self.depth > MAX_EXPRESSION_DEPTH {
            return Err(expr_err(
                self.path,
                offset,
                format!("nesting depth exceeds {MAX_EXPRESSION_DEPTH}"),
            ));
        }
        Ok(())
    }

    fn leave_depth(&mut self) {
        self.depth -= 1;
    }

    fn parse_add(&mut self) -> Result<Expr, Error> {
        let mut left = self.parse_mul()?;
        loop {
            self.skip_ws();
            let op = match self.peek_char() {
                Some('+') => BinOp::Add,
                Some('-') => BinOp::Sub,
                _ => break,
            };
            self.pos += 1;
            let right = self.parse_mul()?;
            left = Expr::BinOp {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_mul(&mut self) -> Result<Expr, Error> {
        let mut left = self.parse_unary()?;
        loop {
            self.skip_ws();
            let op = match self.peek_char() {
                Some('*') => BinOp::Mul,
                Some('/') => BinOp::Div,
                _ => break,
            };
            self.pos += 1;
            let right = self.parse_unary()?;
            left = Expr::BinOp {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr, Error> {
        self.skip_ws();
        match self.peek_char() {
            Some('+') => {
                let offset = self.char_offset();
                self.enter_depth(offset)?;
                self.pos += 1;
                let inner = self.parse_unary()?;
                self.leave_depth();
                Ok(inner)
            }
            Some('-') => {
                let offset = self.char_offset();
                self.enter_depth(offset)?;
                self.pos += 1;
                let inner = self.parse_unary()?;
                self.leave_depth();
                Ok(Expr::Neg(Box::new(inner)))
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Result<Expr, Error> {
        self.skip_ws();
        let offset = self.char_offset();
        let Some(ch) = self.peek_char() else {
            return Err(expr_err(self.path, offset, "unexpected end of expression"));
        };
        if ch == '(' {
            self.enter_depth(offset)?;
            self.pos += 1;
            let expr = self.parse_add()?;
            self.skip_ws();
            if self.peek_char() != Some(')') {
                return Err(expr_err(self.path, self.char_offset(), "expected ')'"));
            }
            self.pos += 1;
            self.leave_depth();
            return Ok(expr);
        }
        if ch.is_ascii_digit() || ch == '.' {
            return self.parse_number();
        }
        if ch.is_ascii_alphabetic() || ch == '_' {
            return self.parse_ident_or_call();
        }
        Err(expr_err(
            self.path,
            offset,
            format!("unexpected character '{ch}'"),
        ))
    }

    fn parse_number(&mut self) -> Result<Expr, Error> {
        let start = self.pos;
        let offset = self.char_offset();
        let mut saw_dot = false;
        while let Some(ch) = self.peek_char() {
            if ch.is_ascii_digit() {
                self.pos += 1;
            } else if ch == '.' && !saw_dot {
                saw_dot = true;
                self.pos += 1;
            } else {
                break;
            }
        }
        if let Some('e' | 'E') = self.peek_char() {
            self.pos += 1;
            if let Some('+' | '-') = self.peek_char() {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while self.peek_char().is_some_and(|c| c.is_ascii_digit()) {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return Err(expr_err(
                    self.path,
                    self.char_offset(),
                    "expected exponent digits",
                ));
            }
        }
        let text = &self.src[start..self.pos];
        let value = text
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(|| {
                expr_err(
                    self.path,
                    offset,
                    format!("invalid number {}", quoted(text)),
                )
            })?;
        Ok(Expr::Number(value))
    }

    fn parse_ident_or_call(&mut self) -> Result<Expr, Error> {
        let start = self.pos;
        let offset = self.char_offset();
        while self
            .peek_char()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            self.pos += 1;
        }
        let name = &self.src[start..self.pos];
        self.skip_ws();
        if self.peek_char() == Some('(') {
            let Some((func, expected_arity)) = Func::from_name(name) else {
                return Err(expr_err(
                    self.path,
                    offset,
                    format!("unknown function {}", quoted(name)),
                ));
            };
            self.enter_depth(offset)?;
            self.pos += 1;
            let mut args = Vec::new();
            self.skip_ws();
            if self.peek_char() != Some(')') {
                loop {
                    args.push(self.parse_add()?);
                    self.skip_ws();
                    match self.peek_char() {
                        Some(',') => self.pos += 1,
                        Some(')') => break,
                        _ => {
                            return Err(expr_err(
                                self.path,
                                self.char_offset(),
                                "expected ',' or ')' in function call",
                            ));
                        }
                    }
                }
            }
            self.pos += 1;
            self.leave_depth();
            if args.len() != expected_arity {
                return Err(expr_err(
                    self.path,
                    offset,
                    format!(
                        "function {} expects {expected_arity} arguments, got {}",
                        quoted(name),
                        args.len()
                    ),
                ));
            }
            Ok(Expr::Call { func, args })
        } else {
            if let Some(allowed) = self.allowed_vars {
                if !allowed.contains(name) {
                    return Err(expr_err(
                        self.path,
                        offset,
                        format!("unknown variable {}", quoted(name)),
                    ));
                }
            }
            Ok(Expr::Var(name.to_owned()))
        }
    }
}

/// Parses and validates a driver expression. When `allowed_vars` is `Some`, every identifier
/// referenced outside function calls must appear in `allowed_vars`.
pub fn parse_expression(
    source: &str,
    path: &str,
    allowed_vars: Option<&BTreeSet<String>>,
) -> Result<Expr, Error> {
    let char_len = source.chars().count();
    if char_len > MAX_EXPRESSION_CHARS {
        return Err(expr_err(
            path,
            MAX_EXPRESSION_CHARS,
            format!("expression length {char_len} exceeds {MAX_EXPRESSION_CHARS} characters"),
        ));
    }
    let mut parser = Parser::new(source, path, allowed_vars);
    let expr = parser.parse_add()?;
    parser.skip_ws();
    if let Some(ch) = parser.peek_char() {
        return Err(expr_err(
            path,
            parser.char_offset(),
            format!("unexpected character '{ch}'"),
        ));
    }
    Ok(expr)
}

/// Evaluates a compiled expression against variable values. Uses `libm` for `sin`/`cos`.
pub fn eval_expression(
    expr: &Expr,
    vars: &BTreeMap<String, f64>,
    path: &str,
) -> Result<f64, Error> {
    let value = match expr {
        Expr::Number(n) => *n,
        Expr::Var(name) => *vars
            .get(name)
            .ok_or_else(|| expr_err(path, 0, format!("unknown variable {}", quoted(name))))?,
        Expr::Neg(inner) => -eval_expression(inner, vars, path)?,
        Expr::BinOp { op, left, right } => {
            let a = eval_expression(left, vars, path)?;
            let b = eval_expression(right, vars, path)?;
            match op {
                BinOp::Add => a + b,
                BinOp::Sub => a - b,
                BinOp::Mul => a * b,
                BinOp::Div => {
                    if b == 0.0 {
                        return Err(Error::new(
                            Code::AnimValueNotFinite,
                            path,
                            "division by zero in driver expression",
                        ));
                    }
                    a / b
                }
            }
        }
        Expr::Call { func, args } => match func {
            Func::Min => {
                let a = eval_expression(&args[0], vars, path)?;
                let b = eval_expression(&args[1], vars, path)?;
                a.min(b)
            }
            Func::Max => {
                let a = eval_expression(&args[0], vars, path)?;
                let b = eval_expression(&args[1], vars, path)?;
                a.max(b)
            }
            Func::Abs => libm::fabs(eval_expression(&args[0], vars, path)?),
            Func::Clamp => {
                let x = eval_expression(&args[0], vars, path)?;
                let lo = eval_expression(&args[1], vars, path)?;
                let hi = eval_expression(&args[2], vars, path)?;
                x.max(lo).min(hi)
            }
            Func::Sin => libm::sin(eval_expression(&args[0], vars, path)?),
            Func::Cos => libm::cos(eval_expression(&args[0], vars, path)?),
        },
    };
    if !value.is_finite() {
        return Err(Error::new(
            Code::AnimValueNotFinite,
            path,
            "driver expression produced a non-finite value",
        ));
    }
    Ok(value)
}

/// Computes a deterministic topological evaluation order for drivers using Kahn's algorithm.
/// Returns `Code::AnimDriverCycle` if any dependency cycle exists.
pub fn topological_order(drivers: &BTreeMap<String, Driver>) -> Result<Vec<String>, Error> {
    let mut indegree: BTreeMap<&str, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();

    for (target, driver) in drivers {
        let mut deps = BTreeSet::new();
        for var_target in driver.variables.values() {
            if drivers.contains_key(var_target.as_str()) {
                deps.insert(var_target.as_str());
            }
        }
        indegree.insert(target.as_str(), deps.len());
        for dep in deps {
            dependents.entry(dep).or_default().push(target.as_str());
        }
    }

    let mut ready: BTreeSet<&str> = indegree
        .iter()
        .filter(|(_, deg)| **deg == 0)
        .map(|(target, _)| *target)
        .collect();
    let mut order = Vec::with_capacity(drivers.len());

    while let Some(node) = ready.pop_first() {
        order.push(node.to_owned());
        if let Some(children) = dependents.get(node) {
            for &child in children {
                if let Some(deg) = indegree.get_mut(child) {
                    *deg -= 1;
                    if *deg == 0 {
                        ready.insert(child);
                    }
                }
            }
        }
    }

    if order.len() != drivers.len() {
        let cycle: Vec<String> = indegree
            .into_iter()
            .filter(|(_, deg)| *deg > 0)
            .map(|(target, _)| target.to_owned())
            .collect();
        let message = format!("driver dependency cycle involving {}", cycle.join(", "));
        return Err(Error::new(Code::AnimDriverCycle, "/target", message)
            .hint("break the cycle by removing or retargeting one driver variable")
            .details(Map::from_iter([("cycle".into(), json!(cycle))])));
    }

    Ok(order)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars_set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_and_evaluates_all_operators_and_functions() {
        let allowed = vars_set(&["a", "b"]);
        let values = BTreeMap::from([("a".into(), 1.5), ("b".into(), 10.0)]);
        let eval = |src: &str| {
            let expr = parse_expression(src, "/expression", Some(&allowed)).unwrap();
            eval_expression(&expr, &values, "/expression").unwrap()
        };
        assert!((eval("clamp(a*2, 0, 5)") - 3.0).abs() <= 1e-12);
        assert!((eval("clamp(b*2, 0, 5)") - 5.0).abs() <= 1e-12);
        assert!((eval("min(a, b) + max(-2, 3) - abs(-4)") - 0.5).abs() <= 1e-12);
        assert!((eval("sin(0) + cos(0) + (2 + 3) / 2") - 3.5).abs() <= 1e-12);
        assert!((eval("+1.5e1 - -5") - 20.0).abs() <= 1e-12);
    }

    #[test]
    fn rejects_invalid_expressions_with_offset() {
        let allowed = vars_set(&["a"]);
        for bad in [
            "",
            "1 + ",
            "(1 + 2",
            "1 + 2)",
            "unknown(1)",
            "min(1)",
            "min(1, 2, 3)",
            "min(1 2)",
            "missing_var",
            "1 @ 2",
            "1e+",
            "1e9999",
        ] {
            let err = parse_expression(bad, "/expression", Some(&allowed)).unwrap_err();
            assert_eq!(err.code, Code::AnimExpressionInvalid, "{bad}: {err}");
            assert!(err.details.as_ref().unwrap().contains_key("offset"));
        }
        let too_long = "1+".repeat(600);
        assert_eq!(
            parse_expression(&too_long, "/expression", None)
                .unwrap_err()
                .code,
            Code::AnimExpressionInvalid
        );
        let too_deep = format!("{}1{}", "(".repeat(33), ")".repeat(33));
        assert_eq!(
            parse_expression(&too_deep, "/expression", None)
                .unwrap_err()
                .code,
            Code::AnimExpressionInvalid
        );
    }

    #[test]
    fn rejects_division_by_zero_and_non_finite() {
        let expr = parse_expression("1 / 0", "/expression", None).unwrap();
        assert_eq!(
            eval_expression(&expr, &BTreeMap::new(), "/expression")
                .unwrap_err()
                .code,
            Code::AnimValueNotFinite
        );
        let overflow = parse_expression("1e308 * 10", "/expression", None).unwrap();
        assert_eq!(
            eval_expression(&overflow, &BTreeMap::new(), "/expression")
                .unwrap_err()
                .code,
            Code::AnimValueNotFinite
        );
    }

    #[test]
    fn topological_sort_and_cycle_detection() {
        let mut drivers = BTreeMap::new();
        drivers.insert(
            "/entities/c/translation/0".into(),
            Driver {
                expression: "b + 1".into(),
                variables: BTreeMap::from([("b".into(), "/entities/b/translation/0".into())]),
            },
        );
        drivers.insert(
            "/entities/b/translation/0".into(),
            Driver {
                expression: "a + 1".into(),
                variables: BTreeMap::from([("a".into(), "/entities/a/translation/0".into())]),
            },
        );
        let order = topological_order(&drivers).unwrap();
        assert_eq!(
            order,
            vec!["/entities/b/translation/0", "/entities/c/translation/0"]
        );

        drivers.insert(
            "/entities/a/translation/0".into(),
            Driver {
                expression: "b + 1".into(),
                variables: BTreeMap::from([("b".into(), "/entities/b/translation/0".into())]),
            },
        );
        let err = topological_order(&drivers).unwrap_err();
        assert_eq!(err.code, Code::AnimDriverCycle);
    }
}
