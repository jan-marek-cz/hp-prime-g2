//! The computer algebra part, on top of tpt-symbolic.

use alloc::{
    format,
    string::{String, ToString},
};
use tpt_symbolic::{
    Expr, SymbolicFunc,
    calculus::{Integral, diff, integrate},
    eval::to_decimal,
    factor::factor,
    parse::parse,
    simplify::{simplify, simplify_checked},
    solve::{SolveResult, solve},
};

/// What to do with the input. Everything with an unknown is about `x`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Simplify,
    Derivative,
    Integral,
    Solve,
    Factor,
}

impl Operation {
    pub const ALL: [Operation; 5] = [
        Operation::Simplify,
        Operation::Derivative,
        Operation::Integral,
        Operation::Solve,
        Operation::Factor,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Operation::Simplify => "simplify",
            Operation::Derivative => "d/dx",
            Operation::Integral => "integrate",
            Operation::Solve => "solve",
            Operation::Factor => "factor",
        }
    }
}

pub struct Answer {
    /// The exact result, as text.
    pub exact: String,
    /// The value with 12 digits, if the result is a number that is not an
    /// integer.
    pub decimal: Option<String>,
}

pub fn calculate(input: &str, operation: Operation) -> Result<Answer, String> {
    let expr = parse(input).map_err(|error| error.to_string())?;
    let (exact, value) = match operation {
        Operation::Simplify => {
            let result = simplify_checked(&expr).map_err(|error| error.to_string())?;
            (result.to_string(), Some(result))
        }
        Operation::Derivative => {
            let result = simplify(&diff(&expr, "x").map_err(|error| error.to_string())?);
            (result.to_string(), None)
        }
        Operation::Integral => match integrate(&expr, "x") {
            Integral::Exact(result) => (format!("{} + C", simplify(&result)), None),
            _ => return Err("no closed form found".into()),
        },
        Operation::Solve => {
            let text = match solve(&expr, "x").map_err(|error| error.to_string())? {
                SolveResult::Exact(roots) => list(&roots),
                SolveResult::Partial { exact, .. } => {
                    format!("{} (and roots without closed form)", list(&exact))
                }
                SolveResult::NoSolution => "no real solution".into(),
                SolveResult::Infinite => "every x is a solution".into(),
                SolveResult::Numeric(_) => return Err("no closed form found".into()),
                _ => return Err("there is no x to solve for".into()),
            };
            (text, None)
        }
        Operation::Factor => (
            factor(&expr, "x")
                .map_err(|error| error.to_string())?
                .describe(),
            None,
        ),
    };
    let is_integer = matches!(value, Some(Expr::Const(ref n)) if n.is_integer());
    let decimal = value
        .as_ref()
        .and_then(approximate)
        .filter(|_| !is_integer)
        .map(format_decimal);
    // tpt-symbolic calls the natural logarithm `log`, the calculator's key says LN.
    let exact = exact.replace("log(", "ln(");
    Ok(Answer { exact, decimal })
}

fn list(roots: &[Expr]) -> String {
    let mut text = String::from("x = ");
    for (i, root) in roots.iter().enumerate() {
        if i > 0 {
            text.push_str(", ");
        }
        text.push_str(&root.to_string());
    }
    text
}

/// The value of an expression without variables, as a floating-point number.
fn approximate(expr: &Expr) -> Option<f64> {
    Some(match expr {
        Expr::Const(number) => to_decimal(number, 20).parse().ok()?,
        Expr::Add(terms) => terms.iter().map(approximate).sum::<Option<f64>>()?,
        Expr::Mul(factors) => factors.iter().map(approximate).product::<Option<f64>>()?,
        Expr::Pow(base, exponent) => libm::pow(approximate(base)?, approximate(exponent)?),
        Expr::Func(function, argument) => {
            let x = approximate(argument)?;
            match function {
                SymbolicFunc::Sin => libm::sin(x),
                SymbolicFunc::Cos => libm::cos(x),
                SymbolicFunc::Tan => libm::tan(x),
                SymbolicFunc::Asin => libm::asin(x),
                SymbolicFunc::Acos => libm::acos(x),
                SymbolicFunc::Atan => libm::atan(x),
                SymbolicFunc::Sinh => libm::sinh(x),
                SymbolicFunc::Cosh => libm::cosh(x),
                SymbolicFunc::Tanh => libm::tanh(x),
                SymbolicFunc::Exp => libm::exp(x),
                SymbolicFunc::Log => libm::log(x),
                SymbolicFunc::Abs => libm::fabs(x),
                _ => return None,
            }
        }
        Expr::Pi => core::f64::consts::PI,
        Expr::E => core::f64::consts::E,
        _ => return None,
    })
    .filter(|x| x.is_finite())
}

/// 12 significant digits.
fn format_decimal(x: f64) -> String {
    let magnitude = libm::fabs(x);
    if magnitude != 0.0 && !(1e-4..1e12).contains(&magnitude) {
        return format!("{x:.11e}");
    }
    let digits = 11
        - if magnitude >= 1.0 {
            libm::floor(libm::log10(magnitude)) as usize
        } else {
            0
        };
    let mut text = format!("{x:.digits$}");
    if text.contains('.') {
        while text.ends_with('0') {
            text.pop();
        }
        if text.ends_with('.') {
            text.pop();
        }
    }
    text
}
