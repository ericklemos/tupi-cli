//! Nível de esforço de raciocínio (*thinking mode*) da sessão.
//!
//! O kernel, o app, a TUI e os providers falam a mesma escada. Cada provider
//! traduz o nível para o campo que aceita — `reasoning.effort` na Responses,
//! `thinkingConfig.thinkingBudget` no Antigravity, `reasoning_effort` no
//! DeepSeek — por isso o valor de domínio é só o rótulo, sem orçamento
//! embutido.
//!
//! `Auto` é o padrão e significa "não mande nada": o comportamento observável
//! fica igual ao de antes da escada existir, e o tier derivado do nome do
//! modelo continua mandando no Antigravity.

use std::fmt;

/// Escada canônica, do mais barato ao mais esforçado. `Auto` vem primeiro
/// porque é o padrão, não porque seja o menor esforço.
pub const THINKING_MODES: [ThinkingMode; 6] = [
    ThinkingMode::Auto,
    ThinkingMode::Off,
    ThinkingMode::Low,
    ThinkingMode::Medium,
    ThinkingMode::High,
    ThinkingMode::XHigh,
];

/// Esforço de raciocínio pedido para o turno.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ThinkingMode {
    /// Não manda campo nenhum: vale o que o provider já faz sozinho.
    #[default]
    Auto,
    /// Raciocínio desligado; o provider remove o `thinkingConfig`.
    Off,
    /// Orçamento baixo.
    Low,
    /// Orçamento médio.
    Medium,
    /// Orçamento alto.
    High,
    /// Orçamento máximo.
    XHigh,
}

impl ThinkingMode {
    /// Lista canônica na ordem da escada, para sugestões e para o ciclo do
    /// atalho.
    pub const ALL: [Self; 6] = THINKING_MODES;

    /// Rótulo canônico: é o que `/effort` mostra e o que o parser aceita.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Off => "off",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
        }
    }

    /// Converte o argumento de `/effort` e o valor persistido no nível de
    /// domínio. Aceita os nomes canônicos, apelidos óbvios em inglês e ignora
    /// caixa, espaço sobrando, `-` e `_`: `X-High`, `x_high` e `xhigh` são o
    /// mesmo nível.
    pub fn parse(raw: &str) -> Option<Self> {
        let normalized = raw.trim().to_ascii_lowercase().replace('_', "-");
        Some(match normalized.as_str() {
            "auto" | "default" => Self::Auto,
            "off" | "none" | "disabled" => Self::Off,
            "low" => Self::Low,
            "medium" | "med" | "mid" => Self::Medium,
            "high" => Self::High,
            "xhigh" | "x-high" | "extra-high" | "max" => Self::XHigh,
            _ => return None,
        })
    }

    /// `true` para o padrão: nenhum provider recebe campo de esforço.
    pub fn is_auto(self) -> bool {
        self == Self::Auto
    }

    /// Lista canônica como texto, no formato que `/effort` sem argumento
    /// imprime: `auto|off|low|medium|high|xhigh`.
    pub fn canonical_list() -> String {
        Self::ALL
            .iter()
            .map(|mode| mode.as_str())
            .collect::<Vec<_>>()
            .join("|")
    }
}

impl fmt::Display for ThinkingMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl serde::Serialize for ThinkingMode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> serde::Deserialize<'de> for ThinkingMode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = <String as serde::Deserialize>::deserialize(deserializer)?;
        Self::parse(&raw).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "esforço inválido: `{raw}` (aceitos: {})",
                Self::canonical_list()
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_canonical_ladder_round_trips() {
        for mode in ThinkingMode::ALL {
            assert_eq!(ThinkingMode::parse(mode.as_str()), Some(mode));
            assert_eq!(mode.to_string(), mode.as_str());
            assert_eq!(ThinkingMode::parse(&mode.to_string()), Some(mode));
        }
    }

    #[test]
    fn the_aliases_land_on_the_same_level() {
        assert_eq!(ThinkingMode::parse("default"), Some(ThinkingMode::Auto));
        assert_eq!(ThinkingMode::parse("none"), Some(ThinkingMode::Off));
        assert_eq!(ThinkingMode::parse("mid"), Some(ThinkingMode::Medium));
        assert_eq!(ThinkingMode::parse("X-High"), Some(ThinkingMode::XHigh));
        assert_eq!(ThinkingMode::parse(" x_high "), Some(ThinkingMode::XHigh));
        assert_eq!(ThinkingMode::parse("MAX"), Some(ThinkingMode::XHigh));
    }

    #[test]
    fn an_unknown_value_is_rejected() {
        assert_eq!(ThinkingMode::parse(""), None);
        assert_eq!(ThinkingMode::parse("turbo"), None);
        assert_eq!(ThinkingMode::parse("high "), Some(ThinkingMode::High));
    }

    #[test]
    fn the_default_is_auto_and_it_omits_the_field() {
        assert_eq!(ThinkingMode::default(), ThinkingMode::Auto);
        assert!(ThinkingMode::default().is_auto());
        assert!(!ThinkingMode::High.is_auto());
    }

    #[test]
    fn the_canonical_list_is_the_one_the_command_shows() {
        assert_eq!(
            ThinkingMode::canonical_list(),
            "auto|off|low|medium|high|xhigh"
        );
    }

    #[test]
    fn serde_uses_the_canonical_label() {
        let json = serde_json::to_string(&ThinkingMode::XHigh).unwrap();
        assert_eq!(json, "\"xhigh\"");
        assert_eq!(
            serde_json::from_str::<ThinkingMode>("\"Med\"").unwrap(),
            ThinkingMode::Medium
        );
        assert!(serde_json::from_str::<ThinkingMode>("\"turbo\"").is_err());
    }
}
