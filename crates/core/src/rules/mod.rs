//! Rule conditions: the candidate release a rule looks at, the fields a condition can test
//! and the compiled rule that says whether a candidate matches and why. Ported from
//! mimamori's `internal/rules` (`candidate.go`, `rule.go`); the differences from Go are in
//! `docs/decisions/2026-12-16-29-rules-port.md`.
//!
//! A rule is a stored row (name, action, match mode, scope, conditions); each condition
//! tests one field of a candidate (`release.size`, `episode.group`, `match.identified`, ...)
//! with an operator and a value written as text. Compiling checks the row and parses the
//! values. String comparisons ignore case, except `regex` (use `(?i)`).

use std::fmt;

mod candidate;
mod condition;
mod engine;
mod media;
mod preset;
mod text;

pub use candidate::{
    Candidate, FieldKind, FieldSpec, Local, Release, Series, field, fields, format_resolution,
    format_size, parse_resolution, parse_size,
};
pub use condition::Condition;
pub use engine::{
    BlockedRelease, Bucket, Decision, Engine, GroupLock, GroupPriority, LockOrigin, Verdict,
    ordinal, utc_date,
};
pub use media::{Criterion, MediaClass, MediaConfig, MediaPrefs, Policy, Ranking, default_ranking};
pub use preset::{
    Language, MIN_SEEDERS, Preferences, Preset, SETTING_PRESET, SETTING_RANKING,
    UPGRADE_MAX_PER_EPISODE, UPGRADE_VERSIONS_AFTER_CUTOFF, Upgrades, apply_language, apply_preset,
    default_rules, detect_language, detect_preset,
};

use text::quote;

/// A rule or condition that does not compile; the text is mimamori's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(String);

impl Error {
    pub(crate) fn new(msg: String) -> Error {
        Error(msg)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// A condition operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    /// `eq`
    Eq,
    /// `ne`
    Ne,
    /// `gt`
    Gt,
    /// `ge`
    Ge,
    /// `lt`
    Lt,
    /// `le`
    Le,
    /// `begins`
    Begins,
    /// `ends`
    Ends,
    /// `contains`
    Contains,
    /// `not_contains`
    NotContains,
    /// `regex`
    Regex,
}

impl Op {
    /// The operator named `s` (exactly: `EQ` is unknown).
    #[must_use]
    pub fn parse(s: &str) -> Option<Op> {
        Some(match s {
            "eq" => Op::Eq,
            "ne" => Op::Ne,
            "gt" => Op::Gt,
            "ge" => Op::Ge,
            "lt" => Op::Lt,
            "le" => Op::Le,
            "begins" => Op::Begins,
            "ends" => Op::Ends,
            "contains" => Op::Contains,
            "not_contains" => Op::NotContains,
            "regex" => Op::Regex,
            _ => return None,
        })
    }

    /// The operator's name as stored.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Op::Eq => "eq",
            Op::Ne => "ne",
            Op::Gt => "gt",
            Op::Ge => "ge",
            Op::Lt => "lt",
            Op::Le => "le",
            Op::Begins => "begins",
            Op::Ends => "ends",
            Op::Contains => "contains",
            Op::NotContains => "not_contains",
            Op::Regex => "regex",
        }
    }

    /// The operator as `describe` prints it.
    #[must_use]
    pub fn symbol(self) -> &'static str {
        match self {
            Op::Eq => "=",
            Op::Ne => "≠",
            Op::Gt => ">",
            Op::Ge => "≥",
            Op::Lt => "<",
            Op::Le => "≤",
            Op::Begins => "begins with",
            Op::Ends => "ends with",
            Op::Contains => "contains",
            Op::NotContains => "does not contain",
            Op::Regex => "matches",
        }
    }
}

/// What a rule does with the candidates it matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// A match rejects the candidate.
    Discard,
    /// The select rules in scope form an allow-list.
    Select,
    /// A requirement (scoped to series) or the first ranking criterion (global).
    Prefer,
}

impl Action {
    /// The action named `s` (exactly).
    #[must_use]
    pub fn parse(s: &str) -> Option<Action> {
        match s {
            "discard" => Some(Action::Discard),
            "select" => Some(Action::Select),
            "prefer" => Some(Action::Prefer),
            _ => None,
        }
    }

    /// The action's name as stored.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Action::Discard => "discard",
            Action::Select => "select",
            Action::Prefer => "prefer",
        }
    }
}

/// How a rule combines its conditions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchMode {
    /// Every condition must match.
    All,
    /// One matching condition is enough.
    Any,
}

impl MatchMode {
    /// The mode named `s` (exactly; the empty string is not one, [`Rule::compile`] reads it
    /// as `all`).
    #[must_use]
    pub fn parse(s: &str) -> Option<MatchMode> {
        match s {
            "all" => Some(MatchMode::All),
            "any" => Some(MatchMode::Any),
            _ => None,
        }
    }

    /// The mode's name as stored.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            MatchMode::All => "all",
            MatchMode::Any => "any",
        }
    }
}

/// A stored rule condition (mimamori's `store.RuleCondition`): text, checked by compiling.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct RuleCondition {
    /// The field's name, e.g. `release.size`.
    pub field: String,
    /// The operator's name.
    pub op: String,
    /// The comparison value as written.
    pub value: String,
}

/// A stored rule (mimamori's `store.Rule`), as stored: text, checked by compiling.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoredRule {
    /// The row ID.
    pub id: i64,
    /// The rule's name.
    pub name: String,
    /// Whether the rule runs.
    pub enabled: bool,
    /// Higher runs first.
    pub priority: i32,
    /// `discard`, `select` or `prefer`.
    pub action: String,
    /// `all` or `any`; empty reads as `all`.
    pub match_mode: String,
    /// Series IDs the rule applies to; empty for every series.
    pub scope: Vec<i64>,
    /// The conditions.
    pub conditions: Vec<RuleCondition>,
}

/// A compiled, validated [`StoredRule`].
#[derive(Debug, Clone)]
pub struct Rule {
    /// The row ID.
    pub id: i64,
    /// The rule's name.
    pub name: String,
    /// Whether the rule runs.
    pub enabled: bool,
    /// Higher runs first.
    pub priority: i32,
    /// What the rule does with the candidates it matches.
    pub action: Action,
    /// How the conditions combine.
    pub match_mode: MatchMode,
    /// Series IDs the rule applies to, sorted; empty for every series.
    pub scope: Vec<i64>,
    conds: Vec<Condition>,
}

impl Rule {
    /// Validates a stored rule and prepares it for evaluation.
    ///
    /// # Errors
    /// A blank name, an unknown action or match mode, no conditions, or a condition that
    /// does not compile.
    pub fn compile(sr: &StoredRule) -> Result<Rule, Error> {
        if sr.name.trim().is_empty() {
            return Err(Error::new(format!("rules: rule {} has no name", sr.id)));
        }
        let name = quote(&sr.name);
        let Some(action) = Action::parse(&sr.action) else {
            return Err(Error::new(format!(
                "rules: rule {name}: unknown action {}",
                quote(&sr.action)
            )));
        };
        let match_mode = if sr.match_mode.is_empty() {
            MatchMode::All
        } else {
            MatchMode::parse(&sr.match_mode).ok_or_else(|| {
                Error::new(format!(
                    "rules: rule {name}: unknown match {}",
                    quote(&sr.match_mode)
                ))
            })?
        };
        if sr.conditions.is_empty() {
            return Err(Error::new(format!("rules: rule {name} has no conditions")));
        }
        let mut conds = Vec::with_capacity(sr.conditions.len());
        for (i, c) in sr.conditions.iter().enumerate() {
            let cc = Condition::compile(c)
                .map_err(|e| Error::new(format!("rules: rule {name} condition {}: {e}", i + 1)))?;
            conds.push(cc);
        }
        let mut scope = sr.scope.clone();
        scope.sort_unstable();
        Ok(Rule {
            id: sr.id,
            name: sr.name.clone(),
            enabled: sr.enabled,
            priority: sr.priority,
            action,
            match_mode,
            scope,
            conds,
        })
    }

    /// Whether the rule applies to the candidate's series.
    #[must_use]
    pub fn in_scope(&self, c: &Candidate) -> bool {
        self.scope.is_empty() || self.scope.binary_search(&c.matched.series_id).is_ok()
    }

    /// Evaluates the rule's conditions and returns what decided it: every condition for
    /// `all` (the first failing one alone when it fails), the matching ones for `any`.
    #[must_use]
    pub fn matches(&self, c: &Candidate) -> (bool, Vec<String>) {
        if self.match_mode == MatchMode::Any {
            let why: Vec<String> = self
                .conds
                .iter()
                .filter(|k| k.eval(c))
                .map(|k| k.describe(c))
                .collect();
            return (!why.is_empty(), why);
        }
        let mut why = Vec::with_capacity(self.conds.len());
        for k in &self.conds {
            if !k.eval(c) {
                return (false, vec![k.describe(c)]);
            }
            why.push(k.describe(c));
        }
        (true, why)
    }

    /// Reports a prefer rule that is a requirement: scoped to specific series, it rejects
    /// the candidates that do not match even when none does (Taiga's rule).
    #[must_use]
    pub fn strong(&self) -> bool {
        self.action == Action::Prefer && !self.scope.is_empty()
    }
}

/// Reports whether a stored rule compiles; use it before saving user edits.
///
/// # Errors
/// The error [`Rule::compile`] gives.
pub fn validate(sr: &StoredRule) -> Result<(), Error> {
    Rule::compile(sr).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(action: &str, scope: Vec<i64>) -> StoredRule {
        StoredRule {
            id: 1,
            name: "r".into(),
            action: action.into(),
            scope,
            conditions: vec![RuleCondition {
                field: "release.remake".into(),
                op: "eq".into(),
                value: "true".into(),
            }],
            ..StoredRule::default()
        }
    }

    #[test]
    fn strong_is_a_scoped_prefer() {
        let strong = |a, s| Rule::compile(&stored(a, s)).map(|r| r.strong());
        assert_eq!(strong("prefer", vec![3]), Ok(true));
        assert_eq!(strong("prefer", vec![]), Ok(false));
        assert_eq!(strong("select", vec![3]), Ok(false));
        assert_eq!(strong("discard", vec![3]), Ok(false));
    }

    #[test]
    fn errors_quote_the_name() {
        let mut sr = stored("keep", vec![]);
        sr.name = "a\tb".into();
        assert_eq!(
            validate(&sr).map_err(|e| e.to_string()),
            Err("rules: rule \"a\\tb\": unknown action \"keep\"".into())
        );
    }
}
