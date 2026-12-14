//! Variants for the OpenAI protocols (Chat, Responses, Interactions) and the OpenAI-compatible chat packages.

use super::messages::anthropic_messages;
use super::{
    ALIBABA_THINKING_BUDGET_MAX, EFFORTS, GLM_VERSION, KIMI_K27_CODE, Overlay, Support, Variants,
    body, budgets, efforts, encrypted_reasoning, model_id, number, settings, strs, toggle,
};
use crate::catalog::types::ModelInfo;
use crate::json::num;
use serde_json::{Value, json};

pub(super) fn openai_chat(_: &ModelInfo, support: &Support) -> Variants {
    let Support::Effort { values } = support else {
        return vec![];
    };
    efforts(&values.clone().unwrap_or_else(|| strs(EFFORTS)), |e| {
        settings(json!({"reasoningEffort": e}))
    })
}

pub(super) fn vertex_chat(model: &ModelInfo, support: &Support) -> Variants {
    if !matches!(support, Support::Toggle) {
        return openai_chat(model, support);
    }
    let key = if model_id(model).to_lowercase().contains("deepseek") {
        "thinking"
    } else {
        "enable_thinking"
    };
    toggle(
        body(json!({"chat_template_kwargs": {key: false}})),
        body(json!({"chat_template_kwargs": {key: true}})),
    )
}

fn responses_effort(effort: &str) -> Overlay {
    settings(
        json!({"reasoningEffort": effort, "reasoningSummary": "auto", "include": encrypted_reasoning()}),
    )
}

pub(super) fn openai_responses(_: &ModelInfo, support: &Support) -> Variants {
    let Support::Effort { values } = support else {
        return vec![];
    };
    efforts(
        &values
            .clone()
            .unwrap_or_else(|| strs(&["none", "minimal", "low", "medium", "high", "xhigh"])),
        responses_effort,
    )
}

pub(super) fn open_responses(_: &ModelInfo, support: &Support) -> Variants {
    let Support::Effort { values } = support else {
        return vec![];
    };
    efforts(
        &values.clone().unwrap_or_else(|| strs(EFFORTS)),
        responses_effort,
    )
}

/// `googleInteractions(model, {type: "toggle"}, supports)` with every support a toggle.
pub(super) fn google_interactions_toggle_only(model: &ModelInfo, supports: &[Support]) -> bool {
    matches!(
        model.package.as_deref(),
        Some(
            "@opencode/ai/providers/google/interactions"
                | "@opencode/ai/providers/google-vertex/interactions"
        )
    ) && supports.iter().all(|s| matches!(s, Support::Toggle))
}

pub(super) fn google_interactions(_: &ModelInfo, support: &Support) -> Variants {
    let Support::Effort { values } = support else {
        return vec![];
    };
    efforts(&values.clone().unwrap_or_else(|| strs(EFFORTS)), |e| {
        settings(json!({"thinkingLevel": e, "thinkingSummaries": "auto"}))
    })
}

pub(super) fn cloudflare_ai_gateway(model: &ModelInfo, support: &Support) -> Variants {
    let id = model_id(model);
    if id.starts_with("openai/") {
        return openai_responses(model, support);
    }
    if id.starts_with("anthropic/") {
        return anthropic_messages(model, support);
    }
    openai_chat(model, support)
}

pub(super) fn deepseek_chat(_: &ModelInfo, support: &Support) -> Variants {
    match support {
        Support::Effort { values } => efforts(
            &values
                .clone()
                .unwrap_or_else(|| strs(&["low", "high", "max"])),
            |e| {
                if e == "none" {
                    body(json!({"thinking": {"type": "disabled"}}))
                } else {
                    Overlay {
                        settings: Some(json!({"reasoningEffort": e})),
                        body: Some(json!({"thinking": {"type": "enabled"}})),
                    }
                }
            },
        ),
        Support::Toggle => toggle(
            body(json!({"thinking": {"type": "disabled"}})),
            body(json!({"thinking": {"type": "enabled"}})),
        ),
        Support::BudgetTokens { .. } => vec![],
    }
}

fn nvidia_template(kwargs: Value) -> Overlay {
    body(json!({"chat_template_kwargs": kwargs}))
}

fn nvidia_toggle(key: &str) -> Variants {
    toggle(
        nvidia_template(json!({key: false})),
        nvidia_template(json!({key: true})),
    )
}

fn nvidia_chat(model: &ModelInfo, support: &Support) -> Variants {
    let id = model_id(model).to_lowercase();
    if id.contains("deepseek-v4") {
        if matches!(support, Support::Toggle) {
            return nvidia_toggle("thinking");
        }
        let Support::Effort { values } = support else {
            return vec![];
        };
        return efforts(
            &values
                .clone()
                .unwrap_or_else(|| strs(&["none", "high", "max"])),
            |e| {
                if e == "none" {
                    nvidia_template(json!({"thinking": false}))
                } else {
                    nvidia_template(json!({"thinking": true, "reasoning_effort": e}))
                }
            },
        );
    }
    if id.contains("kimi-k2.6") || id.contains("kimi-k2-6") {
        return nvidia_toggle("thinking");
    }
    if id.contains("kimi-k3") {
        if matches!(support, Support::Toggle) {
            return nvidia_toggle("thinking");
        }
        let Support::Effort { values } = support else {
            return vec![];
        };
        return efforts(
            &values
                .clone()
                .unwrap_or_else(|| strs(&["low", "high", "max"])),
            |e| settings(json!({"reasoningEffort": e})),
        );
    }
    if id.contains("minimax-m3") {
        return toggle(
            nvidia_template(json!({"thinking_mode": "disabled"})),
            nvidia_template(json!({"thinking_mode": "enabled"})),
        );
    }
    if id.contains("glm") {
        return toggle(
            nvidia_template(json!({"enable_thinking": false})),
            nvidia_template(json!({"enable_thinking": true, "clear_thinking": false})),
        );
    }
    let toggle_only = id.contains("qwen") || id.contains("gemma") || id.contains("nemotron");
    match support {
        Support::Effort { values } => {
            if toggle_only && values.is_none() {
                nvidia_toggle("enable_thinking")
            } else {
                openai_chat(model, support)
            }
        }
        Support::Toggle => nvidia_toggle("enable_thinking"),
        Support::BudgetTokens { min, max } => budgets(
            model,
            *min,
            *max,
            |t| {
                body(
                    json!({"chat_template_kwargs": {"enable_thinking": true}, "reasoning_budget": num(t)}),
                )
            },
            None,
        ),
    }
}

fn workers_ai_template(thinking: bool) -> Overlay {
    body(json!({"chat_template_kwargs": {"enable_thinking": thinking, "thinking": thinking}}))
}

pub(super) fn workers_ai_chat(_: &ModelInfo, support: &Support) -> Variants {
    match support {
        Support::Effort { values } => {
            efforts(&values.clone().unwrap_or_else(|| strs(EFFORTS)), |e| {
                if e == "none" {
                    workers_ai_template(false)
                } else {
                    settings(json!({"reasoningEffort": e}))
                }
            })
        }
        Support::Toggle => toggle(workers_ai_template(false), workers_ai_template(true)),
        Support::BudgetTokens { .. } => vec![],
    }
}

fn baseten_template(enable: bool) -> Value {
    json!({"chat_template_args": {"enable_thinking": enable}})
}

pub(super) fn baseten_chat(model: &ModelInfo, support: &Support) -> Variants {
    let id = model_id(model).to_lowercase();
    match support {
        Support::Effort { values } => {
            let glm = id.contains("glm-5.2") || id.contains("glm-5-2") || id.contains("glm-5p2");
            efforts(&values.clone().unwrap_or_else(|| strs(EFFORTS)), |e| {
                let mut overlay = settings(json!({"reasoningEffort": e}));
                if glm {
                    overlay.body = Some(baseten_template(e != "none"));
                }
                if id.contains("deepseek-v4-pro-0813") && e != "none" {
                    overlay.body = Some(json!({"thinking": {"type": "enabled"}}));
                }
                overlay
            })
        }
        Support::Toggle => toggle(body(baseten_template(false)), body(baseten_template(true))),
        Support::BudgetTokens { .. } => vec![],
    }
}

pub(super) fn deepinfra_chat(model: &ModelInfo, support: &Support) -> Variants {
    if KIMI_K27_CODE.is_match(model_id(model)) {
        return vec![];
    }
    match support {
        Support::Effort { values } => {
            efforts(&values.clone().unwrap_or_else(|| strs(EFFORTS)), |e| {
                settings(json!({"reasoningEffort": e}))
            })
        }
        Support::Toggle => toggle(
            body(json!({"reasoning": {"enabled": false}})),
            body(json!({"reasoning": {"enabled": true}})),
        ),
        Support::BudgetTokens { .. } => vec![],
    }
}

pub(super) fn openai_compatible(model: &ModelInfo, support: &Support) -> Variants {
    if model.provider_id == "nvidia" {
        return nvidia_chat(model, support);
    }
    openai_chat(model, support)
}

pub(super) fn venice_chat(_: &ModelInfo, support: &Support) -> Variants {
    match support {
        Support::Effort { values } => {
            efforts(&values.clone().unwrap_or_else(|| strs(EFFORTS)), |e| {
                settings(json!({"reasoningEffort": e}))
            })
        }
        Support::Toggle => toggle(
            settings(json!({"reasoning": {"enabled": false}})),
            settings(json!({"reasoning": {"enabled": true}})),
        ),
        Support::BudgetTokens { .. } => vec![],
    }
}

pub(super) fn thinking_type(kind: &str) -> Overlay {
    settings(json!({"thinking": {"type": kind}}))
}

pub(super) fn moonshot_chat(model: &ModelInfo, support: &Support) -> Variants {
    let id = model_id(model).to_lowercase();
    let toggleable =
        id.contains("k2.5") || id.contains("k2-5") || id.contains("k2.6") || id.contains("k2-6");
    let fixed = id.contains("k2-thinking") || id.contains("k2.7-code") || id.contains("k2-7-code");
    if fixed {
        return vec![];
    }
    let default_effort = matches!(support, Support::Effort { values: None });
    if toggleable && (matches!(support, Support::Toggle) || default_effort) {
        return toggle(thinking_type("disabled"), thinking_type("enabled"));
    }
    let Support::Effort { values } = support else {
        return vec![];
    };
    if toggleable {
        return vec![];
    }
    efforts(
        &values
            .clone()
            .unwrap_or_else(|| strs(&["low", "high", "max"])),
        |e| settings(json!({"reasoningEffort": e})),
    )
}

pub(super) fn alibaba_chat(model: &ModelInfo, support: &Support) -> Variants {
    let id = model_id(model).to_lowercase();
    let fixed = id.contains("-thinking")
        || id.contains("qwq")
        || id.contains("deepseek-r1")
        || id.contains("minimax-m2");
    match support {
        Support::Effort { values } => {
            if fixed && values.is_none() {
                return vec![];
            }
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
                    settings(json!({"enableThinking": false}))
                } else {
                    settings(json!({"enableThinking": true, "reasoningEffort": e}))
                }
            })
        }
        Support::Toggle => toggle(
            settings(json!({"enableThinking": false})),
            settings(json!({"enableThinking": true})),
        ),
        Support::BudgetTokens { min, max } => budgets(
            model,
            *min,
            *max,
            |t| settings(json!({"enableThinking": true, "thinkingBudget": num(t)})),
            Some(ALIBABA_THINKING_BUDGET_MAX),
        ),
    }
}

pub(super) fn zai_chat(model: &ModelInfo, support: &Support) -> Variants {
    let id = model_id(model).to_lowercase();
    let version = GLM_VERSION.captures(&id);
    let major = number(version.as_ref().and_then(|c| c.get(1)).map(|m| m.as_str()));
    let minor = number(version.as_ref().and_then(|c| c.get(2)).map(|m| m.as_str())).unwrap_or(0.0);
    let coding = model
        .package
        .as_deref()
        .map(|p| p.contains("zai-coding-plan"))
        .unwrap_or(false);
    let latest = coding
        || major.is_none()
        || major.map(|m| m > 5.0).unwrap_or(false)
        || (major == Some(5.0) && minor >= 3.0);
    let effort = major == Some(5.0) && minor == 2.0;
    let default_effort = matches!(support, Support::Effort { values: None });
    if matches!(support, Support::Toggle) || (!latest && !effort && default_effort) {
        if latest {
            return vec![];
        }
        return toggle(
            thinking_type("disabled"),
            settings(json!({"thinking": {"type": "enabled", "clear_thinking": false}})),
        );
    }
    let Support::Effort { values } = support else {
        return vec![];
    };
    let defaults = if latest {
        strs(&["low", "high", "max"])
    } else {
        strs(&["high", "max"])
    };
    efforts(&values.clone().unwrap_or(defaults), |value| {
        if value == "none" || value == "minimal" {
            thinking_type("disabled")
        } else {
            settings(
                json!({"thinking": {"type": "enabled", "clear_thinking": false}, "reasoningEffort": value}),
            )
        }
    })
}
