//! The `Int`/`Number` prompt and the JS number formatting and parsing it relies on.

use super::{
    Action, Handlers, Theme, UserInput, ansi, clear_output_with_error, render_error, render_prompt,
    reset_line,
};

/// JS `String(number)`.
pub fn js_number(n: f64) -> String {
    if n.is_nan() {
        "NaN".into()
    } else if n.is_infinite() {
        if n > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        }
    } else {
        oc_server::support::js_number_string(n)
    }
}

fn js_trim_start(s: &str) -> &str {
    s.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

/// JS `Number.parseInt(s)` (radix detection included: a `0x` prefix reads hexadecimal).
pub fn js_parse_int(s: &str) -> f64 {
    let s = js_trim_start(s);
    let (negative, rest) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let (radix, rest) = if rest.starts_with("0x") || rest.starts_with("0X") {
        (16, &rest[2..])
    } else {
        (10, rest)
    };
    let digits: String = rest.chars().take_while(|c| c.is_digit(radix)).collect();
    if digits.is_empty() {
        return f64::NAN;
    }
    let value = if radix == 10 {
        digits.parse::<f64>().unwrap_or(f64::NAN)
    } else {
        digits.chars().fold(0.0, |acc, c| {
            acc * 16.0 + c.to_digit(16).unwrap_or(0) as f64
        })
    };
    if negative { -value } else { value }
}

/// JS `Number.parseFloat(s)`: the longest `StrDecimalLiteral` prefix.
pub fn js_parse_float(s: &str) -> f64 {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^[+-]?(?:Infinity|(?:[0-9]+\.?[0-9]*|\.[0-9]+)(?:[eE][+-]?[0-9]+)?)")
            .expect("constant regex")
    });
    let s = js_trim_start(s);
    let Some(m) = RE.find(s) else { return f64::NAN };
    let text = m.as_str();
    if let Some(sign) = text.strip_suffix("Infinity") {
        return if sign == "-" {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    text.parse::<f64>().unwrap_or(f64::NAN)
}

/// JS `Math.round`.
pub(super) fn js_round(x: f64) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    let r = (x + 0.5).floor();
    if r == 0.0 && x < 0.0 { -0.0 } else { r }
}

pub type NumberValidate = Box<dyn Fn(f64) -> Result<f64, String>>;

/// `Prompt.Int` (`precision: None`) and `Prompt.Number`.
pub struct Number {
    pub message: String,
    pub default: Option<f64>,
    pub min: f64,
    pub max: f64,
    pub increment_by: f64,
    pub decrement_by: f64,
    /// `Some` for `Prompt.Number` (defaults to 2).
    pub precision: Option<i32>,
    pub validate: Option<NumberValidate>,
    pub theme: Theme,
}

#[derive(Clone, Debug)]
pub struct NumberState {
    value: String,
    error: Option<String>,
}

impl Number {
    pub fn int(message: &str, theme: &Theme) -> Number {
        Number {
            message: message.into(),
            default: None,
            min: f64::NEG_INFINITY,
            max: f64::INFINITY,
            increment_by: 1.0,
            decrement_by: 1.0,
            precision: None,
            validate: None,
            theme: theme.clone(),
        }
    }

    /// `Prompt.Number` (`Finite` parameters, which opencode-rs's commands do not have).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn float(message: &str, theme: &Theme) -> Number {
        Number {
            precision: Some(2),
            ..Number::int(message, theme)
        }
    }

    fn check(&self, n: f64) -> Result<f64, String> {
        if let Some(v) = &self.validate {
            return v(n);
        }
        if n < self.min {
            return Err(format!(
                "{} must be greater than or equal to {}",
                js_number(n),
                js_number(self.min)
            ));
        }
        if n > self.max {
            return Err(format!(
                "{} must be less than or equal to {}",
                js_number(n),
                js_number(self.max)
            ));
        }
        Ok(n)
    }

    fn parse(&self, s: &str) -> f64 {
        if self.precision.is_some() {
            js_parse_float(s)
        } else {
            js_parse_int(s)
        }
    }

    fn input(&self, state: &NumberState, submitted: bool, plain: bool) -> String {
        let t = &self.theme;
        if submitted || plain {
            return state.value.clone();
        }
        let annotation: Vec<&str> = if state.error.is_some() {
            vec![t.error_color]
        } else {
            vec![ansi::UNDERLINED, t.primary_color]
        };
        t.annotate(&state.value, &annotation)
    }

    fn output(
        &self,
        state: &NumberState,
        leading: &str,
        trailing: &str,
        plain: bool,
        submitted: bool,
    ) -> String {
        render_prompt(
            &self.input(state, submitted, plain),
            &self.message,
            leading,
            trailing,
            &self.theme,
            plain,
        )
    }

    fn with_value(_state: &NumberState, value: String) -> Action<NumberState, f64> {
        Action::NextFrame(NumberState { value, error: None })
    }

    /// `defaultIntProcessor` / `defaultFloatProcessor`.
    fn typed(&self, input: &str, state: &NumberState) -> Action<NumberState, f64> {
        if self.precision.is_some() && input == "." && state.value.contains('.') {
            return Action::Beep;
        }
        if state.value.is_empty() && input == "-" {
            return Number::with_value(state, "-".into());
        }
        let parsed = self.parse(&format!("{}{input}", state.value));
        if parsed.is_nan() {
            return Action::Beep;
        }
        let value = if self.precision.is_none() {
            js_number(parsed)
        } else if input == "." {
            format!("{}.", js_number(parsed))
        } else if state.value.contains('.')
            && input.len() == 1
            && input.as_bytes()[0].is_ascii_digit()
        {
            format!("{}{input}", state.value)
        } else {
            js_number(parsed)
        };
        Number::with_value(state, value)
    }
}

impl Handlers for Number {
    type State = NumberState;
    type Output = f64;

    fn initial(&self) -> NumberState {
        let value = self.default.map(js_number).unwrap_or_default();
        NumberState { value, error: None }
    }

    fn render(&self, state: &NumberState, action: &Action<NumberState, f64>) -> String {
        let t = &self.theme;
        match action {
            Action::Beep => ansi::BEEP.into(),
            Action::NextFrame(state) => {
                let leading = t.annotate_symbol(t.prefix, &[t.primary_color]);
                let trailing = t.annotate_symbol(t.pointer_small, &[t.muted_color]);
                let error = render_error(state.error.as_deref(), t, false);
                self.output(state, &leading, &trailing, false, false) + &error
            }
            Action::Submit(_) => {
                let leading = t.annotate_symbol(t.tick, &[t.success_color]);
                let trailing = t.annotate_symbol(t.ellipsis, &[t.muted_color]);
                self.output(state, &leading, &trailing, false, true) + "\n"
            }
        }
    }

    fn process(&self, input: &UserInput, state: &NumberState) -> Action<NumberState, f64> {
        if input.ctrl && input.name == "u" {
            return Action::NextFrame(NumberState {
                value: String::new(),
                error: None,
            });
        }
        let empty = state.value.is_empty() || state.value == "-";
        match input.name.as_str() {
            "backspace" => {
                if state.value.is_empty() {
                    return Action::Beep;
                }
                // `value.slice(0, length - 1)` on an ASCII number string.
                let mut value = state.value.clone();
                value.pop();
                Number::with_value(state, value)
            }
            "k" | "up" => Number::with_value(
                state,
                if empty {
                    js_number(self.increment_by)
                } else {
                    js_number(self.parse(&state.value) + self.increment_by)
                },
            ),
            "j" | "down" => Number::with_value(
                state,
                if empty {
                    format!("-{}", js_number(self.decrement_by))
                } else {
                    js_number(self.parse(&state.value) - self.decrement_by)
                },
            ),
            "enter" | "return" => {
                let parsed = self.parse(&state.value);
                if parsed.is_nan() {
                    let error = if self.precision.is_some() {
                        "Must provide a floating point value"
                    } else {
                        "Must provide an integer value"
                    };
                    return Action::NextFrame(NumberState {
                        error: Some(error.into()),
                        ..state.clone()
                    });
                }
                let value = match self.precision {
                    Some(p) => {
                        let factor = 10f64.powi(p);
                        js_round(parsed * factor) / factor
                    }
                    None => parsed,
                };
                match self.check(value) {
                    Ok(v) => Action::Submit(v),
                    Err(error) => Action::NextFrame(NumberState {
                        error: Some(error),
                        ..state.clone()
                    }),
                }
            }
            _ => self.typed(input.text(), state),
        }
    }

    fn clear(&self, state: &NumberState, _: &Action<NumberState, f64>, columns: usize) -> String {
        let t = &self.theme;
        let error = render_error(state.error.as_deref(), t, true);
        clear_output_with_error(
            &self.output(state, t.prefix, t.pointer_small, true, false),
            columns,
            &error,
        ) + &reset_line()
    }
}
