//! Composable permission rule evaluation shared by core authorization and tool visibility.
//!
//! This mirrors `packages/core/src/permission/policy.ts`: `override` layers use
//! last-match-wins, `restrict` layers add monotone denies, and `fallback` settles
//! asks without overriding explicit allows or denies.

use oc_schema::{Effect, PermissionRule, Ruleset};

use crate::policy::{ignores_case, wildcard_match, wildcard_match_case};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deny {
    pub action: String,
    pub resource: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Policy {
    Rules(Ruleset),
    Override {
        base: Box<Policy>,
        next: Ruleset,
    },
    Restrict {
        base: Box<Policy>,
        denies: Vec<Deny>,
    },
    Fallback {
        base: Box<Policy>,
        secondary: Box<Policy>,
    },
}

impl Default for Policy {
    fn default() -> Self {
        Self::empty()
    }
}

impl Policy {
    pub fn empty() -> Self {
        Self::Rules(Vec::new())
    }

    pub fn from_rules(rules: &[PermissionRule]) -> Self {
        Self::Rules(rules.to_vec())
    }

    fn is_empty(&self) -> bool {
        matches!(self, Self::Rules(rules) if rules.is_empty())
    }

    /// Add a last-match-wins rule layer above `base`, while preserving restrictions.
    pub fn override_rules(base: Self, rulesets: &[Ruleset]) -> Self {
        let next: Ruleset = rulesets.iter().flatten().cloned().collect();
        if next.is_empty() {
            return base;
        }
        match base {
            Self::Rules(mut rules) => {
                rules.extend(next);
                Self::Rules(rules)
            }
            Self::Restrict { base, denies } => Self::Restrict {
                base: Box::new(Self::override_rules(*base, &[next])),
                denies,
            },
            base => Self::Override {
                base: Box::new(base),
                next,
            },
        }
    }

    /// Add deny rules which later overrides and fallbacks cannot undo.
    pub fn restrict(base: Self, denies: &[Deny]) -> Self {
        if denies.is_empty() {
            return base;
        }
        let copied = denies.to_vec();
        match base {
            Self::Restrict { base, mut denies } => {
                denies.extend(copied);
                Self::Restrict { base, denies }
            }
            base => Self::Restrict {
                base: Box::new(base),
                denies: copied,
            },
        }
    }

    /// Use `secondary` only when the primary policy asks; deny and allow are final.
    pub fn fallback(base: Self, secondary: Self) -> Self {
        if base.is_empty() {
            return secondary;
        }
        if secondary.is_empty() {
            return base;
        }
        match base {
            Self::Restrict { base, denies } => Self::Restrict {
                base: Box::new(Self::fallback(*base, secondary)),
                denies,
            },
            base => Self::Fallback {
                base: Box::new(base),
                secondary: Box::new(secondary),
            },
        }
    }

    fn match_last(
        rules: &[PermissionRule],
        action: &str,
        resource: &str,
    ) -> Option<PermissionRule> {
        let ignore_case = ignores_case(action);
        rules
            .iter()
            .rev()
            .find(|rule| {
                wildcard_match(action, &rule.action)
                    && wildcard_match_case(resource, &rule.resource, ignore_case)
            })
            .cloned()
    }

    fn evaluate_rule(&self, action: &str, resource: &str) -> Option<PermissionRule> {
        match self {
            Self::Rules(rules) => Self::match_last(rules, action, resource),
            Self::Override { base, next } => Self::match_last(next, action, resource)
                .or_else(|| base.evaluate_rule(action, resource)),
            Self::Restrict { base, denies } => {
                let ignore_case = ignores_case(action);
                denies
                    .iter()
                    .rev()
                    .find(|rule| {
                        wildcard_match(action, &rule.action)
                            && wildcard_match_case(resource, &rule.resource, ignore_case)
                    })
                    .map(|rule| PermissionRule {
                        action: rule.action.clone(),
                        resource: rule.resource.clone(),
                        effect: Effect::Deny,
                    })
                    .or_else(|| base.evaluate_rule(action, resource))
            }
            Self::Fallback { base, secondary } => {
                let primary = base.evaluate_rule(action, resource);
                if primary
                    .as_ref()
                    .is_some_and(|rule| rule.effect != Effect::Ask)
                {
                    return primary;
                }
                secondary.evaluate_rule(action, resource).or(primary)
            }
        }
    }

    pub fn evaluate(&self, action: &str, resource: &str) -> PermissionRule {
        self.evaluate_rule(action, resource)
            .unwrap_or_else(|| PermissionRule {
                action: action.into(),
                resource: "*".into(),
                effect: Effect::Ask,
            })
    }

    pub fn evaluate_all(&self, action: &str, resources: &[String]) -> Effect {
        let mut effect = Effect::Allow;
        for resource in resources {
            match self.evaluate(action, resource).effect {
                Effect::Deny => return Effect::Deny,
                Effect::Ask => effect = Effect::Ask,
                Effect::Allow => {}
            }
        }
        effect
    }

    pub fn is_universal_pattern(pattern: &str) -> bool {
        let base = pattern.strip_suffix(" *").unwrap_or(pattern);
        !base.is_empty() && base.bytes().all(|byte| byte == b'*')
    }

    fn push_effect(effects: &mut Vec<Effect>, effect: Effect) {
        if !effects.contains(&effect) {
            effects.push(effect);
        }
    }

    fn fold_reachable(
        mut reachable: Vec<Effect>,
        rules: &[PermissionRule],
        action: &str,
    ) -> Vec<Effect> {
        for rule in rules
            .iter()
            .filter(|rule| wildcard_match(action, &rule.action))
        {
            if Self::is_universal_pattern(&rule.resource) {
                reachable.clear();
            }
            Self::push_effect(&mut reachable, rule.effect);
        }
        reachable
    }

    /// Sound over-approximation of effects this action may evaluate to for any resource.
    pub fn reachable_effects(&self, action: &str) -> Vec<Effect> {
        match self {
            Self::Rules(rules) => Self::fold_reachable(vec![Effect::Ask], rules, action),
            Self::Override { base, next } => {
                Self::fold_reachable(base.reachable_effects(action), next, action)
            }
            Self::Restrict { base, denies } => {
                let matching: Vec<_> = denies
                    .iter()
                    .filter(|rule| wildcard_match(action, &rule.action))
                    .collect();
                if matching.is_empty() {
                    return base.reachable_effects(action);
                }
                if matching
                    .iter()
                    .any(|rule| Self::is_universal_pattern(&rule.resource))
                {
                    return vec![Effect::Deny];
                }
                let mut reachable = base.reachable_effects(action);
                Self::push_effect(&mut reachable, Effect::Deny);
                reachable
            }
            Self::Fallback { base, secondary } => {
                let mut reachable = base.reachable_effects(action);
                if !reachable.contains(&Effect::Ask) {
                    return reachable;
                }
                reachable.retain(|effect| *effect != Effect::Ask);
                for effect in secondary.reachable_effects(action) {
                    Self::push_effect(&mut reachable, effect);
                }
                reachable
            }
        }
    }

    pub fn is_action_denied(&self, action: &str) -> bool {
        let effects = self.reachable_effects(action);
        effects.as_slice() == [Effect::Deny]
    }

    pub fn has_deny(&self, action: &str) -> bool {
        self.reachable_effects(action).contains(&Effect::Deny)
    }

    pub fn relevant(&self, action: &str) -> Ruleset {
        match self {
            Self::Rules(rules) => rules
                .iter()
                .filter(|rule| wildcard_match(action, &rule.action))
                .cloned()
                .collect(),
            Self::Override { base, next } => {
                let mut out = base.relevant(action);
                out.extend(
                    next.iter()
                        .filter(|rule| wildcard_match(action, &rule.action))
                        .cloned(),
                );
                out
            }
            Self::Restrict { base, denies } => {
                let mut out = base.relevant(action);
                out.extend(
                    denies
                        .iter()
                        .filter(|rule| wildcard_match(action, &rule.action))
                        .map(|rule| PermissionRule {
                            action: rule.action.clone(),
                            resource: rule.resource.clone(),
                            effect: Effect::Deny,
                        }),
                );
                out
            }
            Self::Fallback { base, secondary } => {
                let primary = base.relevant(action);
                if !base.reachable_effects(action).contains(&Effect::Ask) {
                    return primary;
                }
                let mut out = secondary.relevant(action);
                out.extend(primary);
                out
            }
        }
    }

    fn live_scoped(initial: Ruleset, rules: &[PermissionRule], action: &str) -> Ruleset {
        let mut out = initial;
        for rule in rules
            .iter()
            .filter(|rule| wildcard_match(action, &rule.action))
        {
            if Self::is_universal_pattern(&rule.resource) {
                out.clear();
            } else {
                out.push(rule.clone());
            }
        }
        out
    }

    pub fn scoped_rules(&self, action: &str) -> Ruleset {
        match self {
            Self::Rules(rules) => Self::live_scoped(Vec::new(), rules, action),
            Self::Override { base, next } => {
                Self::live_scoped(base.scoped_rules(action), next, action)
            }
            Self::Restrict { base, denies } => {
                let matching: Vec<_> = denies
                    .iter()
                    .filter(|rule| wildcard_match(action, &rule.action))
                    .collect();
                if matching
                    .iter()
                    .any(|rule| Self::is_universal_pattern(&rule.resource))
                {
                    return Vec::new();
                }
                let mut out = base.scoped_rules(action);
                out.extend(matching.iter().map(|rule| PermissionRule {
                    action: rule.action.clone(),
                    resource: rule.resource.clone(),
                    effect: Effect::Deny,
                }));
                out
            }
            Self::Fallback { base, secondary } => {
                let mut out = base.scoped_rules(action);
                if !base.reachable_effects(action).contains(&Effect::Ask) {
                    return out;
                }
                let mut secondary_rules = secondary.scoped_rules(action);
                secondary_rules.append(&mut out);
                secondary_rules
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(action: &str, resource: &str, effect: Effect) -> PermissionRule {
        PermissionRule {
            action: action.into(),
            resource: resource.into(),
            effect,
        }
    }

    #[test]
    fn policy_override_restrict_fallback_and_reachability_match_upstream() {
        let base = Policy::from_rules(&[
            rule("read", "*", Effect::Ask),
            rule("read", ".env", Effect::Deny),
            rule("read", "README.md", Effect::Allow),
        ]);
        let saved = Policy::from_rules(&[rule("read", "*", Effect::Allow)]);
        let with_saved = Policy::fallback(base.clone(), saved);

        assert_eq!(
            with_saved.evaluate("read", "src/index.ts").effect,
            Effect::Allow
        );
        assert_eq!(with_saved.evaluate("read", ".env").effect, Effect::Deny);
        assert_eq!(
            with_saved.evaluate("read", "README.md").effect,
            Effect::Allow
        );
        assert_eq!(
            base.evaluate_all("read", &["README.md".into(), "src/index.ts".into()]),
            Effect::Ask
        );
        assert_eq!(
            base.evaluate_all("read", &["README.md".into(), ".env".into()]),
            Effect::Deny
        );
        assert_eq!(
            with_saved.evaluate_all("read", &["README.md".into(), "src/index.ts".into()]),
            Effect::Allow
        );

        let blanket = Policy::from_rules(&[rule("*", "*", Effect::Deny)]);
        assert!(Policy::fallback(Policy::empty(), blanket.clone()).is_action_denied("execute"));
        assert!(
            Policy::fallback(
                Policy::from_rules(&[rule("read", ".env", Effect::Deny)]),
                blanket
            )
            .is_action_denied("read")
        );

        for pattern in ["*", "**", "* *"] {
            assert!(Policy::is_universal_pattern(pattern));
        }
        for pattern in [" *", "* **"] {
            assert!(!Policy::is_universal_pattern(pattern));
        }
        assert!(
            Policy::restrict(
                Policy::empty(),
                &[Deny {
                    action: "*".into(),
                    resource: "**".into()
                }]
            )
            .is_action_denied("read")
        );
        assert_eq!(
            Policy::from_rules(&[rule("read", "**", Effect::Ask)]).scoped_rules("read"),
            Vec::<PermissionRule>::new()
        );

        assert!(
            !Policy::from_rules(&[
                rule("*", "*", Effect::Deny),
                rule("shell", "*", Effect::Allow)
            ])
            .has_deny("shell")
        );
        assert!(
            !Policy::fallback(
                Policy::from_rules(&[rule("shell", "*", Effect::Allow)]),
                Policy::from_rules(&[rule("shell", "*", Effect::Deny)]),
            )
            .has_deny("shell")
        );

        let policy = Policy::override_rules(
            Policy::fallback(
                Policy::restrict(
                    Policy::from_rules(&[rule("skill", "*", Effect::Allow)]),
                    &[Deny {
                        action: "skill".into(),
                        resource: "browser".into(),
                    }],
                ),
                Policy::from_rules(&[rule("skill", "*", Effect::Allow)]),
            ),
            &[vec![rule("skill", "*", Effect::Allow)]],
        );
        assert_eq!(policy.evaluate("skill", "browser").effect, Effect::Deny);
        assert_eq!(policy.evaluate("skill", "other").effect, Effect::Allow);
        assert!(!policy.is_action_denied("skill"));
        assert!(policy.has_deny("skill"));

        let fallback_with_deny = Policy::fallback(
            Policy::from_rules(&[rule("read", ".env", Effect::Deny)]),
            Policy::from_rules(&[rule("read", "*", Effect::Allow)]),
        );
        assert_eq!(
            Policy::from_rules(&fallback_with_deny.relevant("read"))
                .evaluate("read", ".env")
                .effect,
            Effect::Deny
        );
        assert_eq!(
            Policy::from_rules(&[
                rule("read", ".env", Effect::Deny),
                rule("read", "*", Effect::Ask)
            ])
            .scoped_rules("read"),
            Vec::<PermissionRule>::new()
        );
    }

    #[test]
    fn session_overrides_agent_rules_and_saved_approvals_only_settle_asks() {
        let agent = Policy::from_rules(&[rule("read", "*", Effect::Ask)]);
        let session = vec![
            rule("read", "README.md", Effect::Allow),
            rule("read", ".env", Effect::Deny),
        ];
        let configured = Policy::override_rules(agent, &[session]);
        let effective = Policy::fallback(
            configured.clone(),
            Policy::from_rules(&[rule("read", "*", Effect::Allow)]),
        );

        assert_eq!(
            configured.evaluate("read", "README.md").effect,
            Effect::Allow
        );
        assert_eq!(
            effective.evaluate("read", "src/main.rs").effect,
            Effect::Allow
        );
        assert_eq!(effective.evaluate("read", ".env").effect, Effect::Deny);
        assert_eq!(
            configured.evaluate_all("read", &["README.md".into(), ".env".into()]),
            Effect::Deny
        );
        assert_eq!(
            effective.evaluate_all("read", &["README.md".into(), "src/main.rs".into()]),
            Effect::Allow
        );
        assert_eq!(
            effective.evaluate_all("read", &["README.md".into(), ".env".into()]),
            Effect::Deny
        );
        assert_eq!(
            Policy::from_rules(&effective.relevant("read"))
                .evaluate("read", ".env")
                .effect,
            Effect::Deny
        );
    }

    #[test]
    fn path_rules_ignore_case_on_case_insensitive_platforms() {
        let policy = Policy::from_rules(&[
            rule("read", "*", Effect::Allow),
            rule("read", ".opencode/*", Effect::Ask),
        ]);
        let expected = if cfg!(target_os = "macos") || cfg!(windows) {
            Effect::Ask
        } else {
            Effect::Allow
        };
        assert_eq!(
            policy.evaluate("read", ".OPENCODE/plugins/guard.ts").effect,
            expected
        );
    }
}
