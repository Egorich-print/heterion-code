//! Конфигурируемые правила. Неотменяемые floors проверяет hc-tools до правил.

use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Ask,
    Deny(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    Deny,
    Ask,
    Allow,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub tool: String,
    pub effect: Effect,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(transparent)]
pub struct Policy(pub Vec<Rule>);

impl Default for Policy {
    fn default() -> Self {
        Self(
            ["read_file", "search"]
                .map(|tool| Rule {
                    tool: tool.into(),
                    effect: Effect::Allow,
                })
                .into(),
        )
    }
}

impl Policy {
    /// Совпадение по точному имени или '*'; внутри класса побеждает последнее правило.
    pub fn check(&self, tool: &str) -> Decision {
        for effect in [Effect::Deny, Effect::Ask, Effect::Allow] {
            if let Some(rule) = self
                .0
                .iter()
                .rfind(|r| r.effect == effect && (r.tool == tool || r.tool == "*"))
            {
                return match rule.effect {
                    Effect::Deny => Decision::Deny("инструмент запрещён политикой".into()),
                    Effect::Ask => Decision::Ask,
                    Effect::Allow => Decision::Allow,
                };
            }
        }
        Decision::Ask
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_effects_before_rule_order() {
        let rules: Policy = serde_json::from_str(
            r#"[
                {"tool":"write_file","effect":"deny"},
                {"tool":"shell","effect":"ask"},
                {"tool":"*","effect":"allow"},
                {"tool":"write_file","effect":"allow"},
                {"tool":"read_file","effect":"allow"}
            ]"#,
        )
        .unwrap();
        assert!(matches!(rules.check("write_file"), Decision::Deny(_)));
        assert_eq!(rules.check("shell"), Decision::Ask);
        assert_eq!(rules.check("read_file"), Decision::Allow);
    }

    #[test]
    fn omitted_policy_uses_defaults_but_empty_rules_ask() {
        let defaults = Policy::default();
        assert_eq!(defaults.check("read_file"), Decision::Allow);
        assert_eq!(defaults.check("search"), Decision::Allow);
        assert_eq!(defaults.check("write_file"), Decision::Ask);
        let empty: Policy = serde_json::from_str("[]").unwrap();
        assert_eq!(empty.check("read_file"), Decision::Ask);
    }
}
