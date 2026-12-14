//! Variants for Gemini, OpenRouter, Bedrock, Cohere, Vercel, SAP AI Core and GitLab packages.

use super::chat::{open_responses, openai_chat, openai_responses, thinking_type};
use super::messages::anthropic_messages;
use super::{
    ALIBABA_THINKING_BUDGET_MAX, ANTHROPIC_OUTPUT_TOKEN_MAX, EFFORTS, Overlay, Support, Variants,
    adaptive, body, budgets, claude_info, efforts, manual_thinking, model_id, settings, strs,
    toggle,
};
use crate::catalog::types::ModelInfo;
use crate::json::{Object, num};
use serde_json::{Value, json};

pub(super) fn gemini(model: &ModelInfo, support: &Support) -> Variants {
    match support {
        Support::Effort { values } => {
            efforts(&values.clone().unwrap_or_else(|| strs(EFFORTS)), |e| {
                settings(json!({"thinkingConfig": {"includeThoughts": true, "thinkingLevel": e}}))
            })
        }
        Support::Toggle => toggle(
            settings(json!({"thinkingConfig": {"includeThoughts": false, "thinkingBudget": 0}})),
            settings(json!({"thinkingConfig": {"includeThoughts": true, "thinkingBudget": -1}})),
        ),
        Support::BudgetTokens { min, max } => budgets(
            model,
            *min,
            *max,
            |t| {
                settings(
                    json!({"thinkingConfig": {"includeThoughts": true, "thinkingBudget": num(t)}}),
                )
            },
            None,
        ),
    }
}

pub(super) fn openrouter(model: &ModelInfo, support: &Support) -> Variants {
    match support {
        Support::Effort { values } => {
            efforts(&values.clone().unwrap_or_else(|| strs(EFFORTS)), |e| {
                settings(json!({"reasoning": {"effort": e}}))
            })
        }
        Support::Toggle => toggle(
            settings(json!({"reasoning": {"enabled": false}})),
            settings(json!({"reasoning": {"enabled": true}})),
        ),
        Support::BudgetTokens { min, max } => budgets(
            model,
            *min,
            *max,
            |t| settings(json!({"reasoning": {"max_tokens": num(t)}})),
            None,
        ),
    }
}

fn fields(value: Value) -> Overlay {
    body(json!({"additionalModelRequestFields": value}))
}

pub(super) fn bedrock_converse(model: &ModelInfo, support: &Support) -> Variants {
    let id = model_id(model).to_string();
    let claude = id.contains("anthropic");
    match support {
        Support::Effort { values } => {
            efforts(&values.clone().unwrap_or_else(|| strs(EFFORTS)), |e| {
                if claude {
                    let mut f = Object::new();
                    if !claude_info(model).manual {
                        f.insert("thinking".into(), adaptive());
                    }
                    f.insert("output_config".into(), json!({"effort": e}));
                    return fields(Value::Object(f));
                }
                if id.contains("openai.gpt-oss") {
                    return fields(json!({"reasoning_effort": e}));
                }
                if id.contains("openai.") || id.contains("xai.") {
                    return fields(json!({"reasoning": {"effort": e}}));
                }
                fields(json!({"reasoningConfig": {"type": "enabled", "maxReasoningEffort": e}}))
            })
        }
        Support::Toggle => {
            if claude {
                toggle(
                    fields(json!({"thinking": {"type": "disabled"}})),
                    fields(json!({"thinking": adaptive()})),
                )
            } else {
                toggle(
                    fields(json!({"reasoningConfig": {"type": "disabled"}})),
                    fields(json!({"reasoningConfig": {"type": "enabled"}})),
                )
            }
        }
        Support::BudgetTokens { min, max } => budgets(
            model,
            *min,
            *max,
            |t| {
                if claude {
                    settings(json!({"thinking": {"type": "enabled", "budgetTokens": num(t)}}))
                } else {
                    fields(json!({"reasoningConfig": {"type": "enabled", "budgetTokens": num(t)}}))
                }
            },
            Some(if claude {
                ANTHROPIC_OUTPUT_TOKEN_MAX
            } else {
                model.limit.output as f64
            }),
        ),
    }
}

pub(super) fn cohere(model: &ModelInfo, support: &Support) -> Variants {
    match support {
        Support::Effort { .. } => vec![],
        Support::Toggle => toggle(thinking_type("disabled"), thinking_type("enabled")),
        Support::BudgetTokens { min, max } => budgets(
            model,
            *min,
            *max,
            |t| settings(json!({"thinking": {"type": "enabled", "tokenBudget": num(t)}})),
            None,
        ),
    }
}

pub(super) fn vercel_gateway(model: &ModelInfo, support: &Support) -> Variants {
    let id = model_id(model);
    if id.starts_with("openai/gpt-") {
        return openai_responses(model, support);
    }
    if id.starts_with("spacexai/grok-") {
        return open_responses(model, support);
    }
    vercel_messages(model, support)
}

pub(super) fn vercel_responses(model: &ModelInfo, support: &Support) -> Variants {
    if model_id(model).starts_with("openai/gpt-") {
        openai_responses(model, support)
    } else {
        open_responses(model, support)
    }
}

pub(super) fn vercel_messages(model: &ModelInfo, support: &Support) -> Variants {
    if model_id(model).starts_with("anthropic/") {
        anthropic_messages(model, support)
    } else {
        vercel_chat(model, support)
    }
}

pub(super) fn vercel_chat(model: &ModelInfo, support: &Support) -> Variants {
    let id = model_id(model);
    match support {
        Support::Effort { .. } => openai_chat(model, support),
        Support::Toggle => toggle(thinking_type("disabled"), thinking_type("adaptive")),
        Support::BudgetTokens { min, max } => budgets(
            model,
            *min,
            *max,
            |t| settings(json!({"thinking": {"type": "enabled", "budgetTokens": num(t)}})),
            Some(if id.starts_with("alibaba/") {
                ALIBABA_THINKING_BUDGET_MAX
            } else {
                model.limit.output as f64
            }),
        ),
    }
}

fn sap(params: Value) -> Overlay {
    settings(json!({"modelParams": params}))
}

pub(super) fn sap_ai_core(model: &ModelInfo, support: &Support) -> Variants {
    let id = model_id(model).to_string();
    match support {
        Support::Effort { values } => {
            efforts(&values.clone().unwrap_or_else(|| strs(EFFORTS)), |e| {
                if id.contains("anthropic") {
                    let mut f = Object::new();
                    if !claude_info(model).manual {
                        f.insert("thinking".into(), adaptive());
                    }
                    f.insert("output_config".into(), json!({"effort": e}));
                    return sap(json!({"additionalModelRequestFields": f}));
                }
                if id.contains("gemini") {
                    return sap(
                        json!({"thinkingConfig": {"includeThoughts": true, "thinkingLevel": e}}),
                    );
                }
                if id.contains("amazon--nova") {
                    return sap(
                        json!({"additionalModelRequestFields": {"output_config": {"effort": e}}}),
                    );
                }
                sap(json!({"reasoning_effort": e}))
            })
        }
        Support::Toggle => {
            if id.contains("gemini") {
                return toggle(
                    sap(json!({"thinkingConfig": {"includeThoughts": false, "thinkingBudget": 0}})),
                    sap(json!({"thinkingConfig": {"includeThoughts": true, "thinkingBudget": -1}})),
                );
            }
            if id.contains("cohere") {
                return toggle(
                    sap(json!({"thinking": {"type": "disabled"}})),
                    sap(json!({"thinking": {"type": "enabled"}})),
                );
            }
            if id.contains("amazon--nova") {
                return toggle(
                    sap(
                        json!({"additionalModelRequestFields": {"thinking": {"type": "disabled"}}}),
                    ),
                    sap(json!({"additionalModelRequestFields": {"thinking": {"type": "enabled"}}})),
                );
            }
            if id.contains("anthropic") {
                return toggle(
                    sap(
                        json!({"additionalModelRequestFields": {"thinking": {"type": "disabled"}}}),
                    ),
                    sap(json!({"additionalModelRequestFields": {"thinking": adaptive()}})),
                );
            }
            vec![]
        }
        Support::BudgetTokens { min, max } => {
            if id.contains("anthropic") {
                return budgets(
                    model,
                    *min,
                    *max,
                    |t| {
                        sap(
                            json!({"additionalModelRequestFields": {"thinking": {"type": "enabled", "budget_tokens": num(t)}}}),
                        )
                    },
                    Some(ANTHROPIC_OUTPUT_TOKEN_MAX),
                );
            }
            if id.contains("gemini") {
                return budgets(
                    model,
                    *min,
                    *max,
                    |t| {
                        sap(
                            json!({"thinkingConfig": {"includeThoughts": true, "thinkingBudget": num(t)}}),
                        )
                    },
                    None,
                );
            }
            if id.contains("cohere") {
                return budgets(
                    model,
                    *min,
                    *max,
                    |t| sap(json!({"thinking": {"type": "enabled", "token_budget": num(t)}})),
                    None,
                );
            }
            vec![]
        }
    }
}

fn gitlab_anthropic(model: &ModelInfo, support: &Support) -> Variants {
    let info = claude_info(model);
    let adaptive_effort =
        |e: &str| settings(json!({"thinking": {"type": "adaptive", "effort": e}}));
    match support {
        Support::Effort { values } => {
            if info.manual {
                return gitlab_anthropic(
                    model,
                    &Support::BudgetTokens {
                        min: Some(1024.0),
                        max: None,
                    },
                );
            }
            let defaults = if info.major == Some(4.0) && info.minor == Some(6.0) {
                strs(&["low", "medium", "high", "max"])
            } else {
                strs(&["low", "medium", "high", "xhigh", "max"])
            };
            efforts(&values.clone().unwrap_or(defaults), |e| {
                if e == "none" {
                    thinking_type("disabled")
                } else {
                    adaptive_effort(e)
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
                Some(adaptive_effort("high"))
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

pub(super) fn gitlab(model: &ModelInfo, support: &Support) -> Variants {
    let id = model_id(model).to_lowercase();
    if id.starts_with("duo-workflow") {
        return vec![];
    }
    if claude_info(model).family.is_some() {
        return gitlab_anthropic(model, support);
    }
    if id.contains("gpt") || id.contains("codex") {
        return openai_chat(model, support);
    }
    vec![]
}
