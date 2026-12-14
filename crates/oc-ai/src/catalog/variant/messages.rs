//! Variants for the Anthropic Messages protocol and its MiniMax, Moonshot, Alibaba and Z.ai derivatives.

use super::chat::thinking_type;
use super::{
    ALIBABA_THINKING_BUDGET_MAX, ANTHROPIC_OUTPUT_TOKEN_MAX, KIMI_K2, MINIMAX_M2, Overlay, Support,
    Variants, adaptive, budgets, claude_info, efforts, manual_thinking, model_id, settings, strs,
    toggle,
};
use crate::catalog::types::ModelInfo;
use crate::json::num;
use serde_json::{Value, json};

fn with_effort(thinking: &Overlay, effort: &str) -> Overlay {
    let mut s = thinking
        .settings
        .as_ref()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    s.insert("effort".into(), json!(effort));
    settings(Value::Object(s))
}

pub(super) fn anthropic_messages(model: &ModelInfo, support: &Support) -> Variants {
    let info = claude_info(model);
    let opus45 = info.family.as_deref() == Some("opus")
        && info.major == Some(4.0)
        && info.minor == Some(5.0);
    match support {
        Support::Effort { values } => {
            if info.manual && !opus45 {
                return anthropic_messages(
                    model,
                    &Support::BudgetTokens {
                        min: Some(1024.0),
                        max: None,
                    },
                );
            }
            let thinking = if opus45 {
                manual_thinking(model)
            } else {
                Some(settings(json!({"thinking": adaptive()})))
            };
            let Some(thinking) = thinking else {
                return vec![];
            };
            let defaults = if info.major == Some(4.0) && info.minor == Some(6.0) {
                strs(&["low", "medium", "high", "max"])
            } else {
                strs(&["low", "medium", "high", "xhigh", "max"])
            };
            let values: Vec<String> = values
                .clone()
                .unwrap_or(defaults)
                .into_iter()
                .filter(|e| !info.always || e != "none")
                .collect();
            efforts(&values, |e| {
                if e == "none" {
                    thinking_type("disabled")
                } else {
                    with_effort(&thinking, e)
                }
            })
        }
        Support::Toggle => {
            if info.always {
                return vec![];
            }
            let thinking = if info.manual {
                manual_thinking(model)
            } else {
                Some(settings(json!({"thinking": adaptive()})))
            };
            let Some(thinking) = thinking else {
                return vec![];
            };
            toggle(thinking_type("disabled"), thinking)
        }
        Support::BudgetTokens { min, max } => budgets(
            model,
            *min,
            *max,
            |t| settings(json!({"thinking": {"type": "enabled", "budgetTokens": num(t)}})),
            Some(ANTHROPIC_OUTPUT_TOKEN_MAX),
        ),
    }
}

pub(super) fn minimax_messages(model: &ModelInfo, support: &Support) -> Variants {
    if MINIMAX_M2.is_match(model_id(model)) {
        return vec![];
    }
    let configurable =
        matches!(support, Support::Toggle) || matches!(support, Support::Effort { values: None });
    if !configurable {
        return vec![];
    }
    toggle(thinking_type("disabled"), thinking_type("adaptive"))
}

pub(super) fn moonshot_messages(model: &ModelInfo, support: &Support) -> Variants {
    let Support::Effort { values } = support else {
        return vec![];
    };
    if KIMI_K2.is_match(model_id(model)) {
        return vec![];
    }
    efforts(
        &values
            .clone()
            .unwrap_or_else(|| strs(&["low", "high", "max"])),
        |e| settings(json!({"effort": e})),
    )
}

pub(super) fn alibaba_messages(model: &ModelInfo, support: &Support) -> Variants {
    let id = model_id(model).to_lowercase();
    match support {
        Support::Effort { values } => {
            let hosted = id.contains("glm") || id.contains("deepseek");
            let values = values.clone().unwrap_or_else(|| {
                if hosted {
                    strs(&["high", "max"])
                } else {
                    strs(&["low", "medium", "xhigh"])
                }
            });
            efforts(&values, |e| {
                if e == "none" {
                    thinking_type("disabled")
                } else {
                    settings(json!({"thinking": {"type": "enabled"}, "effort": e}))
                }
            })
        }
        Support::Toggle => toggle(thinking_type("disabled"), thinking_type("enabled")),
        Support::BudgetTokens { min, max } => budgets(
            model,
            *min,
            *max,
            |t| settings(json!({"thinking": {"type": "enabled", "budgetTokens": num(t)}})),
            Some(ALIBABA_THINKING_BUDGET_MAX),
        ),
    }
}

pub(super) fn zai_messages(model: &ModelInfo, support: &Support) -> Variants {
    let id = model_id(model).to_lowercase();
    let forced = id.contains("glm-5.3") || id.contains("glm-5-3") || id.contains("glm-5p3");
    match support {
        Support::Effort { values } => {
            let defaults = if forced {
                strs(&["low", "high", "max"])
            } else {
                strs(&["high", "max"])
            };
            efforts(&values.clone().unwrap_or(defaults), |e| {
                let kind = if e == "none" || e == "minimal" {
                    "disabled"
                } else {
                    "enabled"
                };
                settings(json!({"thinking": {"type": kind}, "effort": e}))
            })
        }
        Support::Toggle => {
            if forced {
                vec![]
            } else {
                toggle(thinking_type("disabled"), thinking_type("enabled"))
            }
        }
        Support::BudgetTokens { .. } => vec![],
    }
}
