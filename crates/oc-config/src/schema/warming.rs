//! Warming configuration (`config/warming.ts`) with the Effect `DurationFromString` port.

use serde::{Serialize, Serializer};
use serde_json::Value;

use crate::decode::{Decode, opt, record};

/// Effect `Duration` value as produced by `Duration.fromInput(string)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Duration {
    /// Integral millisecond value (`0` is the zero duration).
    Millis(f64),
    Nanos(i128),
    Infinity,
    NegativeInfinity,
}

impl Duration {
    fn make_millis(input: f64) -> Duration {
        if input.is_nan() || input == 0.0 {
            return Duration::Millis(0.0);
        }
        if !input.is_finite() {
            return if input > 0.0 {
                Duration::Infinity
            } else {
                Duration::NegativeInfinity
            };
        }
        if input.fract() != 0.0 {
            return Duration::make_nanos(round_ties_away(input * 1_000_000.0));
        }
        Duration::Millis(input)
    }

    fn make_nanos(nanos: i128) -> Duration {
        if nanos == 0 {
            Duration::Millis(0.0)
        } else {
            Duration::Nanos(nanos)
        }
    }

    /// `Duration.fromInput` for strings.
    pub fn parse(input: &str) -> Option<Duration> {
        if input == "Infinity" {
            return Some(Duration::Infinity);
        }
        if input == "-Infinity" {
            return Some(Duration::NegativeInfinity);
        }
        static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(
                r"^(-?[0-9]+(?:\.[0-9]+)?)\s+(nanos?|micros?|millis?|seconds?|minutes?|hours?|days?|weeks?)$",
            )
            .expect("constant regex")
        });
        let caps = RE.captures(input)?;
        let value_str = caps.get(1)?.as_str();
        let unit = caps.get(2)?.as_str();
        let parse_nanos = |scale: i128| -> Option<i128> {
            if value_str.contains('.') {
                Some(round_ties_away(
                    value_str.parse::<f64>().ok()? * scale as f64,
                ))
            } else {
                Some(value_str.parse::<i128>().ok()? * scale)
            }
        };
        let value: f64 = value_str.parse().ok()?;
        Some(match unit {
            "nano" | "nanos" => Duration::make_nanos(parse_nanos(1)?),
            "micro" | "micros" => Duration::make_nanos(parse_nanos(1_000)?),
            "milli" | "millis" => Duration::make_millis(value),
            "second" | "seconds" => Duration::make_millis(value * 1_000.0),
            "minute" | "minutes" => Duration::make_millis(value * 60_000.0),
            "hour" | "hours" => Duration::make_millis(value * 3_600_000.0),
            "day" | "days" => Duration::make_millis(value * 86_400_000.0),
            "week" | "weeks" => Duration::make_millis(value * 604_800_000.0),
            _ => return None,
        })
    }

    pub fn minutes(n: f64) -> Duration {
        Duration::make_millis(n * 60_000.0)
    }

    /// `Duration.toMillis`
    pub fn to_millis(&self) -> f64 {
        match self {
            Duration::Millis(m) => *m,
            Duration::Nanos(n) => *n as f64 / 1_000_000.0,
            Duration::Infinity => f64::INFINITY,
            Duration::NegativeInfinity => f64::NEG_INFINITY,
        }
    }

    /// `String(duration)`
    pub fn encode(&self) -> String {
        match self {
            Duration::Infinity => "Infinity".into(),
            Duration::NegativeInfinity => "-Infinity".into(),
            Duration::Nanos(n) => format!("{n} nanos"),
            Duration::Millis(m) => format!("{} millis", crate::decode::js_number_string(*m)),
        }
    }
}

fn round_ties_away(input: f64) -> i128 {
    if input < 0.0 {
        (input - 0.5).ceil() as i128
    } else {
        (input + 0.5).floor() as i128
    }
}

impl Serialize for Duration {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.encode())
    }
}

impl Decode for Duration {
    fn decode(value: &Value) -> Option<Self> {
        Duration::parse(value.as_str()?)
    }
}

/// `Config.Warming.interval`: `"auto"` (the default: 90% of the model's `cache.ttl`, or 4 minutes when it has none)
/// or a duration (2.2.7).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum WarmingInterval {
    #[serde(serialize_with = "serialize_auto")]
    Auto,
    Duration(Duration),
}

fn serialize_auto<S: serde::Serializer>(s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str("auto")
}

impl Decode for WarmingInterval {
    fn decode(value: &Value) -> Option<Self> {
        if value.as_str() == Some("auto") {
            return Some(WarmingInterval::Auto);
        }
        Duration::decode(value).map(WarmingInterval::Duration)
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct WarmingInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interval: Option<WarmingInterval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<Duration>,
}

impl Decode for WarmingInfo {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        Some(WarmingInfo {
            prompt: opt(o, "prompt")?,
            interval: opt(o, "interval")?,
            duration: opt(o, "duration")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Warming {
    Enabled(bool),
    Settings(WarmingInfo),
}

impl Decode for Warming {
    fn decode(value: &Value) -> Option<Self> {
        if let Some(b) = value.as_bool() {
            return Some(Warming::Enabled(b));
        }
        WarmingInfo::decode(value).map(Warming::Settings)
    }
}
