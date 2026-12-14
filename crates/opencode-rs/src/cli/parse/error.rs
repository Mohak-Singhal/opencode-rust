//! `CliError` (`CliError.ts`) and its message texts.

#[derive(Debug, Clone, PartialEq)]
pub enum CliError {
    UnrecognizedOption {
        option: String,
        command: Vec<String>,
        suggestions: Vec<String>,
    },
    MissingArgument {
        argument: String,
    },
    UnexpectedArgument {
        arguments: Vec<String>,
    },
    InvalidValue {
        option: String,
        value: String,
        expected: String,
        argument: bool,
    },
    UnknownSubcommand {
        subcommand: String,
        parent: Vec<String>,
        suggestions: Vec<String>,
    },
    /// `CliError.ValidationError` raised by a handler.
    Validation {
        message: String,
    },
}

impl CliError {
    pub fn tag(&self) -> &'static str {
        match self {
            CliError::UnrecognizedOption { .. } => "UnrecognizedOption",
            CliError::MissingArgument { .. } => "MissingArgument",
            CliError::UnexpectedArgument { .. } => "UnexpectedArgument",
            CliError::InvalidValue { .. } => "InvalidValue",
            CliError::UnknownSubcommand { .. } => "UnknownSubcommand",
            CliError::Validation { .. } => "ValidationError",
        }
    }

    pub fn message(&self) -> String {
        fn suggestion_text(s: &[String]) -> String {
            if s.is_empty() {
                String::new()
            } else {
                format!("\n\n  Did you mean this?\n    {}", s.join("\n    "))
            }
        }
        match self {
            CliError::UnrecognizedOption {
                option,
                command,
                suggestions,
            } => {
                let base = if command.is_empty() {
                    format!("Unrecognized flag: {option}")
                } else {
                    format!(
                        "Unrecognized flag: {option} in command {}",
                        command.join(" ")
                    )
                };
                base + &suggestion_text(suggestions)
            }
            CliError::MissingArgument { argument } => {
                format!("Missing required argument: {argument}")
            }
            CliError::Validation { message } => message.clone(),
            CliError::UnexpectedArgument { arguments } => {
                let label = if arguments.len() == 1 {
                    "argument"
                } else {
                    "arguments"
                };
                let list: Vec<String> = arguments
                    .iter()
                    .map(|a| {
                        serde_json::to_string(a).expect("serializing a JSON value cannot fail")
                    })
                    .collect();
                format!("Unexpected positional {label}: {}", list.join(", "))
            }
            CliError::InvalidValue {
                option,
                value,
                expected,
                argument,
            } => {
                let expectation =
                    if expected.starts_with("Expected ") || expected.starts_with("Expected:") {
                        expected.clone()
                    } else {
                        format!("Expected: {expected}")
                    };
                if *argument {
                    format!("Invalid value for argument <{option}>: \"{value}\". {expectation}")
                } else if value.is_empty() {
                    format!("Missing value for flag --{option}. {expectation}")
                } else {
                    format!("Invalid value for flag --{option}: \"{value}\". {expectation}")
                }
            }
            CliError::UnknownSubcommand {
                subcommand,
                parent,
                suggestions,
            } => {
                if parent.is_empty() {
                    format!(
                        "Unknown subcommand \"{subcommand}\"{}",
                        suggestion_text(suggestions)
                    )
                } else {
                    format!(
                        "Unknown subcommand \"{subcommand}\" for \"{}\"{}",
                        parent.join(" "),
                        suggestion_text(suggestions)
                    )
                }
            }
        }
    }
}
