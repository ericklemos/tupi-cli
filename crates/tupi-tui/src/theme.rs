//! Paleta semântica do TUI.
//!
//! Um tema só, resolvido para fundo escuro: o padrão do terminal. Não existe
//! seletor de tema, detecção de fundo claro nem chave de configuração — o que
//! muda por terminal é apenas a degradação de cor (`NO_COLOR`), aplicada sobre
//! estes mesmos papéis.
//!
//! Os papéis são cores fixas (`Color::Rgb`), medidas contra
//! [`DARK_BACKGROUND`]: `DarkGray`, a cor de todo texto secundário antes desta
//! paleta, fica no piso do contraste (~4.3:1) e por isso não aparece aqui.
//! Quem pinta texto novo usa [`muted`] no lugar dela.

use ratatui::style::Color;

/// Fundo escuro para o qual a paleta inteira foi medida.
///
/// Não é pintado em lugar nenhum: só dá a referência numérica do contraste,
/// que fica abaixo do fundo real de um terminal preto e acima de cinzas como
/// `Indexed(236)`, onde só o texto de bloco de código encosta.
pub const DARK_BACKGROUND: Color = Color::Rgb(0x1c, 0x1c, 0x1c);

/// Cor da marca e do que pede atenção primeiro (badge de modo, indicadores).
pub const fn accent() -> Color {
    Color::Rgb(0x56, 0xb6, 0xc2)
}

/// Texto principal, de maior contraste: corpo da mensagem, título, modelo.
pub const fn strong() -> Color {
    Color::Rgb(0xe6, 0xe6, 0xe6)
}

/// Texto secundário: provider, status, atalhos, `ctx`, tempo e lead de tool.
pub const fn muted() -> Color {
    Color::Rgb(0x9e, 0x9e, 0x9e)
}

/// Estado concluído ou saudável.
pub const fn success() -> Color {
    Color::Rgb(0x6f, 0xbf, 0x73)
}

/// Estado que pede cuidado, ainda sem falha (contexto em 75%).
pub const fn warn() -> Color {
    Color::Rgb(0xe5, 0xc0, 0x7b)
}

/// Falha ou limite estourado (contexto em 90%, erro de tool).
pub const fn danger() -> Color {
    Color::Rgb(0xff, 0x7b, 0x72)
}

/// Contorno e estrutura: bordas de bloco, separadores, réguas.
pub const fn frame() -> Color {
    Color::Rgb(0x8b, 0x94, 0x9e)
}

/// Todos os papéis, com o nome usado na documentação e nos testes.
pub const ROLES: [(&str, Color); 7] = [
    ("accent", accent()),
    ("strong", strong()),
    ("muted", muted()),
    ("success", success()),
    ("warn", warn()),
    ("danger", danger()),
    ("frame", frame()),
];

/// Variável de ambiente que desliga a cor ([no-color.org](https://no-color.org)).
pub const NO_COLOR_ENV: &str = "NO_COLOR";

/// Modo de cor do processo: lido de `NO_COLOR` uma vez, na primeira pintura.
static COLOR: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Papel semântico da paleta, com a cor e com o que resta dela sem cor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Accent,
    Strong,
    Muted,
    Success,
    Warn,
    Danger,
    Frame,
}

impl Role {
    /// Todos os papéis, na ordem de [`ROLES`].
    pub const ALL: [Self; 7] = [
        Self::Accent,
        Self::Strong,
        Self::Muted,
        Self::Success,
        Self::Warn,
        Self::Danger,
        Self::Frame,
    ];

    /// Nome do papel na documentação e nos testes.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Accent => "accent",
            Self::Strong => "strong",
            Self::Muted => "muted",
            Self::Success => "success",
            Self::Warn => "warn",
            Self::Danger => "danger",
            Self::Frame => "frame",
        }
    }

    /// Cor do papel, medida contra [`DARK_BACKGROUND`].
    pub const fn color(self) -> Color {
        match self {
            Self::Accent => accent(),
            Self::Strong => strong(),
            Self::Muted => muted(),
            Self::Success => success(),
            Self::Warn => warn(),
            Self::Danger => danger(),
            Self::Frame => frame(),
        }
    }

    /// O que sobra do papel quando não há cor: ênfase, não matiz.
    ///
    /// Sem cor só restam três níveis — forte, secundário e cautela —, então
    /// `success` repete `accent`: a diferença semântica passa a ser textual
    /// (o rótulo, o marcador de heading, o `%` do contexto).
    pub fn fallback(self) -> ratatui::style::Modifier {
        use ratatui::style::Modifier;
        match self {
            Self::Accent | Self::Strong | Self::Success => Modifier::BOLD,
            Self::Muted | Self::Frame => Modifier::DIM,
            Self::Warn => Modifier::ITALIC,
            Self::Danger => Modifier::BOLD | Modifier::UNDERLINED,
        }
    }

    /// Estilo do papel: cor quando `colored`, modificador quando não.
    pub fn style(self, colored: bool) -> ratatui::style::Style {
        let style = ratatui::style::Style::new();
        if colored {
            style.fg(self.color())
        } else {
            style.add_modifier(self.fallback())
        }
    }
}

/// Cor aceita neste processo? `NO_COLOR` não vazio diz que não.
pub fn color_enabled() -> bool {
    *COLOR.get_or_init(|| {
        color_from(
            std::env::var_os(NO_COLOR_ENV)
                .as_deref()
                .filter(|value| !value.is_empty()),
        )
    })
}

/// Estilo de um papel no modo de cor do processo.
pub fn paint(role: Role) -> ratatui::style::Style {
    role.style(color_enabled())
}

/// Regra do `NO_COLOR`: ausente mantém a cor; o valor em si não importa.
fn color_from(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Piso WCAG AA para texto normal (4.5:1). Nenhum papel fica abaixo, nem
    /// `frame`: contorno ilegível não separa nada.
    const MIN_CONTRAST: f64 = 4.5;

    /// RGB de um papel. Cores nomeadas só entram para comparar com o padrão
    /// ANSI que o tema substitui, medido pela paleta canônica do xterm.
    fn channels(color: Color) -> (u8, u8, u8) {
        match color {
            Color::Rgb(red, green, blue) => (red, green, blue),
            Color::DarkGray => (0x80, 0x80, 0x80),
            other => panic!("papel de tema precisa ser Color::Rgb, veio {other:?}"),
        }
    }

    fn relative_luminance(color: Color) -> f64 {
        let (red, green, blue) = channels(color);
        let channel = |value: u8| {
            let value = f64::from(value) / 255.0;
            if value <= 0.039_28 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(red) + 0.7152 * channel(green) + 0.0722 * channel(blue)
    }

    fn contrast_ratio(foreground: Color, background: Color) -> f64 {
        let foreground = relative_luminance(foreground);
        let background = relative_luminance(background);
        let (lighter, darker) = if foreground >= background {
            (foreground, background)
        } else {
            (background, foreground)
        };
        (lighter + 0.05) / (darker + 0.05)
    }

    #[test]
    fn every_role_clears_the_contrast_floor_on_a_dark_background() {
        for (name, color) in ROLES {
            let ratio = contrast_ratio(color, DARK_BACKGROUND);
            assert!(
                ratio >= MIN_CONTRAST,
                "papel {name} tem contraste {ratio:.2}:1, abaixo do piso {MIN_CONTRAST}:1"
            );
        }
    }

    #[test]
    fn muted_stays_above_the_old_dark_gray() {
        // A nuance que motiva a paleta: `DarkGray` é o piso e não pode voltar
        // como cor de texto secundário.
        let muted = contrast_ratio(muted(), DARK_BACKGROUND);
        let dark_gray = contrast_ratio(Color::DarkGray, DARK_BACKGROUND);
        assert!(
            muted > dark_gray + 1.0,
            "muted ({muted:.2}:1) precisa ficar bem acima de DarkGray ({dark_gray:.2}:1)"
        );
        for (name, color) in ROLES {
            assert_ne!(color, Color::DarkGray, "papel {name} repetiu DarkGray");
        }
    }

    #[test]
    fn roles_are_distinct_and_cover_the_palette() {
        for (index, (name, color)) in ROLES.iter().enumerate() {
            for (other, candidate) in &ROLES[index + 1..] {
                assert_ne!(color, candidate, "papéis {name} e {other} repetem a cor");
            }
        }
    }

    #[test]
    fn no_color_replaces_every_role_color_with_a_modifier() {
        assert_eq!(Role::ALL.map(Role::name), ROLES.map(|(name, _)| name));
        for role in Role::ALL {
            let plain = role.style(false);
            assert_eq!(plain.fg, None, "papel {} ainda pinta cor", role.name());
            assert!(
                !plain.add_modifier.is_empty(),
                "papel {} some quando não há cor",
                role.name()
            );
            assert_eq!(role.style(true).fg, Some(role.color()));
        }
    }

    #[test]
    fn no_color_env_counts_anything_but_absence() {
        assert!(color_from(None));
        assert!(!color_from(Some(std::ffi::OsStr::new("1"))));
        assert!(!color_from(Some(std::ffi::OsStr::new("0"))));
    }
}
