//! The one parser of document-number patterns
//! (docs/architecture/data-access.md#pattern).
//!
//! A pattern is literal text plus tokens:
//!
//! - `{seq:<counter>[,reset=<key>|,per=<key>|,gapless][,width=N|0N][,pad=C][,hex]}`: one
//!   counter. Options are comma-separated and their order is free.
//! - `{field:<name>}`: a field of the record, as text.
//! - `{date:FMT}`: the transaction date, with `FMT` one of `YYYY`, `YY`, `MM`,
//!   `DD`, `WW` (ISO week) or `Q`.
//!
//! A `<key>` is `date:FMT`, the name of another counter in the same pattern,
//! or else a field of the record. The generator validates a package's
//! patterns with [`parse`] at build. Pattern writers store the parsed parts
//! for the PostgreSQL renderer.

use std::error::Error;
use std::fmt;

/// The widest zero-padded counter a pattern may ask for.
pub const MAX_WIDTH: u16 = 32;

/// One parsed pattern: its parts, in pattern order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    parts: Box<[Part]>,
}

/// One part of a pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// Text rendered as written.
    Literal(Box<str>),
    /// A `{seq:...}` token.
    Counter(Counter),
    /// A `{field:<name>}` token.
    Field(Box<str>),
    /// A `{date:FMT}` token.
    Date(DateFormat),
}

/// One `{seq:...}` token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Counter {
    name: Box<str>,
    policy: Policy,
    gapless: bool,
    width: Option<u16>,
    pad: char,
    hex: bool,
}

impl Counter {
    /// The counter's name, unique within its pattern.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// When the counter starts again, or whether a key reuses its value.
    pub const fn policy(&self) -> &Policy {
        &self.policy
    }

    /// Whether an unkeyed counter returns its value on rollback.
    pub const fn gapless(&self) -> bool {
        self.gapless
    }

    /// Whether the counter takes its numbers from a PostgreSQL sequence.
    pub const fn uses_postgres_sequence(&self) -> bool {
        matches!(self.policy, Policy::Always) && !self.gapless
    }

    /// Whether the token renders an unkeyed decimal counter without padding.
    pub const fn is_bare(&self) -> bool {
        matches!(self.policy, Policy::Always)
            && self.width.is_none()
            && self.pad == '0'
            && !self.hex
    }
}

/// How a counter advances.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Policy {
    /// One counter that never resets.
    Always,
    /// `reset=<key>`: advances every call and starts at 1 for each distinct key.
    Reset(Key),
    /// `per=<key>`: one value for each distinct key, assigned on first sight.
    Per(Key),
}

impl Policy {
    /// The key the policy names, if it names one.
    pub const fn key(&self) -> Option<&Key> {
        match self {
            Self::Always => None,
            Self::Reset(key) | Self::Per(key) => Some(key),
        }
    }
}

/// What a `reset=` or `per=` option names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    /// A field of the record.
    Field(Box<str>),
    /// Another counter of the same pattern, by its rendered value.
    Counter(Box<str>),
    /// The transaction date in one format.
    Date(DateFormat),
}

/// The renderer's own date formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DateFormat {
    /// `YYYY`: four-digit year.
    Year,
    /// `YY`: two-digit year.
    ShortYear,
    /// `MM`: two-digit month.
    Month,
    /// `DD`: two-digit day of the month.
    Day,
    /// `WW`: two-digit ISO week.
    Week,
    /// `Q`: quarter, 1 to 4.
    Quarter,
}

impl DateFormat {
    /// Every format, in the order the pattern table lists them.
    pub const ALL: [Self; 6] = [
        Self::Year,
        Self::ShortYear,
        Self::Month,
        Self::Day,
        Self::Week,
        Self::Quarter,
    ];

    /// The format as a pattern spells it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Year => "YYYY",
            Self::ShortYear => "YY",
            Self::Month => "MM",
            Self::Day => "DD",
            Self::Week => "WW",
            Self::Quarter => "Q",
        }
    }
}

impl Pattern {
    /// The parts, in pattern order.
    pub fn parts(&self) -> &[Part] {
        &self.parts
    }

    /// The counters, in pattern order.
    pub fn counters(&self) -> impl Iterator<Item = &Counter> {
        self.parts.iter().filter_map(|part| match part {
            Part::Counter(counter) => Some(counter),
            _ => None,
        })
    }

    /// The counter names that use PostgreSQL sequences.
    pub fn sequence_counters(&self) -> impl Iterator<Item = &str> {
        self.counters()
            .filter(|counter| counter.uses_postgres_sequence())
            .map(Counter::name)
    }

    /// The record fields the pattern names, sorted and once each: every
    /// `{field:...}` token and every field key. A caller passes exactly these.
    pub fn fields(&self) -> Vec<&str> {
        let mut fields = self
            .parts
            .iter()
            .filter_map(|part| match part {
                Part::Field(name) => Some(&**name),
                Part::Counter(counter) => match counter.policy.key() {
                    Some(Key::Field(name)) => Some(&**name),
                    _ => None,
                },
                Part::Literal(_) | Part::Date(_) => None,
            })
            .collect::<Vec<_>>();
        fields.sort_unstable();
        fields.dedup();
        fields
    }

    /// Whether the pattern renders a bare counter, the form integer fields use.
    pub fn is_bare_counter(&self) -> bool {
        matches!(&*self.parts, [Part::Counter(counter)] if counter.is_bare())
    }
}

/// Why a pattern does not parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatternError {
    type_: PatternErrorType,
    detail: Box<str>,
}

/// The class of a [`PatternError`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PatternErrorType {
    /// Unbalanced braces, an unknown token, or a name that is not an identifier.
    Syntax,
    /// A `date:` format outside the renderer's set.
    UnknownDateFormat,
    /// An unknown, repeated or malformed `seq` option, or `reset=` with `per=`.
    InvalidOption,
    /// A counter named twice, or a counter keyed by itself or by a cycle.
    InvalidCounter,
}

impl PatternError {
    /// The class of the refusal.
    pub const fn type_(&self) -> PatternErrorType {
        self.type_
    }

    fn new(type_: PatternErrorType, detail: impl Into<Box<str>>) -> Self {
        Self {
            type_,
            detail: detail.into(),
        }
    }
}

impl fmt::Display for PatternError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.detail)
    }
}

impl Error for PatternError {}

/// Parse one pattern.
///
/// # Errors
///
/// [`PatternError`] when the pattern is not in the grammar of the module
/// documentation.
pub fn parse(pattern: &str) -> Result<Pattern, PatternError> {
    let mut parts = Vec::new();
    let mut raw_keys = Vec::new();
    let mut rest = pattern;
    while !rest.is_empty() {
        let next = rest.find(['{', '}']).unwrap_or(rest.len());
        if next > 0 {
            parts.push(Part::Literal(rest[..next].into()));
            rest = &rest[next..];
            continue;
        }
        if rest.starts_with('}') {
            return Err(syntax(format!(
                "pattern {pattern:?} has a '}}' outside a token"
            )));
        }
        let end = rest
            .find('}')
            .ok_or_else(|| syntax(format!("pattern {pattern:?} has an unclosed token")))?;
        let body = &rest[1..end];
        if body.contains('{') {
            return Err(syntax(format!("pattern {pattern:?} nests a token")));
        }
        let (part, key) = token(body)?;
        parts.push(part);
        raw_keys.push(key);
        rest = &rest[end + 1..];
    }

    let counters = parts
        .iter()
        .filter_map(|part| match part {
            Part::Counter(counter) => Some(counter.name.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    for (index, name) in counters.iter().enumerate() {
        if counters[..index].contains(name) {
            return Err(PatternError::new(
                PatternErrorType::InvalidCounter,
                format!("pattern {pattern:?} names counter {name} twice"),
            ));
        }
    }
    // Resolve each named key now that every counter of the pattern is known.
    let tokens = parts
        .iter_mut()
        .filter(|part| !matches!(part, Part::Literal(_)));
    for (part, key) in tokens.zip(raw_keys) {
        let (Part::Counter(counter), Some(name)) = (part, key) else {
            continue;
        };
        let key = if counters.contains(&name) {
            Key::Counter(name)
        } else {
            Key::Field(name)
        };
        counter.policy = match &counter.policy {
            Policy::Reset(_) => Policy::Reset(key),
            Policy::Per(_) => Policy::Per(key),
            Policy::Always => unreachable!("only a reset= or per= option names a key"),
        };
    }
    let pattern_value = Pattern {
        parts: parts.into_boxed_slice(),
    };
    refuse_counter_cycles(&pattern_value, pattern)?;
    Ok(pattern_value)
}

/// Parse one token body: the part, and the key name its `reset=` or `per=`
/// option names, unresolved, when the option names no date.
fn token(body: &str) -> Result<(Part, Option<Box<str>>), PatternError> {
    let (type_, rest) = body
        .split_once(':')
        .ok_or_else(|| syntax(format!("token {{{body}}} has no type")))?;
    match type_ {
        "field" => Ok((Part::Field(identifier(rest, "field")?.into()), None)),
        "date" => Ok((Part::Date(date_format(rest)?), None)),
        "seq" => counter(rest),
        _ => Err(syntax(format!(
            "token {{{body}}} is not seq, field or date"
        ))),
    }
}

fn counter(body: &str) -> Result<(Part, Option<Box<str>>), PatternError> {
    let mut options = body.split(',');
    let name = identifier(options.next().unwrap_or_default(), "counter")?;
    let mut policy = Policy::Always;
    let mut key = None;
    let mut width = None;
    let mut pad = None;
    let mut hex = false;
    let mut gapless = false;
    for option in options {
        let invalid = |detail: &str| {
            PatternError::new(
                PatternErrorType::InvalidOption,
                format!("counter {name} option {option:?} {detail}"),
            )
        };
        if let Some(value) = option
            .strip_prefix("reset=")
            .or(option.strip_prefix("per="))
        {
            if policy != Policy::Always {
                return Err(invalid("is a second reset= or per="));
            }
            // A named key is a placeholder until the pattern's counters are known.
            let resolved = if let Some(format) = value.strip_prefix("date:") {
                Key::Date(date_format(format)?)
            } else {
                key = Some(identifier(value, "key")?.into());
                Key::Field("".into())
            };
            policy = if option.starts_with("reset=") {
                Policy::Reset(resolved)
            } else {
                Policy::Per(resolved)
            };
        } else if let Some(value) = option.strip_prefix("width=") {
            if width.is_some() {
                return Err(invalid("states the width twice"));
            }
            width = Some(width_value(value).ok_or_else(|| invalid("is not a width"))?);
        } else if option.len() > 1 && option.starts_with('0') {
            if width.is_some() {
                return Err(invalid("states the width twice"));
            }
            width = Some(width_value(&option[1..]).ok_or_else(|| invalid("is not a width"))?);
        } else if let Some(value) = option.strip_prefix("pad=") {
            let mut characters = value.chars();
            let (Some(character), None) = (characters.next(), characters.next()) else {
                return Err(invalid("is not one character"));
            };
            if pad.is_some() {
                return Err(invalid("states the pad twice"));
            }
            pad = Some(character);
        } else if option == "hex" {
            if hex {
                return Err(invalid("states hex twice"));
            }
            hex = true;
        } else if option == "gapless" {
            if gapless {
                return Err(invalid("states gapless twice"));
            }
            gapless = true;
        } else {
            return Err(invalid(
                "is not reset=, per=, gapless, width=, 0N, pad= or hex",
            ));
        }
    }
    if gapless && policy != Policy::Always {
        return Err(PatternError::new(
            PatternErrorType::InvalidOption,
            format!("counter {name} cannot use gapless with reset= or per="),
        ));
    }
    Ok((
        Part::Counter(Counter {
            name: name.into(),
            policy,
            gapless,
            width,
            pad: pad.unwrap_or('0'),
            hex,
        }),
        key,
    ))
}

fn width_value(value: &str) -> Option<u16> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value
        .parse::<u16>()
        .ok()
        .filter(|width| (1..=MAX_WIDTH).contains(width))
}

fn date_format(format: &str) -> Result<DateFormat, PatternError> {
    DateFormat::ALL
        .into_iter()
        .find(|candidate| candidate.as_str() == format)
        .ok_or_else(|| {
            PatternError::new(
                PatternErrorType::UnknownDateFormat,
                format!("date format {format:?} is not YYYY, YY, MM, DD, WW or Q"),
            )
        })
}

/// A field, counter or key name: lowercase ASCII letters, digits and `_`,
/// not starting with a digit.
fn identifier<'a>(name: &'a str, what: &str) -> Result<&'a str, PatternError> {
    let mut bytes = name.bytes();
    let valid = bytes
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first == b'_')
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
    if valid {
        Ok(name)
    } else {
        Err(syntax(format!("{what} name {name:?} is not an identifier")))
    }
}

/// Refuse a counter keyed by itself, or by a chain of counters that returns
/// to it: nothing could render first.
fn refuse_counter_cycles(pattern: &Pattern, text: &str) -> Result<(), PatternError> {
    let key_of = |name: &str| {
        pattern
            .counters()
            .find(|counter| &*counter.name == name)
            .and_then(|counter| match counter.policy.key() {
                Some(Key::Counter(next)) => Some(next.clone()),
                _ => None,
            })
    };
    for counter in pattern.counters() {
        let mut current = counter.name.clone();
        for _ in 0..pattern.counters().count() {
            match key_of(&current) {
                Some(next) if next == counter.name => {
                    return Err(PatternError::new(
                        PatternErrorType::InvalidCounter,
                        format!("pattern {text:?} keys counter {} by itself", counter.name),
                    ));
                }
                Some(next) => current = next,
                None => break,
            }
        }
    }
    Ok(())
}

fn syntax(detail: String) -> PatternError {
    PatternError::new(PatternErrorType::Syntax, detail)
}

/// Encode parsed parts for the PostgreSQL renderer.
pub fn postgres_parts(pattern: &Pattern) -> serde_json::Value {
    use serde_json::json;

    let iso_year = pattern.parts.iter().any(|part| match part {
        Part::Date(DateFormat::Week) => true,
        Part::Counter(counter) => matches!(counter.policy.key(), Some(Key::Date(DateFormat::Week))),
        _ => false,
    });
    let date_token = |format: DateFormat| match (format, iso_year) {
        (DateFormat::Year, true) => "IYYY",
        (DateFormat::ShortYear, true) => "IY",
        (DateFormat::Week, _) => "IW",
        _ => format.as_str(),
    };
    let parts: Vec<_> = pattern
        .parts
        .iter()
        .map(|part| match part {
            Part::Literal(text) => json!({"literal": text.as_ref()}),
            Part::Field(field) => json!({"field": field.as_ref()}),
            Part::Date(format) => json!({"date": date_token(*format)}),
            Part::Counter(counter) => json!({"counter": counter.name()}),
        })
        .collect();
    let counters: Vec<_> = counter_order(pattern)
        .into_iter()
        .map(|counter| {
            let (key_field, key_counter, key_date) = match counter.policy.key() {
                Some(Key::Field(name)) => (Some(name.as_ref()), None, None),
                Some(Key::Counter(name)) => (None, Some(name.as_ref()), None),
                Some(Key::Date(format)) => (None, None, Some(date_token(*format))),
                None => (None, None, None),
            };
            json!({
                "name": counter.name(),
                "key_field": key_field,
                "key_counter": key_counter,
                "key_date": key_date,
                "per": matches!(counter.policy, Policy::Per(_)),
                "sequence": counter.uses_postgres_sequence(),
                "width": counter.width.unwrap_or(0),
                "pad": counter.pad,
                "hex": counter.hex,
            })
        })
        .collect();
    json!({"fields": pattern.fields(), "counters": counters, "parts": parts})
}

/// The counters of `pattern` in name order, each after the counter its key
/// names. The parser refuses a cycle, so the order is total.
fn counter_order(pattern: &Pattern) -> Vec<&Counter> {
    let mut pending = pattern.counters().collect::<Vec<_>>();
    pending.sort_by(|left, right| left.name().cmp(right.name()));
    let mut ordered = Vec::<&Counter>::with_capacity(pending.len());
    while !pending.is_empty() {
        let ready = pending
            .iter()
            .position(|counter| match counter.policy().key() {
                Some(Key::Counter(other)) => ordered.iter().any(|done| done.name() == &**other),
                _ => true,
            })
            .expect("the parser refuses a counter cycle");
        ordered.push(pending.remove(ready));
    }
    ordered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_spec_examples_parse() {
        let pattern = parse("P-{seq:po,width=8}").unwrap();
        assert_eq!(pattern.parts()[0], Part::Literal("P-".into()));
        let po = pattern.counters().next().unwrap();
        assert_eq!((po.name(), po.width, po.pad), ("po", Some(8), '0'));
        assert!(pattern.fields().is_empty());

        let pattern = parse("{field:facility}-PO-{seq:po,reset=facility,width=6}").unwrap();
        assert_eq!(pattern.fields(), ["facility"]);
        assert_eq!(
            pattern.counters().next().unwrap().policy(),
            &Policy::Reset(Key::Field("facility".into()))
        );

        let pattern = parse("{date:YY}-{seq:po,reset=date:YY}").unwrap();
        assert_eq!(
            pattern.counters().next().unwrap().policy(),
            &Policy::Reset(Key::Date(DateFormat::ShortYear))
        );
        assert!(pattern.fields().is_empty());

        let pattern =
            parse("B{seq:batch,per=batch_id,width=4}-{seq:line,reset=batch,width=3}").unwrap();
        let counters = pattern.counters().collect::<Vec<_>>();
        assert_eq!(
            counters[0].policy(),
            &Policy::Per(Key::Field("batch_id".into()))
        );
        assert_eq!(
            counters[1].policy(),
            &Policy::Reset(Key::Counter("batch".into()))
        );
        assert_eq!(pattern.fields(), ["batch_id"]);
    }

    #[test]
    fn options_are_order_free_and_take_the_shorthand_width() {
        let pattern = parse("{seq:n,hex,pad=_,08}").unwrap();
        let n = pattern.counters().next().unwrap();
        assert_eq!((n.width, n.pad, n.hex), (Some(8), '_', true));
        assert!(!pattern.is_bare_counter());
        assert!(parse("{seq:n}").unwrap().is_bare_counter());
        assert!(!parse("N{seq:n}").unwrap().is_bare_counter());
    }

    #[test]
    fn gapless_uses_the_transactional_counter() {
        let pattern = parse("{seq:g,gapless}{seq:n}{seq:r,reset=date:YY}").unwrap();
        assert!(pattern.counters().next().unwrap().gapless());
        assert_eq!(pattern.sequence_counters().collect::<Vec<_>>(), ["n"]);
        assert!(parse("{seq:g,gapless}").unwrap().is_bare_counter());
    }

    #[test]
    fn refusals_carry_their_type() {
        for (pattern, type_) in [
            ("{date:YYYYMM}", PatternErrorType::UnknownDateFormat),
            ("{seq:n,reset=date:HH}", PatternErrorType::UnknownDateFormat),
            ("{seq:n", PatternErrorType::Syntax),
            ("a}b", PatternErrorType::Syntax),
            ("{when:now}", PatternErrorType::Syntax),
            ("{seq:N}", PatternErrorType::Syntax),
            ("{seq:n,step=2}", PatternErrorType::InvalidOption),
            ("{seq:n,width=0}", PatternErrorType::InvalidOption),
            ("{seq:n,width=4,05}", PatternErrorType::InvalidOption),
            ("{seq:n,reset=a,per=b}", PatternErrorType::InvalidOption),
            ("{seq:n,gapless,reset=a}", PatternErrorType::InvalidOption),
            ("{seq:n,per=a,gapless}", PatternErrorType::InvalidOption),
            ("{seq:n,gapless,gapless}", PatternErrorType::InvalidOption),
            ("{seq:n,pad=ab}", PatternErrorType::InvalidOption),
            ("{seq:n}{seq:n}", PatternErrorType::InvalidCounter),
            ("{seq:n,reset=n}", PatternErrorType::InvalidCounter),
            (
                "{seq:a,reset=b}{seq:b,per=a}",
                PatternErrorType::InvalidCounter,
            ),
        ] {
            assert_eq!(
                parse(pattern).expect_err(pattern).type_(),
                type_,
                "{pattern}"
            );
        }
    }
}
