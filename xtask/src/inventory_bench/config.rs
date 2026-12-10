//! Benchmark configuration and its validation.

use std::time::Duration;

use anyhow::{Context as _, ensure};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use wamn_scalar::canonical_numeric;

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Config {
    #[serde(deserialize_with = "field::bursts")]
    pub bursts: Vec<String>,
    #[serde(deserialize_with = "field::cooldown")]
    pub cooldown: String,
    #[serde(deserialize_with = "field::step")]
    pub step: String,
    #[serde(deserialize_with = "field::workers")]
    pub workers: Workers,
    #[serde(deserialize_with = "field::clients")]
    pub clients: usize,
    #[serde(deserialize_with = "field::mix")]
    pub mix: Mix,
    #[serde(rename = "break", deserialize_with = "field::stop")]
    pub stop: Break,
    #[serde(deserialize_with = "field::adjust")]
    pub adjust: Adjust,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Workers {
    #[serde(deserialize_with = "field::start")]
    pub start: usize,
    #[serde(deserialize_with = "field::multiply")]
    pub multiply: usize,
    #[serde(deserialize_with = "field::maximum")]
    pub maximum: usize,
}

/// A missing `mix` uses the default weights. A key missing from a given `mix` has weight zero.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Mix {
    #[serde(rename = "move")]
    #[serde(default, deserialize_with = "field::move_stock")]
    pub move_stock: u16,
    #[serde(default, deserialize_with = "field::adjust_weight")]
    pub adjust: u16,
    #[serde(default, deserialize_with = "field::status")]
    pub status: u16,
    #[serde(default, deserialize_with = "field::current_read")]
    pub current_read: u16,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Break {
    #[serde(deserialize_with = "field::error_share")]
    pub error_share: f64,
    pub throughput_gain: Gain,
    #[serde(deserialize_with = "field::p95")]
    pub p95: String,
    #[serde(deserialize_with = "field::consecutive_steps")]
    pub consecutive_steps: usize,
    #[serde(deserialize_with = "field::minimum_replies")]
    pub minimum_replies: usize,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Gain {
    numerator: u64,
    denominator: u64,
}

impl Gain {
    fn parse(text: &str) -> Option<Self> {
        let (mantissa, exponent) = match text.split_once(['e', 'E']) {
            Some((mantissa, exponent)) => (mantissa, exponent.parse::<i64>().ok()?),
            None => (text, 0),
        };
        let number = canonical_numeric(mantissa.strip_prefix('+').unwrap_or(mantissa))?;
        let unsigned = number.strip_prefix('-').unwrap_or(&number);
        let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        let digits = format!("{whole}{fraction}");
        let significant = digits.trim_start_matches('0');
        if significant.is_empty() {
            return Some(Self { numerator: 0, denominator: 1 });
        }
        if number.starts_with('-') {
            return None;
        }
        let digits = significant.trim_end_matches('0');
        let zeros = i64::try_from(significant.len() - digits.len()).ok()?;
        let places = i64::try_from(fraction.len()).ok()?.checked_sub(exponent)?.checked_sub(zeros)?;
        let denominator = 10_u64.checked_pow(u32::try_from(places).ok()?)?;
        let numerator = digits.parse().ok()?;
        (numerator <= denominator).then_some(Self { numerator, denominator })
    }

    pub fn shortfall(self, current: u128, previous: u128) -> bool {
        if previous == 0 {
            return current == 0 && self.numerator != 0;
        }
        let denominator = u128::from(self.denominator);
        let numerator = u128::from(self.numerator);
        // Split the product so a large cross-multiplied rate cannot overflow.
        let minimum = previous / denominator * numerator
            + (previous % denominator * numerator).div_ceil(denominator);
        current.checked_sub(previous).is_none_or(|actual| actual < minimum)
    }
}

impl<'de> Deserialize<'de> for Gain {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        const ERROR: &str = "break.throughput_gain must be a decimal between 0 and 1 with at most 19 fractional digits";
        let text = String::deserialize(input).map_err(|_| serde::de::Error::custom(ERROR))?;
        Self::parse(&text).ok_or_else(|| serde::de::Error::custom(ERROR))
    }
}

impl Serialize for Gain {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.denominator == 1 {
            return serializer.serialize_u64(self.numerator);
        }
        let places = self.denominator.ilog10() as usize;
        let decimal = format!("0.{:0places$}", self.numerator);
        serde_json::value::RawValue::from_string(decimal)
            .map_err(serde::ser::Error::custom)?
            .serialize(serializer)
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Adjust {
    #[serde(deserialize_with = "field::targets")]
    pub targets: [String; 2],
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bursts: ["60s", "180s", "300s"].map(str::to_owned).into(),
            cooldown: "30s".into(),
            step: "10s".into(),
            workers: Workers::default(),
            clients: 1,
            mix: Mix::default(),
            stop: Break::default(),
            adjust: Adjust::default(),
        }
    }
}

impl Default for Workers {
    fn default() -> Self {
        Self { start: 1, multiply: 2, maximum: 512 }
    }
}

impl Default for Mix {
    fn default() -> Self {
        Self { move_stock: 3, adjust: 3, status: 1, current_read: 3 }
    }
}

impl Default for Break {
    fn default() -> Self {
        Self {
            error_share: 0.01,
            throughput_gain: Gain { numerator: 5, denominator: 100 },
            p95: "2s".into(),
            consecutive_steps: 2,
            minimum_replies: 20,
        }
    }
}

impl Default for Adjust {
    fn default() -> Self {
        Self { targets: ["1000", "1001"].map(str::to_owned) }
    }
}

#[derive(Debug)]
pub(super) struct Timings {
    pub bursts: Vec<Duration>,
    pub cooldown: Duration,
    pub step: Duration,
    pub p95: Duration,
}

pub(super) fn parse(input: &str) -> anyhow::Result<(Config, Timings)> {
    let mut options = serde_saphyr::Options::default();
    options.with_snippet = false;
    let config: Config = serde_saphyr::from_str_with_options(input, options)
        .context("read inventory bench YAML")?;
    let workers = &config.workers;
    ensure!(workers.start > 0, "workers.start must be positive");
    ensure!(workers.maximum >= workers.start, "workers.maximum must be at least workers.start");
    ensure!(workers.multiply >= 2, "workers.multiply must be at least 2");
    ensure!(config.clients > 0, "clients must be positive");
    let total_weight: u32 = weights(&config.mix).into_iter().map(u32::from).sum();
    ensure!(total_weight > 0, "mix needs a positive weight");
    ensure!(total_weight <= 1_000, "mix weights must sum to at most 1000");
    ensure!((0.0..=1.0).contains(&config.stop.error_share), "break.error_share must be between 0 and 1");
    ensure!(config.stop.consecutive_steps > 0, "break.consecutive_steps must be positive");
    ensure!(config.stop.minimum_replies > 0, "break.minimum_replies must be positive");

    for (index, target) in config.adjust.targets.iter().enumerate() {
        let quantity = canonical_numeric(target);
        ensure!(
            quantity.as_deref().is_some_and(|quantity| {
                let (whole, fraction) = decimal_parts(quantity);
                !whole.starts_with('-')
                    && (!whole.is_empty() || !fraction.is_empty())
                    && quantity.split_once('.').map_or(quantity.len() <= 131_072, |(whole, fraction)| {
                        whole.len() <= 131_072 && fraction.len() <= 16_383
                    })
            }),
            "adjust.targets[{index}] must be positive decimal text that fits PostgreSQL numeric"
        );
    }
    let [first, second] = &config.adjust.targets;
    ensure!(decimal_parts(first) != decimal_parts(second), "adjust.targets must differ");

    ensure!(!config.bursts.is_empty(), "bursts must contain at least one duration");
    let timings = Timings {
        bursts: config.bursts.iter().enumerate()
            .map(|(index, value)| duration(&format!("bursts[{index}]"), value))
            .collect::<anyhow::Result<_>>()?,
        cooldown: humantime::parse_duration(&config.cooldown)
            .ok()
            .filter(|value| Instant::now().checked_add(*value).is_some())
            .context("cooldown must be a supported duration")?,
        step: duration("step", &config.step)?,
        p95: duration("break.p95", &config.stop.p95)?,
    };
    let max_steps = 10_000_u128;
    let step_nanos = timings.step.as_nanos();
    timings
        .bursts
        .iter()
        .try_fold(max_steps, |remaining, burst| {
            remaining.checked_sub(burst.as_nanos().div_ceil(step_nanos))
        })
        .with_context(|| format!("step must schedule at most {max_steps} steps across all bursts"))?;
    Ok((config, timings))
}

fn duration(field: &str, text: &str) -> anyhow::Result<Duration> {
    humantime::parse_duration(text)
        .ok()
        .filter(|value| !value.is_zero() && Instant::now().checked_add(*value).is_some())
        .with_context(|| format!("{field} must be a supported positive duration"))
}

pub(super) fn weights(mix: &Mix) -> [u16; 4] {
    [mix.move_stock, mix.adjust, mix.status, mix.current_read]
}

pub(super) fn decimal_parts(text: &str) -> (&str, &str) {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    (whole.trim_start_matches('0'), fraction.trim_end_matches('0'))
}

// Add the field name without including the invalid value in diagnostics.
mod field {
    use serde::{Deserialize, Deserializer, de::Error as _};

    macro_rules! named {
        ($function:ident, $field:literal, $type:ty) => {
            pub(super) fn $function<'de, D: Deserializer<'de>>(input: D) -> Result<$type, D::Error> {
                <$type>::deserialize(input)
                    .map_err(|_| D::Error::custom(concat!($field, " has an invalid YAML value")))
            }
        };
    }
    named!(bursts, "bursts", Vec<String>);
    named!(cooldown, "cooldown", String);
    named!(step, "step", String);
    named!(clients, "clients", usize);
    named!(start, "workers.start", usize);
    named!(multiply, "workers.multiply", usize);
    named!(maximum, "workers.maximum", usize);
    named!(move_stock, "mix.move", u16);
    named!(adjust_weight, "mix.adjust", u16);
    named!(status, "mix.status", u16);
    named!(current_read, "mix.current_read", u16);
    named!(error_share, "break.error_share", f64);
    named!(p95, "break.p95", String);
    named!(consecutive_steps, "break.consecutive_steps", usize);
    named!(minimum_replies, "break.minimum_replies", usize);
    named!(targets, "adjust.targets", [String; 2]);

    macro_rules! mapping {
        ($function:ident, $field:literal, $type:ty) => {
            pub(super) fn $function<'de, D: Deserializer<'de>>(input: D) -> Result<$type, D::Error> {
                <$type>::deserialize(input)
                    .map_err(|error| D::Error::custom(format_args!("{}: {error}", $field)))
            }
        };
    }
    mapping!(workers, "workers", super::Workers);
    mapping!(mix, "mix", super::Mix);
    mapping!(stop, "break", super::Break);
    mapping!(adjust, "adjust", super::Adjust);
}
