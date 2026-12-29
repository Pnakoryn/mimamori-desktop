//! Compiled conditions (mimamori's `rule.go`: `condition`).

use regex::Regex;

use super::candidate::{Candidate, FieldKind, Get, format_size, lookup, parse_size};
use super::text::{format_float, go_lower, parse_float, quote, translate};
use super::{Error, Op, RuleCondition};

/// A compiled [`RuleCondition`]: the field resolved, the value parsed.
#[derive(Debug, Clone)]
pub struct Condition {
    name: String,
    get: Get,
    size: bool,
    op: Op,
    raw: String,
    /// Lower-cased for string operators.
    want_s: String,
    want_n: f64,
    want_b: bool,
    re: Option<Regex>,
}

/// Go's `strconv.ParseBool`.
fn parse_bool(s: &str) -> Option<bool> {
    match s {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

/// Compiles a regex written in Go's syntax; the error text is `error parsing regexp: ...`.
fn compile_regex(pattern: &str) -> Result<Regex, String> {
    translate(pattern)
        .and_then(|p| Regex::new(&p).map_err(|e| e.to_string()))
        .map_err(|e| format!("error parsing regexp: {e}"))
}

impl Condition {
    /// Checks a stored condition and parses its value.
    ///
    /// # Errors
    /// An unknown field, an operator the field's kind does not accept, a regex that does
    /// not compile, or a value that is not a number, size or bool.
    pub fn compile(c: &RuleCondition) -> Result<Condition, Error> {
        let Some(def) = lookup(&c.field) else {
            return Err(Error::new(format!("unknown field {}", quote(&c.field))));
        };
        let kind = def.get.kind();
        let Some(op) = Op::parse(&c.op).filter(|op| kind.ops().contains(op)) else {
            return Err(Error::new(format!(
                "operator {} does not apply to {} field {}",
                quote(&c.op),
                kind.as_str(),
                quote(&c.field)
            )));
        };
        let mut cond = Condition {
            name: c.field.clone(),
            get: def.get,
            size: def.size,
            op,
            raw: c.value.clone(),
            want_s: String::new(),
            want_n: 0.0,
            want_b: false,
            re: None,
        };
        let bad = |what: &str| {
            Error::new(format!(
                "field {}: bad {what} {}",
                quote(&c.field),
                quote(&c.value)
            ))
        };
        match kind {
            FieldKind::String => {
                if op == Op::Regex {
                    let re = compile_regex(&c.value)
                        .map_err(|e| Error::new(format!("field {}: {e}", quote(&c.field))))?;
                    cond.re = Some(re);
                }
                cond.want_s = go_lower(&c.value);
            }
            FieldKind::Number => {
                let n = if def.size {
                    parse_size(&c.value).ok()
                } else {
                    parse_float(c.value.trim())
                };
                cond.want_n = n.ok_or_else(|| bad("number"))?;
            }
            FieldKind::Bool => {
                cond.want_b = parse_bool(c.value.trim()).ok_or_else(|| bad("bool"))?;
            }
        }
        Ok(cond)
    }

    /// Whether the candidate satisfies the condition.
    #[must_use]
    #[allow(clippy::float_cmp)] // Go compares the floats exactly
    pub fn eval(&self, cand: &Candidate) -> bool {
        match self.get {
            Get::N(f) => {
                let got = f(cand);
                let want = self.want_n;
                match self.op {
                    Op::Eq => got == want,
                    // An unknown value (NaN) matches no operator, "ne" included.
                    Op::Ne => !got.is_nan() && got != want,
                    Op::Gt => got > want,
                    Op::Ge => got >= want,
                    Op::Lt => got < want,
                    Op::Le => got <= want,
                    _ => false,
                }
            }
            Get::B(f) => (f(cand) == self.want_b) == (self.op == Op::Eq),
            Get::S(f) => {
                let got = f(cand);
                if self.op == Op::Regex {
                    return self.re.as_ref().is_some_and(|re| re.is_match(&got));
                }
                let s = go_lower(&got);
                let w = self.want_s.as_str();
                match self.op {
                    Op::Eq => s == w,
                    Op::Ne => s != w,
                    Op::Begins => s.starts_with(w),
                    Op::Ends => s.ends_with(w),
                    Op::Contains => s.contains(w),
                    Op::NotContains => !s.contains(w),
                    _ => false,
                }
            }
        }
    }

    /// Explains the condition against a candidate: `release.seeders 0 < 1`.
    #[must_use]
    pub fn describe(&self, cand: &Candidate) -> String {
        let (g, w) = match self.get {
            Get::N(f) => {
                let got = f(cand);
                if self.size {
                    (format_size(got), format_size(self.want_n))
                } else {
                    (format_float(got), format_float(self.want_n))
                }
            }
            Get::B(f) => (f(cand).to_string(), self.want_b.to_string()),
            Get::S(f) => {
                let w = if self.op == Op::Regex {
                    format!("/{}/", self.raw)
                } else {
                    quote(&self.raw)
                };
                (quote(&f(cand)), w)
            }
        };
        if matches!(self.get, Get::B(_)) && self.op == Op::Eq {
            return format!("{} {g}", self.name);
        }
        format!("{} {g} {} {w}", self.name, self.op.symbol())
    }
}
