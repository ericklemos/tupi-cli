//! Esforço de raciocínio da sessão: chave do redb, codificação atômica e
//! leitura tolerante do valor salvo.
//!
//! Três camadas decidem o nível, nesta ordem: o que está no redb (escolha da
//! sessão, gravada com `save_setting`), o padrão do repositório
//! (`configs/thinking.ron`, injetado por [`crate::App::with_thinking`]) e
//! `auto`, que é o "não manda campo nenhum" dos provedores.

use tupi_domain::{THINKING_MODES, ThinkingMode};

/// Chave usada no redb para lembrar o esforço entre execuções.
pub const THINKING_KEY: &str = "thinking_mode";

/// Valor gravado no redb: o nome canônico do nível.
pub fn value(mode: ThinkingMode) -> &'static str {
    mode.as_str()
}

/// Valor salvo vira nível. Ausente, vazio ou desconhecido cai em `auto`, o
/// mesmo comportamento de antes da opção existir.
pub fn saved(value: Option<&str>) -> ThinkingMode {
    value.and_then(|text| ThinkingMode::parse(text)).unwrap_or_default()
}

/// Codificação para o atômico do [`crate::App`]: o índice na escada canônica.
pub fn code(mode: ThinkingMode) -> u8 {
    THINKING_MODES
        .iter()
        .position(|candidate| *candidate == mode)
        .unwrap_or(0) as u8
}

/// Volta do atômico para o nível. Código fora da escada cai em `auto`.
pub fn from_code(code: u8) -> ThinkingMode {
    THINKING_MODES.get(code as usize).copied().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_level_survives_the_atomic_round_trip() {
        for mode in THINKING_MODES {
            assert_eq!(from_code(code(mode)), mode);
        }
    }

    #[test]
    fn an_unknown_code_falls_back_to_auto() {
        assert_eq!(from_code(u8::MAX), ThinkingMode::Auto);
    }

    #[test]
    fn a_saved_value_comes_back_as_the_same_level() {
        for mode in THINKING_MODES {
            assert_eq!(saved(Some(value(mode))), mode);
        }
        assert_eq!(saved(Some("xhigh")), ThinkingMode::XHigh);
    }

    #[test]
    fn absence_or_garbage_falls_back_to_auto() {
        assert_eq!(saved(None), ThinkingMode::Auto);
        assert_eq!(saved(Some("")), ThinkingMode::Auto);
        assert_eq!(saved(Some("turbo")), ThinkingMode::Auto);
    }
}
