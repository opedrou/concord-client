//! Tokens do `styles/globals.css` da web, tema escuro.
use crate::config::ThemeMode;
use iced::widget::{button, container, overlay::menu, pick_list, scrollable, slider, text_input};
use iced::{
    Background, Border, Color, Font, Gradient, Radians, Shadow, Theme, Vector, border, font,
    gradient,
};
use std::cell::Cell;

/// Cores de um tema: os tokens de `styles/globals.css` da web, `:root` e `[data-concord-theme=light]`.
#[derive(Clone, Copy)]
struct Palette {
    stage: Color,
    bg: Color,
    bg2: Color,
    bg3: Color,
    surface: Color,
    fg: Color,
    fg2: Color,
    fg3: Color,
    line: Color,
    line2: Color,
    accent: Color,
    accent2: Color,
    accent3: Color,
    soft: Color,
    green: Color,
    red: Color,
    red_soft: Color,
    idle: Color,
    wash: Color,
    wash_strong: Color,
    scrim: Color,
    pill: Color,
}

const DARK: Palette = Palette {
    stage: Color::BLACK,
    bg: Color::from_rgb8(0x18, 0x18, 0x18),
    bg2: Color::from_rgb8(0x12, 0x12, 0x14),
    bg3: Color::from_rgb8(0x20, 0x20, 0x24),
    surface: Color::from_rgb8(0x3d, 0x3d, 0x3d),
    fg: Color::WHITE,
    fg2: Color::from_rgb8(0xaa, 0xaa, 0xaa),
    fg3: Color::from_rgba8(255, 255, 255, 0.42),
    line: Color::from_rgba8(255, 255, 255, 0.10),
    line2: Color::from_rgba8(255, 255, 255, 0.16),
    accent: Color::from_rgb8(0x9d, 0x4e, 0xdd),
    accent2: Color::from_rgb8(0xc7, 0x7d, 0xff),
    accent3: Color::from_rgb8(0x7b, 0x2c, 0xbf),
    soft: Color::from_rgba8(157, 78, 221, 0.20),
    green: Color::from_rgb8(0x7e, 0xc8, 0x82),
    red: Color::from_rgb8(0xf0, 0x62, 0x5d),
    red_soft: Color::from_rgba8(240, 98, 93, 0.18),
    idle: Color::from_rgb8(0xf0, 0xb4, 0x5e),
    wash: Color::from_rgba8(255, 255, 255, 0.06),
    wash_strong: Color::from_rgba8(255, 255, 255, 0.10),
    scrim: Color::from_rgba8(0, 0, 0, 0.6),
    pill: Color::from_rgba8(0, 0, 0, 0.6),
};

const LIGHT: Palette = Palette {
    stage: Color::from_rgb8(0xec, 0xec, 0xec),
    bg: Color::WHITE,
    bg2: Color::from_rgb8(0xf4, 0xf4, 0xf4),
    bg3: Color::from_rgb8(0xe8, 0xe8, 0xe8),
    surface: Color::from_rgb8(0xd8, 0xd8, 0xd8),
    fg: Color::from_rgb8(0x18, 0x18, 0x18),
    fg2: Color::from_rgb8(0x5f, 0x5f, 0x5f),
    fg3: Color::from_rgb8(0xaa, 0xaa, 0xaa),
    line: Color::from_rgba8(24, 24, 24, 0.12),
    line2: Color::from_rgba8(24, 24, 24, 0.20),
    accent: Color::from_rgb8(0x7b, 0x2c, 0xbf),
    accent2: Color::from_rgb8(0x5a, 0x18, 0x9a),
    accent3: Color::from_rgb8(0x5a, 0x18, 0x9a),
    soft: Color::from_rgba8(123, 44, 191, 0.13),
    green: Color::from_rgb8(0x3f, 0x8f, 0x54),
    red: Color::from_rgb8(0xd0, 0x37, 0x2e),
    red_soft: Color::from_rgba8(208, 55, 46, 0.14),
    idle: Color::from_rgb8(0xb8, 0x76, 0x0f),
    wash: Color::from_rgba8(24, 24, 24, 0.06),
    wash_strong: Color::from_rgba8(24, 24, 24, 0.10),
    scrim: Color::from_rgba8(24, 24, 24, 0.40),
    pill: Color::from_rgba8(255, 255, 255, 0.86),
};

thread_local! {
    /// Tema em uso. O `view` grava a cada quadro e os estilos leem no desenho, na mesma
    /// thread; por thread, cada teste tem o seu.
    static MODE: Cell<ThemeMode> = const { Cell::new(ThemeMode::Dark) };
}

pub fn set_mode(mode: ThemeMode) {
    MODE.set(mode);
}

pub fn mode() -> ThemeMode {
    MODE.get()
}

fn pal() -> Palette {
    match mode() {
        ThemeMode::Dark => DARK,
        ThemeMode::Light => LIGHT,
    }
}

/// Fundo do palco da call (`--stage-bg`).
pub fn stage_bg() -> Color {
    pal().stage
}
pub fn bg() -> Color {
    pal().bg
}
pub fn bg2() -> Color {
    pal().bg2
}
pub fn bg3() -> Color {
    pal().bg3
}
pub fn surface() -> Color {
    pal().surface
}
pub fn fg() -> Color {
    pal().fg
}
pub fn fg2() -> Color {
    pal().fg2
}
pub fn fg3() -> Color {
    pal().fg3
}
pub fn edge() -> Color {
    pal().line
}
pub fn edge2() -> Color {
    pal().line2
}
pub fn accent() -> Color {
    pal().accent
}
pub fn accent2() -> Color {
    pal().accent2
}
pub fn accent3() -> Color {
    pal().accent3
}
pub fn soft() -> Color {
    pal().soft
}
pub fn green() -> Color {
    pal().green
}
pub fn red() -> Color {
    pal().red
}
pub fn red_soft() -> Color {
    pal().red_soft
}
pub fn idle() -> Color {
    pal().idle
}
pub fn wash() -> Color {
    pal().wash
}
pub fn wash_strong() -> Color {
    pal().wash_strong
}
/// Branco fixo, pro texto sobre fundo cheio de cor (botão roxo, "Sair", LIVE): `--lk-success-fg`.
pub const ON_COLOR: Color = Color::WHITE;
/// O texto secundário sobre o mesmo tipo de fundo (cartaz sobre o último quadro de vídeo).
pub const ON_COLOR_DIM: Color = Color::from_rgb8(0xaa, 0xaa, 0xaa);
fn scrim() -> Color {
    pal().scrim
}
fn pill_bg() -> Color {
    pal().pill
}

pub const BODY: Font = Font::with_name("Hanken Grotesk");
pub const MEDIUM: Font = Font {
    weight: font::Weight::Medium,
    ..BODY
};
pub const SEMIBOLD: Font = Font {
    weight: font::Weight::Semibold,
    ..BODY
};
pub const BOLD: Font = Font {
    weight: font::Weight::Bold,
    ..BODY
};
pub const DISPLAY: Font = Font {
    weight: font::Weight::Bold,
    ..Font::with_name("Bricolage Grotesque")
};
pub const DISPLAY_HEAVY: Font = Font {
    weight: font::Weight::ExtraBold,
    ..DISPLAY
};

/// Pesos estáticos: o `iced` não aplica eixo de fonte variável.
pub const FONTS: [&[u8]; 6] = [
    include_bytes!("../../assets/fonts/HankenGrotesk-400.ttf"),
    include_bytes!("../../assets/fonts/HankenGrotesk-500.ttf"),
    include_bytes!("../../assets/fonts/HankenGrotesk-600.ttf"),
    include_bytes!("../../assets/fonts/HankenGrotesk-700.ttf"),
    include_bytes!("../../assets/fonts/BricolageGrotesque-700.ttf"),
    include_bytes!("../../assets/fonts/BricolageGrotesque-800.ttf"),
];

pub fn theme() -> Theme {
    Theme::custom(
        "Concord",
        iced::theme::Palette {
            background: bg(),
            text: fg(),
            primary: accent(),
            success: green(),
            warning: idle(),
            danger: red(),
        },
    )
}

pub fn fill(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style::default().background(color)
}

pub fn card(_: &Theme) -> container::Style {
    container::Style {
        background: Some(bg2().into()),
        border: Border {
            color: edge(),
            width: 1.0,
            radius: 18.0.into(),
        },
        ..Default::default()
    }
}

pub fn backdrop(_: &Theme) -> container::Style {
    container::Style::default().background(scrim())
}

pub fn live_badge(_: &Theme) -> container::Style {
    container::Style {
        background: Some(red().into()),
        border: border::rounded(4),
        ..Default::default()
    }
}

pub fn tooltip(_: &Theme) -> container::Style {
    container::Style {
        background: Some(surface().into()),
        border: border::rounded(8),
        ..Default::default()
    }
}

pub fn field(_: &Theme, status: text_input::Status) -> text_input::Style {
    let focused = matches!(status, text_input::Status::Focused { .. });
    text_input::Style {
        background: bg().into(),
        border: Border {
            color: if focused { accent() } else { edge2() },
            width: 1.0,
            radius: 11.0.into(),
        },
        icon: fg2(),
        placeholder: fg3(),
        value: fg(),
        selection: soft(),
    }
}

pub fn primary(_: &Theme, status: button::Status) -> button::Style {
    let alpha = if status == button::Status::Disabled {
        0.55
    } else {
        1.0
    };
    let (start, end) = if status == button::Status::Hovered {
        (accent(), accent())
    } else {
        (accent(), accent3())
    };
    let gradient = gradient::Linear::new(Radians(std::f32::consts::FRAC_PI_2 + 0.78))
        .add_stop(0.0, Color { a: alpha, ..start })
        .add_stop(1.0, Color { a: alpha, ..end });
    button::Style {
        background: Some(Background::Gradient(Gradient::Linear(gradient))),
        text_color: Color {
            a: alpha,
            ..ON_COLOR
        },
        border: border::rounded(12),
        ..Default::default()
    }
}

/// Botão sem fundo: link da tela de login, item de menu, botão de ícone.
pub fn ghost(_: &Theme, status: button::Status) -> button::Style {
    let background = match status {
        button::Status::Hovered | button::Status::Pressed => Some(wash_strong().into()),
        _ => None,
    };
    let text_color = if status == button::Status::Disabled {
        fg3()
    } else {
        fg2()
    };
    button::Style {
        background,
        text_color,
        border: border::rounded(9),
        ..Default::default()
    }
}

pub fn outline(_: &Theme, status: button::Status) -> button::Style {
    let background = match status {
        button::Status::Hovered | button::Status::Pressed => Some(wash().into()),
        _ => None,
    };
    button::Style {
        background,
        text_color: if status == button::Status::Disabled {
            fg3()
        } else {
            fg()
        },
        border: Border {
            color: edge2(),
            width: 1.0,
            radius: 12.0.into(),
        },
        ..Default::default()
    }
}

/// `outline` sobre fundo escuro fixo (faixa vermelha, cartaz sobre o vídeo): o texto não vira
/// escuro com o tema claro.
pub fn outline_on_color(theme: &Theme, status: button::Status) -> button::Style {
    button::Style {
        text_color: ON_COLOR,
        ..outline(theme, status)
    }
}

pub fn danger(_: &Theme, status: button::Status) -> button::Style {
    let background = match status {
        button::Status::Hovered | button::Status::Pressed => Some(red_soft().into()),
        _ => None,
    };
    button::Style {
        background,
        text_color: red(),
        border: Border {
            color: red(),
            width: 1.0,
            radius: 12.0.into(),
        },
        ..Default::default()
    }
}

pub fn nav_item(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let background = match (active, status) {
            (true, _) => Some(soft().into()),
            (false, button::Status::Hovered | button::Status::Pressed) => Some(wash().into()),
            _ => None,
        };
        button::Style {
            background,
            text_color: if active { accent2() } else { fg2() },
            border: border::rounded(9),
            ..Default::default()
        }
    }
}

/// Barra fina, sem trilho, pra não pesar na sidebar.
pub fn thin_scroll(theme: &Theme, status: scrollable::Status) -> scrollable::Style {
    let mut style = scrollable::default(theme, status);
    let rail = scrollable::Rail {
        background: None,
        border: border::rounded(4),
        scroller: scrollable::Scroller {
            background: wash_strong().into(),
            border: border::rounded(4),
        },
    };
    style.vertical_rail = rail;
    style.horizontal_rail = rail;
    style
}

/// Nome do tile: escuro translúcido, como o `--pill` da web.
pub fn pill(_: &Theme) -> container::Style {
    container::Style {
        background: Some(pill_bg().into()),
        border: border::rounded(8),
        ..Default::default()
    }
}

/// Barra de controles da call: pílula de raio 18 com sombra funda.
pub fn bar(_: &Theme) -> container::Style {
    container::Style {
        background: Some(bg2().into()),
        border: Border {
            color: edge(),
            width: 1.0,
            radius: 18.0.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba8(0, 0, 0, 0.4),
            offset: Vector::new(0.0, 12.0),
            blur_radius: 30.0,
        },
        ..Default::default()
    }
}

/// Quadrado de 46 px da barra. `off` é mic mudo ou fone desligado: vermelho suave.
pub fn bar_button(off: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hot = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let background = match (off, hot) {
            (true, false) => red_soft(),
            (true, true) => Color { a: 0.3, ..red() },
            (false, false) => bg3(),
            (false, true) => surface(),
        };
        button::Style {
            background: Some(background.into()),
            text_color: if off { red() } else { fg2() },
            border: border::rounded(13),
            ..Default::default()
        }
    }
}

/// Quadrado da barra que acende em roxo, como o item ativo do menu.
pub fn bar_toggle(on: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    let plain = bar_button(false);
    move |theme, status| {
        let mut style = plain(theme, status);
        if on {
            let hot = matches!(status, button::Status::Hovered | button::Status::Pressed);
            let soft = if hot {
                Color {
                    a: 0.35,
                    ..accent()
                }
            } else {
                soft()
            };
            style.background = Some(soft.into());
            style.text_color = accent2();
        }
        style
    }
}

/// "Sair" da barra: o único cheio de vermelho.
pub fn leave(_: &Theme, status: button::Status) -> button::Style {
    let hot = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: Some(
            Color {
                a: if hot { 0.85 } else { 1.0 },
                ..red()
            }
            .into(),
        ),
        text_color: ON_COLOR,
        border: border::rounded(13),
        ..Default::default()
    }
}

pub fn pick(_: &Theme, status: pick_list::Status) -> pick_list::Style {
    let open = matches!(status, pick_list::Status::Opened { .. });
    pick_list::Style {
        text_color: fg(),
        placeholder_color: fg3(),
        handle_color: fg2(),
        background: bg().into(),
        border: Border {
            color: if open { accent() } else { edge2() },
            width: 1.0,
            radius: 11.0.into(),
        },
    }
}

pub fn pick_menu(_: &Theme) -> menu::Style {
    menu::Style {
        background: bg3().into(),
        border: Border {
            color: edge2(),
            width: 1.0,
            radius: 11.0.into(),
        },
        text_color: fg2(),
        selected_text_color: accent2(),
        selected_background: soft().into(),
        shadow: Shadow::default(),
    }
}

/// Trilho do medidor de entrada.
pub fn meter_track(_: &Theme) -> container::Style {
    container::Style {
        background: Some(bg3().into()),
        border: border::rounded(3),
        ..Default::default()
    }
}

/// Slider do limiar: trilho transparente, só o marcador aparece sobre o medidor.
pub fn threshold(_: &Theme, status: slider::Status) -> slider::Style {
    let clear = Background::Color(Color::TRANSPARENT);
    let hot = matches!(status, slider::Status::Hovered | slider::Status::Dragged);
    slider::Style {
        rail: slider::Rail {
            backgrounds: (clear, clear),
            width: 8.0,
            border: Border::default(),
        },
        handle: slider::Handle {
            shape: slider::HandleShape::Rectangle {
                width: MARKER,
                border_radius: 2.0.into(),
            },
            background: if hot { accent2() } else { fg() }.into(),
            border_width: 0.0,
            border_color: Color::TRANSPARENT,
        },
    }
}

/// Largura do marcador do limiar, em px.
pub const MARKER: u16 = 4;
