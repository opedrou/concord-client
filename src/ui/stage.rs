//! Palco da call: grade de tiles, barra de controles e painel de volume.
use iced::widget::text::Wrapping;
use iced::widget::{
    Column, Row, button, center, checkbox, column, container, hover, image, mouse_area, opaque,
    pick_list, pin, responsive, row, scrollable, slider, space, stack, text, toggler,
};
use iced::{
    Alignment, Background, Color, ContentFit, Element, Gradient, Length, Padding, Radians, Size,
    Theme, border, gradient,
};

use super::sidebar::{
    CHEVRON_UP, CLOSE, HEADPHONES, HEADPHONES_OFF, MIC, MIC_OFF, PHONE_OFF, SCREEN, USER_PLUS,
    VOLUME, VOLUME_X, icon, live_badge, tipped,
};
use super::theme::{self, accent, accent2, bg, bg2, edge, edge2, fg, fg2, green, idle, red};
use super::voice::{self, ActiveCall, GAP, Status};
use super::{Main, Msg, avatar, board, people, talk};
use crate::call::{Live, MAX_ATTEMPTS};
use crate::config::{Config, RingStyle, SCREEN as SCREEN_KEY, TileBg, VOLUME_PADRAO};
use crate::share::{Quality, Source, State};

const ALERT: &[u8] = include_bytes!("../../assets/icons/alert-triangle.svg").as_slice();
const VIDEO: &[u8] = include_bytes!("../../assets/icons/video.svg").as_slice();
const VIDEO_OFF: &[u8] = include_bytes!("../../assets/icons/video-off.svg").as_slice();
const MAXIMIZE: &[u8] = include_bytes!("../../assets/icons/maximize.svg").as_slice();
const MUSIC: &[u8] = include_bytes!("../../assets/icons/music.svg").as_slice();
const THEATER: &[u8] = include_bytes!("../../assets/icons/theater.svg").as_slice();
const MESSAGE: &[u8] = include_bytes!("../../assets/icons/message.svg").as_slice();

/// Largura fixa e altura aproximada do painel de volume, pra centrar no tile.
const PANEL: Size = Size::new(320.0, 104.0);
/// Coluna do rótulo de cada slider do painel de volume.
const LABEL: f32 = 80.0;
/// Largura do painel de qualidade.
const SHARE_PANEL: f32 = 340.0;
const SHARE_MENU: f32 = 230.0;
/// Seletor do Windows: três miniaturas por linha, com rolagem a partir da terceira.
const PICKER: f32 = 620.0;
const PICKER_COLUMNS: usize = 3;
const PICKER_GRID: f32 = 300.0;
const THUMB_HEIGHT: f32 = 104.0;
/// Largura do nome embaixo da miniatura: (620 - 2×14 de margem - 2×8 entre elas) / 3 - 2×6
/// do botão. A barra de rolagem flutua por cima, não come largura.
const THUMB_NAME: f32 = 180.0;
const THUMB_NAME_SIZE: f32 = 12.0;
/// Barra de controles com a margem dela, pra os avisos abrirem logo acima.
const ABOVE_BAR: f32 = 94.0;
/// Faixa do pé do palco onde o mouse faz a barra aparecer (Foco e tela cheia).
const BAR_ZONE: f32 = 140.0;
/// Altura que a barra fixa da grade toma do palco: os tiles não ficam por baixo dela.
const BAR_DOCK: f32 = 74.0;
/// Palco mais estreito que isso: a barra aperta os espaços e o "Sair" vira ícone. A barra
/// inteira (7 botões, a seta da transmissão, o separador e o "Sair" escrito) pede uns 550.
const BAR_FULL: f32 = 560.0;
/// O mesmo com "Fechar transmissão" no lugar do "Sair".
const BAR_FULL_CLOSING: f32 = 680.0;
/// Quadrado de um botão da barra. Apertada, ele encolhe até o mínimo pra todos caberem.
const BAR_SQUARE: f32 = 46.0;
const BAR_SQUARE_MIN: f32 = 30.0;
/// Espectadores desenhados no tile da transmissão: o resto vira "+N". Como no site.
const MAX_VIEWERS: usize = 3;
const VIEWER_FACE: f32 = 18.0;
/// Cartaz de "a transmissão terminou".
const ENDED: Size = Size::new(352.0, 150.0);
/// Coluna das pessoas ao lado da transmissão grande.
const SIDE: Size = Size::new(240.0, 135.0);

pub fn view<'a>(m: &'a Main, call: &'a ActiveCall, config: &'a Config) -> Element<'a, Msg> {
    let base = with_bar(call, config, move |area| match &call.live {
        Some(live) if !live.is_empty() => {
            if call.watching.is_some() && call.view == voice::View::Focus {
                focus(m, call, config, live, area)
            } else {
                grid(m, call, config, live, area)
            }
        }
        _ => center(text("Conectando…").size(15).color(fg2())).into(),
    });

    let mut layers = vec![container(base).style(theme::fill(theme::stage_bg())).into()];
    if let Status::Reconnecting(n) = call.status {
        layers.push(banner(n));
    }
    if call.recording {
        layers.push(recording());
    }
    overlays(m, call, config, &mut layers);
    let stage = stack(layers);
    match foco_strip(call) {
        Some(strip) => column![strip, stage].into(),
        None => stage.into(),
    }
}

/// Painéis soltos sobre o palco e a barra. Com algum aberto, um fundo pega o clique de fora,
/// de qualquer botão: fecha o painel e não chega em mais nada.
fn overlays<'a>(
    m: &'a Main,
    call: &'a ActiveCall,
    config: &'a Config,
    layers: &mut Vec<Element<'a, Msg>>,
) {
    if call.menu_open() {
        let backdrop = mouse_area(space().width(Length::Fill).height(Length::Fill))
            .on_press(Msg::CloseVolume)
            .on_right_press(Msg::CloseVolume)
            .on_middle_press(Msg::CloseVolume);
        layers.push(opaque(backdrop));
    }
    if let Some(name) = call.volume_panel.as_deref() {
        layers.push(
            responsive(move |area| {
                let at = voice::panel_origin(area, call.volume_at, panel_size(name));
                pin(opaque(volume_card(call, config, name)))
                    .x(at.x)
                    .y(at.y)
                    .into()
            })
            .into(),
        );
    }
    layers.extend(share_overlay(call, config));
    layers.extend(ended_card(call));
    let above_bar = |card| {
        container(opaque(card))
            .center_x(Length::Fill)
            .align_bottom(Length::Fill)
            .padding(Padding::ZERO.bottom(ABOVE_BAR))
            .into()
    };
    layers.extend(people::card(m, call).map(above_bar));
    layers.extend(board::card(call).map(above_bar));
    layers.extend(talk::card(m, call).map(above_bar));
    // O aviso não pega clique: o que está embaixo dele segue clicável.
    layers.extend(board::notice(call).map(|line| {
        container(line)
            .center_x(Length::Fill)
            .align_bottom(Length::Fill)
            .padding(Padding::ZERO.bottom(ABOVE_BAR))
            .into()
    }));
}

/// Palco com a barra de controles. Na grade ela é fixa e o corpo cede o lugar dela; no Foco e
/// na tela cheia ela vem por cima, só com o mouse perto do pé.
fn with_bar<'a>(
    call: &'a ActiveCall,
    config: &'a Config,
    body: impl Fn(Size) -> Element<'a, Msg> + 'a,
) -> Element<'a, Msg> {
    responsive(move |area| {
        let dock = if call.bar_docked() { BAR_DOCK } else { 0.0 };
        let mut layers = stack![
            container(body(Size::new(area.width, area.height - dock)))
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(Padding::ZERO.bottom(dock))
        ];
        if call.bar_visible() {
            let compact = bar_compact(call, area.width);
            layers = layers.push(
                container(bar(call, config, area.width))
                    .center_x(Length::Fill)
                    .align_bottom(Length::Fill)
                    .padding([12, if compact { 8 } else { 20 }]),
            );
        }
        // A posição serve também pro painel do botão direito abrir onde foi o clique.
        mouse_area(layers)
            .on_move(move |p| Msg::StageMouse(p, p.y > area.height - BAR_ZONE))
            .on_exit(Msg::BarNear(false))
            .into()
    })
    .into()
}

/// Transmissão assistida grande, com a outra transmissão e as pessoas numa coluna do lado.
fn focus<'a>(
    m: &'a Main,
    call: &'a ActiveCall,
    config: &'a Config,
    live: &'a [Live],
    area: Size,
) -> Element<'a, Msg> {
    let watched = live
        .iter()
        .find(|p| Some(&p.identity) == call.watching.as_ref());
    let big: Element<'_, Msg> = match watched {
        Some(p) => {
            let body = stack![screen_image(call, 15.0), screen_tag(m, call, p, area.width)];
            mouse_area(
                container(body)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .clip(true)
                    .style(rounded_stage),
            )
            .on_press(Msg::FocusScreen)
            .on_right_press(Msg::OpenVolume(Config::screen_key(voice::name_of(p))))
            .into()
        }
        None => space().into(),
    };
    let others = live
        .iter()
        .filter(|p| p.screen_share && Some(&p.identity) != call.watching.as_ref())
        .map(|p| screen_tile(m, call, config, p, SIDE))
        .chain(live.iter().map(|p| tile(m, call, config, p, SIDE)));
    let side = scrollable(Column::with_children(others).spacing(GAP))
        .width(SIDE.width)
        .style(theme::thin_scroll);
    container(row![big, side].spacing(GAP)).padding(GAP).into()
}

/// Tamanho do painel de volume: o da transmissão tem a linha de botões a mais, e o da pessoa,
/// a da soundboard.
fn panel_size(name: &str) -> Size {
    if name.ends_with(SCREEN_KEY) {
        Size::new(PANEL.width, PANEL.height + 46.0)
    } else {
        Size::new(PANEL.width, PANEL.height + 38.0 + 32.0)
    }
}

fn rounded_stage(_: &Theme) -> container::Style {
    container::Style {
        background: Some(theme::stage_bg().into()),
        border: border::rounded(18),
        ..Default::default()
    }
}

/// O quadro mais novo da transmissão assistida, inteiro na área.
fn screen_image(call: &ActiveCall, loading: f32) -> Element<'_, Msg> {
    match &call.screen {
        Some(a) => image(a.handle().clone())
            .width(Length::Fill)
            .height(Length::Fill)
            .content_fit(ContentFit::Contain)
            .into(),
        None => center(text("Carregando a transmissão…").size(loading).color(fg2())).into(),
    }
}

/// Avatares de quem assiste, até [`MAX_VIEWERS`], e "+N" pro resto. Vazio sem espectador.
fn viewers<'a>(m: &'a Main, names: &[&str]) -> Option<Element<'a, Msg>> {
    if names.is_empty() {
        return None;
    }
    let faces = names
        .iter()
        .take(MAX_VIEWERS)
        .map(|n| avatar::view(n, m.avatar(n), VIEWER_FACE));
    let more = (names.len() > MAX_VIEWERS).then(|| {
        text(format!("+{}", names.len() - MAX_VIEWERS))
            .size(11)
            .color(fg2())
    });
    let tip = if names.len() == 1 {
        format!("{} está assistindo", names[0])
    } else {
        format!("{} pessoas assistindo: {}", names.len(), names.join(", "))
    };
    Some(tipped(
        Row::with_children(faces)
            .push(more)
            .spacing(3)
            .align_y(Alignment::Center)
            .into(),
        tip,
    ))
}

/// "Nome · tela" com o selo e os espectadores, no canto de baixo.
fn screen_tag<'a>(m: &'a Main, call: &'a ActiveCall, p: &'a Live, width: f32) -> Element<'a, Msg> {
    let names = call.viewers_of(&p.identity);
    // O nome cede o que os avatares e o "+N" ocupam.
    let faces = names.len().min(MAX_VIEWERS) as f32 * (VIEWER_FACE + 3.0)
        + if names.len() > MAX_VIEWERS { 24.0 } else { 0.0 };
    let label = text(Config::screen_key(voice::name_of(p)))
        .size(13)
        .font(theme::SEMIBOLD)
        .wrapping(Wrapping::None);
    let tag = row![
        live_badge(),
        container(label)
            .max_width((width - 110.0 - faces).max(40.0))
            .clip(true)
    ]
    .push(viewers(m, &names))
    .spacing(6)
    .align_y(Alignment::Center);
    container(container(tag).padding([5, 10]).style(theme::pill))
        .align_left(Length::Fill)
        .align_bottom(Length::Fill)
        .padding(10)
        .into()
}

fn grid<'a>(
    m: &'a Main,
    call: &'a ActiveCall,
    config: &'a Config,
    live: &'a [Live],
    area: Size,
) -> Element<'a, Msg> {
    // Cada transmissão vira um tile próprio, antes das pessoas, como no site.
    let screens: Vec<&Live> = live.iter().filter(|p| p.screen_share).collect();
    let cells: Vec<(&Live, bool)> = screens
        .iter()
        .map(|p| (*p, true))
        .chain(live.iter().map(|p| (p, false)))
        .collect();
    let count = cells.len();
    let size = voice::tile_size(area, count);
    let (cols, _) = voice::grid(count);
    let rows = cells.chunks(cols).map(|chunk| {
        Row::with_children(chunk.iter().map(|&(p, screen)| {
            if screen {
                screen_tile(m, call, config, p, size)
            } else {
                tile(m, call, config, p, size)
            }
        }))
        .spacing(GAP)
        .into()
    });
    center(Column::with_children(rows).spacing(GAP)).into()
}

/// Raio do tile e vão que o anel recortado deixa em cada canto.
const TILE_RADIUS: f32 = 18.0;
const RING_GAP: f32 = 14.0;

/// Anel de quem fala, numa camada por cima: a borda do próprio tile fica embaixo do vídeo.
/// `Cut` desenha só o meio de cada lado, como o anel da web com o canto menor que o do tile.
fn speaking_ring<'a>(color: Color, style: RingStyle) -> Element<'a, Msg> {
    let bar = move || {
        container(space())
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| container::Style {
                background: Some(color.into()),
                ..Default::default()
            })
    };
    match style {
        RingStyle::Continuous => container(space())
            .id("anel")
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| container::Style {
                border: border::rounded(TILE_RADIUS).color(color).width(2),
                ..Default::default()
            })
            .into(),
        RingStyle::Cut => column![
            container(bar().id("anel-topo"))
                .height(2)
                .padding([0.0, RING_GAP]),
            row![
                container(bar()).width(2).padding([RING_GAP, 0.0]),
                space::horizontal(),
                container(bar()).width(2).padding([RING_GAP, 0.0]),
            ]
            .height(Length::Fill),
            container(bar()).height(2).padding([0.0, RING_GAP]),
        ]
        .into(),
    }
}

fn tile<'a>(
    m: &'a Main,
    call: &'a ActiveCall,
    config: &'a Config,
    p: &'a Live,
    size: Size,
) -> Element<'a, Msg> {
    let name = voice::name_of(p);
    let speaking = call.speaking(name);
    let face = size.width.min(size.height) * 0.34;
    let face = avatar::view(name, m.avatar(name), face.min(96.0));
    // Câmera ligada: o vídeo cobre o tile no lugar da foto, como no site.
    let face: Element<'_, Msg> = match call.cameras.get(&p.identity) {
        Some(a) => image(a.handle().clone())
            .width(Length::Fill)
            .height(Length::Fill)
            .content_fit(ContentFit::Cover)
            .border_radius(18)
            .into(),
        None => center(face).into(),
    };

    let label = text(name)
        .size(13)
        .font(theme::SEMIBOLD)
        .wrapping(Wrapping::None);
    let tag = row![]
        .push(p.screen_share.then(live_badge))
        .push(p.muted.then(|| icon(MIC_OFF, 14.0, red())))
        .push(
            container(label)
                .max_width(size.width - if p.screen_share { 110.0 } else { 70.0 })
                .clip(true),
        )
        // Como na web: alto-falante cortado (o mic dela pode estar aberto, o que não chega é a
        // minha voz) e, só no meu tile, o aviso de rede ruim.
        .push(
            p.not_hearing_me
                .then(|| tipped(icon(VOLUME_X, 14.0, idle()), "Não está te ouvindo")),
        )
        .push((p.is_local && call.unstable).then(unstable_tag))
        .spacing(6)
        .align_y(Alignment::Center);
    let tag = container(tag).padding([5, 10]).style(theme::pill);

    let ring = speaking_ring(
        if speaking {
            green()
        } else {
            Color::TRANSPARENT
        },
        config.ring,
    );
    // Degradê opcional do fundo sem câmera: o topo escurece, como o `::before` do placeholder.
    let shade = (config.tile_bg == TileBg::Gradient && !call.cameras.contains_key(&p.identity))
        .then(|| {
            container(space())
                .id("tile-degrade")
                .width(Length::Fill)
                .height(Length::Fill)
                .style(|_| container::Style {
                    background: Some(Background::Gradient(Gradient::Linear(
                        gradient::Linear::new(Radians(std::f32::consts::PI))
                            .add_stop(0.0, Color::from_rgba8(0, 0, 0, 0.55))
                            .add_stop(0.62, Color::TRANSPARENT),
                    ))),
                    border: border::rounded(18),
                    ..Default::default()
                })
        });
    let body = stack![
        face,
        shade,
        container(tag)
            .align_left(Length::Fill)
            .align_bottom(Length::Fill)
            .padding(10),
        ring,
    ];
    let bg = m.tint(name).unwrap_or(bg2());
    let tile = container(body)
        .width(size.width)
        .height(size.height)
        .clip(true)
        .style(move |_| container::Style {
            background: Some(bg.into()),
            border: border::rounded(18),
            ..Default::default()
        });
    if p.is_local {
        return tile.into();
    }
    // Mudo pra mim no canto: aparece no hover e fica fixo enquanto a pessoa está mutada.
    let silenced = config.volume_of(name) == 0;
    let corner = container(container(mute_button(name, silenced)).style(theme::pill))
        .align_right(Length::Fill)
        .align_top(Length::Fill)
        .padding(10);
    let tile: Element<'_, Msg> = if silenced {
        stack![tile, corner].into()
    } else {
        hover(tile, corner)
    };
    // O botão do canto captura o clique dele: o `mouse_area` só vê o que sobra.
    mouse_area(tile)
        .on_press(Msg::OpenVolume(name.to_owned()))
        .on_right_press(Msg::OpenVolume(name.to_owned()))
        .into()
}

/// Botão de mudo de uma pessoa (ou da transmissão dela), só pra mim: zera o volume ou
/// volta no de antes.
pub(super) fn mute_button<'a>(name: &str, silenced: bool) -> Element<'a, Msg> {
    let (glyph, color, tip) = if silenced {
        (VOLUME_X, red(), "Voltar a ouvir")
    } else {
        (VOLUME, fg(), "Silenciar pra mim")
    };
    let b = button(container(icon(glyph, 16.0, color)).center(28))
        .padding(0)
        .style(theme::ghost)
        .on_press(Msg::MutePerson(name.to_owned()));
    tipped(b.into(), tip)
}

/// Tile da transmissão de alguém. Sem assistir: a prévia borrada e o botão. Assistindo: o
/// vídeo, com tela cheia e parar no canto.
fn screen_tile<'a>(
    m: &'a Main,
    call: &'a ActiveCall,
    config: &'a Config,
    p: &'a Live,
    size: Size,
) -> Element<'a, Msg> {
    if p.is_local {
        return own_tile(m, call, p, size);
    }
    let watching = call.watching.as_ref() == Some(&p.identity);
    let mut body = stack![];
    if watching {
        body = body.push(screen_image(call, 14.0));
        let stop = button(text("Parar").size(12.5).font(theme::SEMIBOLD))
            .padding([5, 10])
            .style(theme::outline)
            .on_press(Msg::Watch(None));
        // Tela cheia e mudo da transmissão, os mesmos do painel de volume, sem o clique direito.
        let key = Config::screen_key(voice::name_of(p));
        let silenced = config.volume_of(&key) == 0;
        let full = button(container(icon(MAXIMIZE, 16.0, fg())).center(28))
            .padding(0)
            .style(theme::ghost)
            .on_press(Msg::Fullscreen);
        // O Parar vai na mesma pílula: solto, sem fundo, sumia em cima do vídeo.
        let theater = button(container(icon(THEATER, 16.0, fg())).center(28))
            .padding(0)
            .style(theme::ghost)
            .on_press(Msg::ToggleTheater);
        let tools = container(
            row![
                tipped(theater.into(), "Modo teatro (T)"),
                tipped(full.into(), "Tela cheia (F)"),
                mute_button(&key, silenced),
                stop
            ]
            .spacing(2)
            .align_y(Alignment::Center),
        )
        .id("ferramentas-assistindo")
        .padding(Padding {
            right: 4.0,
            ..Padding::ZERO
        })
        .style(theme::pill);
        body = body.push(
            container(tools)
                .align_right(Length::Fill)
                .align_top(Length::Fill)
                .padding(10),
        );
    } else {
        if let Some(preview) = call.previews.get(&p.identity) {
            body = body.push(
                image(preview.clone())
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .content_fit(ContentFit::Cover),
            );
        }
        let watch = button(text("Assistir transmissão").size(14).font(theme::BOLD))
            .padding([9, 18])
            .style(theme::primary)
            .on_press(Msg::Watch(Some(p.identity.clone())));
        body = body.push(
            container(center(watch))
                .width(Length::Fill)
                .height(Length::Fill)
                .style(theme::fill(Color::from_rgba8(0, 0, 0, 0.45))),
        );
    }
    body = body.push(screen_tag(m, call, p, size.width));
    let tile = container(body)
        .width(size.width)
        .height(size.height)
        .clip(true)
        .style(rounded_stage);
    // Clique na assistida aumenta, dois ligam a tela cheia; botão direito abre o volume dela.
    let mut area =
        mouse_area(tile).on_right_press(Msg::OpenVolume(Config::screen_key(voice::name_of(p))));
    if watching {
        area = area.on_press(Msg::FocusScreen);
    }
    area.into()
}

/// Tile da própria transmissão: a prévia do que sai, com Trocar no canto. Sem foco a
/// prévia para no último quadro, com o aviso.
fn own_tile<'a>(m: &'a Main, call: &'a ActiveCall, p: &'a Live, size: Size) -> Element<'a, Msg> {
    let preview: Element<'_, Msg> = match &call.own {
        Some(a) => image(a.handle().clone())
            .width(Length::Fill)
            .height(Length::Fill)
            .content_fit(ContentFit::Contain)
            .into(),
        None => center(text("Carregando a prévia…").size(13).color(fg2())).into(),
    };
    let swap = button(text("Trocar").size(12.5).font(theme::SEMIBOLD))
        .padding([5, 10])
        .style(theme::outline)
        .on_press_maybe((call.share == State::Live).then_some(Msg::ShareSwap));
    let corner = |e: Element<'a, Msg>, right: bool| {
        let c = container(e).align_top(Length::Fill).padding(10);
        if right {
            c.align_right(Length::Fill)
        } else {
            c.align_left(Length::Fill)
        }
    };
    let paused = call.preview_paused.then(|| {
        let note = text("Prévia pausada").size(12).color(fg2());
        corner(
            container(note).padding([4, 9]).style(theme::pill).into(),
            false,
        )
    });
    let body = stack![preview, corner(swap.into(), true)]
        .push(paused)
        .push(screen_tag(m, call, p, size.width));
    // Fundo de tile, não de palco: carregando, o tile não some no escuro.
    container(body)
        .width(size.width)
        .height(size.height)
        .clip(true)
        .style(|_| container::Style {
            background: Some(bg2().into()),
            border: border::rounded(18),
            ..Default::default()
        })
        .into()
}

/// Transmissão assistida em tela cheia, sem a barra lateral. A barra de controles aparece
/// com o mouse perto do pé, com "Fechar transmissão" no lugar de sair; Esc ou duplo clique volta.
pub fn full<'a>(m: &'a Main, call: &'a ActiveCall, config: &'a Config) -> Element<'a, Msg> {
    // Duplo clique sai da tela cheia, como o Esc.
    let base = with_bar(call, config, move |_| {
        mouse_area(screen_image(call, 15.0))
            .on_double_click(Msg::Escape)
            .into()
    });
    let mut layers = vec![container(base).style(theme::fill(theme::stage_bg())).into()];
    layers.extend(stage_tools(call, config));
    layers.extend(foco_strip(call));
    overlays(m, call, config, &mut layers);
    stack(layers).into()
}

/// Canto da tela cheia e do teatro: silenciar a live, tela cheia do sistema (só no teatro) e
/// sair. Sempre à mostra, como o resto do que não some sozinho.
fn stage_tools<'a>(call: &'a ActiveCall, config: &'a Config) -> Option<Element<'a, Msg>> {
    let live = call
        .live
        .iter()
        .flatten()
        .find(|l| Some(&l.identity) == call.watching.as_ref())?;
    let key = Config::screen_key(voice::name_of(live));
    let tool = |glyph, msg, tip| {
        let b = button(container(icon(glyph, 16.0, fg())).center(28))
            .padding(0)
            .style(theme::ghost)
            .on_press(msg);
        tipped(b.into(), tip)
    };
    let theater = call.view == voice::View::Theater;
    let tools = row![mute_button(&key, config.volume_of(&key) == 0)]
        .push(theater.then(|| tool(MAXIMIZE, Msg::Fullscreen, "Tela cheia (F)")))
        .push(tool(
            CLOSE,
            Msg::Escape,
            if theater {
                "Sair do modo teatro (Esc)"
            } else {
                "Sair da tela cheia (Esc)"
            },
        ))
        .spacing(2)
        .align_y(Alignment::Center);
    Some(
        container(container(tools).padding([2, 4]).style(theme::pill))
            .align_right(Length::Fill)
            .align_top(Length::Fill)
            .padding(10)
            .into(),
    )
}

/// Faixa vermelha do modo foco: não tem como esconder, pra ninguém achar que o áudio quebrou.
fn foco_strip(call: &ActiveCall) -> Option<Element<'_, Msg>> {
    if !call.foco.on {
        return None;
    }
    let heard: Vec<&str> = call
        .live
        .iter()
        .flatten()
        .filter(|l| !l.is_local && call.foco.allowed.contains(voice::name_of(l)))
        .map(voice::name_of)
        .collect();
    let who = match heard.as_slice() {
        [] => "ninguém".to_owned(),
        [one] => (*one).to_owned(),
        [init @ .., last] => format!("{} e {last}", init.join(", ")),
    };
    let off = button(text("Desligar").size(12.5).font(theme::SEMIBOLD))
        .padding([3, 10])
        .style(theme::outline_on_color)
        .on_press(Msg::ToggleFoco);
    let strip = row![
        text("MODO FOCO")
            .size(13)
            .font(theme::BOLD)
            .color(theme::ON_COLOR),
        container(
            text(format!("você está ouvindo só {who}"))
                .size(13)
                .color(theme::ON_COLOR)
                .wrapping(Wrapping::None)
        )
        .width(Length::Fill)
        .clip(true),
        tipped(off.into(), "Ctrl+Shift+F"),
    ]
    .spacing(12)
    .align_y(Alignment::Center);
    Some(
        container(strip)
            .width(Length::Fill)
            .padding([6, 14])
            .style(theme::fill(Color::from_rgb8(0xb3, 0x26, 0x26)))
            .into(),
    )
}

/// "A transmissão terminou": o último quadro escurecido no fundo, o nome e o Fechar. Fica até
/// fechar ou até a pessoa voltar a transmitir (aí a transmissão reabre sozinha), como no site.
fn ended_card(call: &ActiveCall) -> Option<Element<'_, Msg>> {
    let ended = call.ended.as_ref()?;
    let close = button(text("Fechar").size(13).font(theme::SEMIBOLD))
        .padding([5, 16])
        .style(theme::outline_on_color)
        .on_press(Msg::CloseEnded);
    let body = column![
        text("A transmissão terminou")
            .size(16)
            .font(theme::BOLD)
            .color(theme::ON_COLOR),
        text(ended.name.as_str())
            .size(13)
            .color(theme::ON_COLOR_DIM),
        close
    ]
    .spacing(6)
    .align_x(Alignment::Center);
    let mut card = stack![];
    if let Some(frame) = &ended.frame {
        card = card.push(
            image(frame.handle().clone())
                .width(Length::Fill)
                .height(Length::Fill)
                .content_fit(ContentFit::Cover),
        );
    }
    card = card
        .push(
            container(space())
                .width(Length::Fill)
                .height(Length::Fill)
                .style(theme::fill(Color::from_rgba8(0, 0, 0, 0.62))),
        )
        .push(center(body));
    Some(
        center(opaque(
            container(card)
                .width(ENDED.width)
                .height(ENDED.height)
                .clip(true)
                .style(floating(edge())),
        ))
        .into(),
    )
}

/// Com a transmissão grande ou em tela cheia, o botão vermelho fecha ela, não a call.
fn bar_closes_share(call: &ActiveCall) -> bool {
    call.watching.is_some() && call.view != voice::View::Tile
}

/// O palco não tem largura pra barra inteira: "Sair" vira ícone e os espaços apertam.
fn bar_compact(call: &ActiveCall, width: f32) -> bool {
    width
        < if bar_closes_share(call) {
            BAR_FULL_CLOSING
        } else {
            BAR_FULL
        }
}

/// Lado de cada quadrado da barra. Apertada, divide o que sobra entre os 8 (7 botões e o de
/// sair, que vira quadrado): 16 de margem, 12 de padding, 7 vãos de 4 e a seta, se houver.
fn bar_square(call: &ActiveCall, width: f32) -> f32 {
    if !bar_compact(call, width) {
        return BAR_SQUARE;
    }
    let arrow = if call.share == State::Live { 28.0 } else { 0.0 };
    ((width - 16.0 - 12.0 - 28.0 - arrow) / 8.0)
        .floor()
        .clamp(BAR_SQUARE_MIN, BAR_SQUARE)
}

fn bar<'a>(call: &'a ActiveCall, config: &'a Config, width: f32) -> Element<'a, Msg> {
    let compact = bar_compact(call, width);
    let side = bar_square(call, width);
    let square = |glyph, off, msg, tip| {
        let color = if off { red() } else { fg2() };
        let b = button(container(icon(glyph, 20.0, color)).center(side))
            .padding(0)
            .style(theme::bar_button(off))
            .on_press(msg);
        tipped(b.into(), tip)
    };
    let mic = square(
        if config.mic_muted { MIC_OFF } else { MIC },
        config.mic_muted,
        Msg::ToggleMic,
        if config.mic_muted {
            "Ligar o microfone (Ctrl+Shift+M)"
        } else {
            "Desligar o microfone (Ctrl+Shift+M)"
        },
    );
    let ears = square(
        if config.deafened {
            HEADPHONES_OFF
        } else {
            HEADPHONES
        },
        config.deafened,
        Msg::ToggleDeafen,
        if config.deafened {
            "Voltar a ouvir (Ctrl+Shift+D)"
        } else {
            "Parar de ouvir (Ctrl+Shift+D)"
        },
    );
    let filming = matches!(
        call.camera,
        crate::camera::State::Starting | crate::camera::State::On
    );
    let camera = button(
        container(icon(
            if filming { VIDEO } else { VIDEO_OFF },
            20.0,
            if filming { accent2() } else { fg2() },
        ))
        .center(side),
    )
    .padding(0)
    .style(theme::bar_toggle(filming))
    .on_press_maybe(call.call.is_some().then_some(Msg::ToggleCamera));
    let camera = tipped(
        container(camera).id("camera").into(),
        if filming {
            "Desligar a câmera (Ctrl+Shift+V)"
        } else {
            "Ligar a câmera (Ctrl+Shift+V)"
        },
    );
    let on_air = matches!(call.share, State::Choosing | State::Live);
    let screen =
        button(container(icon(SCREEN, 20.0, if on_air { accent2() } else { fg2() })).center(side))
            .padding(0)
            .style(theme::bar_toggle(on_air))
            .on_press_maybe(call.call.is_some().then_some(Msg::ShareButton));
    let screen = tipped(
        screen.into(),
        match call.share {
            State::Live => "Parar de transmitir",
            State::Choosing => "Cancelar",
            _ => "Transmitir a tela",
        },
    );
    // No ar, a seta ao lado abre o menu: áudio e trocar o que sai.
    let arrow = (call.share == State::Live).then(|| {
        let b = button(
            container(icon(CHEVRON_UP, 18.0, accent2()))
                .center_x(26)
                .center_y(side),
        )
        .padding(0)
        .style(theme::bar_toggle(true))
        .on_press(Msg::ShareMenu);
        tipped(b.into(), "Opções da transmissão")
    });
    let screen = row![screen]
        .push(arrow)
        .spacing(2)
        .align_y(Alignment::Center);
    let inviting = call.people.is_some();
    let invite = button(
        container(icon(
            USER_PLUS,
            20.0,
            if inviting { accent2() } else { fg2() },
        ))
        .center(side),
    )
    .padding(0)
    .style(theme::bar_toggle(inviting))
    .on_press(Msg::People(people::Msg::Open));
    let invite = tipped(container(invite).id("chamar").into(), "Chamar pessoas");
    let open = call.board.open;
    let sounds =
        button(container(icon(MUSIC, 20.0, if open { accent2() } else { fg2() })).center(side))
            .padding(0)
            .style(theme::bar_toggle(open))
            .on_press(Msg::Soundboard(board::Msg::Open));
    let sounds = tipped(sounds.into(), "Soundboard");
    let talking = call.talk.open;
    let unread = call.talk.unread;
    let glyph = if talking {
        accent2()
    } else if unread > 0 {
        idle()
    } else {
        fg2()
    };
    let chat = button(container(icon(MESSAGE, 20.0, glyph)).center(side))
        .padding(0)
        .style(theme::bar_toggle(talking))
        .on_press(Msg::Talk(talk::Msg::Open));
    let chat = tipped(
        chat.into(),
        match unread {
            0 => "Chat da call".to_owned(),
            1 => "Chat da call: 1 mensagem nova".to_owned(),
            n => format!("Chat da call: {n} mensagens novas"),
        },
    );
    let separator = container(space())
        .width(1)
        .height(28)
        .style(theme::fill(edge2()));
    let closing = bar_closes_share(call);
    let (label, msg) = if closing {
        ("Fechar transmissão", Msg::Watch(None))
    } else {
        ("Sair", Msg::Leave)
    };
    let leave: Element<'_, Msg> = if compact {
        let glyph = if closing { CLOSE } else { PHONE_OFF };
        let b = button(container(icon(glyph, 20.0, fg())).center(side))
            .padding(0)
            .style(theme::leave)
            .on_press(msg);
        tipped(container(b).id("sair").into(), label)
    } else {
        let b = button(
            text(label)
                .size(15)
                .font(theme::BOLD)
                .center()
                .height(Length::Fill),
        )
        .padding([0, 20])
        .height(BAR_SQUARE)
        .style(theme::leave)
        .on_press(msg);
        container(b).id("sair").into()
    };

    container(
        row![mic, ears, camera, screen, sounds, chat, invite]
            .push((!compact).then_some(separator))
            .push(leave)
            .spacing(if compact { 4 } else { 8 })
            .align_y(Alignment::Center),
    )
    .padding([8, if compact { 6 } else { 10 }])
    .style(theme::bar)
    .into()
}

/// "Conexão instável" no tile da própria pessoa: triângulo e texto vermelhos, como na web.
fn unstable_tag<'a>() -> Element<'a, Msg> {
    row![
        icon(ALERT, 14.0, red()),
        text("Conexão instável")
            .size(12)
            .font(theme::SEMIBOLD)
            .color(red())
            .wrapping(Wrapping::None)
    ]
    .spacing(4)
    .align_y(Alignment::Center)
    .into()
}

/// Gravação em andamento, como na web: moldura vermelha no palco e o aviso no canto.
fn recording<'a>() -> Element<'a, Msg> {
    let frame = container(space())
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_| container::Style {
            border: border::width(3).color(red()),
            ..Default::default()
        });
    let label = row![
        icon(VIDEO, 16.0, red()),
        text("Esta reunião está sendo gravada")
            .size(13.5)
            .font(theme::SEMIBOLD)
            .color(idle())
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    let note = container(label).padding([7, 14]).style(theme::tooltip);
    stack![
        frame,
        container(note)
            .align_right(Length::Fill)
            .align_top(Length::Fill)
            .padding(14)
    ]
    .into()
}

fn banner<'a>(attempt: u32) -> Element<'a, Msg> {
    let label = match attempt {
        0 => "Reconectando…".to_owned(),
        n => format!("Reconectando ({n} de {MAX_ATTEMPTS})"),
    };
    let label = text(label).size(13.5).font(theme::SEMIBOLD).color(idle());
    container(container(label).padding([7, 14]).style(theme::tooltip))
        .center_x(Length::Fill)
        .padding(14)
        .into()
}

/// O que a transmissão mostra logo acima da barra: nunca mais de um por vez.
fn share_overlay<'a>(call: &'a ActiveCall, config: &'a Config) -> Option<Element<'a, Msg>> {
    let content = match call.share {
        State::Choosing => choosing(call),
        State::Failed => {
            let label = text("Não foi possível transmitir a tela.")
                .size(13.5)
                .font(theme::SEMIBOLD)
                .color(idle());
            // Refaz o pedido de antes: mesma qualidade, áudio e, no Windows, a mesma fonte.
            let retry = button(text("Tentar de novo").size(13).font(theme::SEMIBOLD))
                .padding([5, 12])
                .style(theme::outline)
                .on_press(Msg::ShareStart);
            container(row![label, retry].spacing(14).align_y(Alignment::Center))
                .padding([7, 14])
                .style(theme::tooltip)
                .into()
        }
        // O seletor do Windows aberto pelo Trocar.
        State::Live if call.share_panel && cfg!(windows) => picker(call, config),
        State::Live if call.share_menu => share_menu(call),
        State::Live => return None,
        _ if call.share_panel && cfg!(windows) && again(call, config).is_none() => {
            picker(call, config)
        }
        _ if call.share_panel => share_card(call, config),
        _ => return None,
    };
    Some(
        container(opaque(content))
            .center_x(Length::Fill)
            .align_bottom(Length::Fill)
            .padding(Padding::ZERO.bottom(ABOVE_BAR))
            .into(),
    )
}

fn choosing(call: &ActiveCall) -> Element<'_, Msg> {
    let cancel = button(text("Cancelar").size(13).font(theme::SEMIBOLD))
        .padding([5, 12])
        .style(theme::outline)
        .on_press(Msg::ShareStop);
    // No Windows o alvo já veio do nosso seletor, e no Linux o token reabre a lembrada: só
    // falta o primeiro quadro.
    let restoring = call
        .share_source
        .as_ref()
        .is_some_and(|s| s.token.is_some());
    let label = if cfg!(windows) || restoring {
        "Abrindo a captura…"
    } else {
        "Escolha a tela na janela do sistema…"
    };
    let line = row![text(label).size(13.5).font(theme::SEMIBOLD), cancel,]
        .spacing(14)
        .align_y(Alignment::Center);
    container(line)
        .padding([7, 14])
        .style(theme::tooltip)
        .into()
}

/// Fonte lembrada que o painel oferece transmitir de novo, com o nome atual. No Linux só com
/// o token; no Windows, até a lista mostrar que ela sumiu ou a pessoa pedir outra.
fn again<'a>(call: &'a ActiveCall, config: &'a Config) -> Option<&'a Source> {
    let last = config.share_last.as_ref()?;
    if call.share_other || (!cfg!(windows) && last.token.is_none()) {
        return None;
    }
    match (&call.share_sources, &call.share_source) {
        (Some(_), Some(found)) if cfg!(windows) => Some(found),
        _ => Some(last),
    }
}

/// Qualidade da próxima transmissão. Sem fundo clicável, como o painel de volume. Com fonte
/// lembrada, transmitir ela de novo é a ação principal, e "Escolher outra" abre o seletor.
fn share_card<'a>(call: &'a ActiveCall, config: &'a Config) -> Element<'a, Msg> {
    let close = button(container(icon(CLOSE, 16.0, fg2())).center(28))
        .padding(0)
        .style(theme::ghost)
        .on_press(Msg::ShareButton);
    let head = row![
        text("Transmitir a tela")
            .size(14.4)
            .font(theme::SEMIBOLD)
            .width(Length::Fill),
        close
    ]
    .align_y(Alignment::Center);

    let options = Quality::ALL.map(|quality| {
        let label = row![
            text(quality.label())
                .size(14)
                .font(theme::MEDIUM)
                .width(Length::Fill),
            text(quality.detail()).size(12.5),
        ]
        .align_y(Alignment::Center);
        button(label)
            .padding([8, 12])
            .width(Length::Fill)
            .style(theme::nav_item(quality == config.share_quality))
            .on_press(Msg::ShareQuality(quality))
            .into()
    });
    let wide = |label: String, style: fn(&Theme, button::Status) -> button::Style, msg| {
        // Sobra do painel e do botão: 12 de cada lado em cada um.
        let label = ellipsize(&label, 14.5, SHARE_PANEL - 48.0);
        button(
            text(label)
                .size(14.5)
                .font(theme::BOLD)
                .center()
                .width(Length::Fill),
        )
        .padding(10)
        .width(Length::Fill)
        .style(style)
        .on_press_maybe(msg)
    };
    let start = match again(call, config) {
        // No Windows a lista ainda pode estar chegando: o clique espera ela achar a fonte.
        Some(last) => column![
            wide(
                format!("Transmitir de novo: {last}"),
                theme::primary,
                (!cfg!(windows) || call.share_sources.is_some()).then_some(Msg::ShareStart),
            ),
            wide(
                "Escolher outra".into(),
                theme::outline,
                Some(Msg::ShareOther)
            ),
        ]
        .spacing(6),
        None => column![wide(
            "Transmitir".into(),
            theme::primary,
            Some(Msg::ShareStart)
        )],
    };
    let audio = toggler(config.share_audio)
        .label("Transmitir áudio")
        .on_toggle(Msg::ShareAudio)
        .size(20)
        .text_size(14.4);

    let body = column![head, Column::with_children(options).spacing(2)]
        .push(audio)
        .push(start)
        .spacing(10);
    container(body)
        .width(SHARE_PANEL)
        .padding(12)
        .style(floating(edge()))
        .into()
}

/// Seletor do Windows: abas de aplicativos e telas, miniatura com o nome embaixo, áudio e
/// qualidade. No Linux quem escolhe é o portal, e vale o [`share_card`].
pub(super) fn picker<'a>(call: &'a ActiveCall, config: &'a Config) -> Element<'a, Msg> {
    let close = button(container(icon(CLOSE, 16.0, fg2())).center(28))
        .padding(0)
        .style(theme::ghost)
        .on_press(Msg::ShareButton);
    let head = row![
        text("Transmitir a tela")
            .size(14.4)
            .font(theme::SEMIBOLD)
            .width(Length::Fill),
        close
    ]
    .align_y(Alignment::Center);

    let tab = |label, windows: bool| {
        button(text(label).size(14).font(theme::SEMIBOLD).center())
            .padding([7, 16])
            .style(theme::nav_item(call.share_windows == windows))
            .on_press(Msg::ShareTab(windows))
    };
    let tabs = row![tab("Aplicativos", true), tab("Telas", false)].spacing(6);

    let grid: Element<'_, Msg> = match &call.share_sources {
        None => center(text("Lendo telas e janelas…").size(13.5).color(fg2()))
            .height(PICKER_GRID)
            .into(),
        Some(list) => {
            let tiles: Vec<Element<'_, Msg>> = list
                .iter()
                .filter(|(s, _)| s.window == call.share_windows)
                .map(|(s, thumb)| {
                    source_tile(s, thumb.as_ref(), call.share_source.as_ref() == Some(s))
                })
                .collect();
            if tiles.is_empty() {
                center(text("Nenhuma janela aberta.").size(13.5).color(fg2()))
                    .height(PICKER_GRID)
                    .into()
            } else {
                let mut rows = Column::new().spacing(8);
                let mut tiles = tiles.into_iter().peekable();
                while tiles.peek().is_some() {
                    let mut line = Row::new().spacing(8);
                    for _ in 0..PICKER_COLUMNS {
                        line = line.push(match tiles.next() {
                            Some(t) => t,
                            None => space().width(Length::FillPortion(1)).into(),
                        });
                    }
                    rows = rows.push(line);
                }
                scrollable(rows)
                    .height(PICKER_GRID)
                    .style(theme::thin_scroll)
                    .into()
            }
        }
    };

    let quality = pick_list(Quality::ALL, Some(config.share_quality), Msg::ShareQuality)
        .padding([8, 12])
        .style(theme::pick);
    let audio = checkbox(config.share_audio)
        .label(if call.share_windows {
            "Áudio do aplicativo"
        } else {
            "Áudio do computador"
        })
        .on_toggle(Msg::ShareAudio)
        .size(18)
        .text_size(14);
    // Pelo Trocar, a qualidade e o áudio seguem os da transmissão no ar.
    let swapping = call.share == State::Live;
    let label = if swapping { "Trocar" } else { "Transmitir" };
    let start = button(text(label).size(14.5).font(theme::BOLD).center())
        .padding([10, 22])
        .style(theme::primary)
        .on_press_maybe(call.share_source.is_some().then_some(Msg::ShareStart));
    let foot = row![]
        .push((!swapping).then_some(quality))
        .push(space().width(Length::Fill))
        .push((!swapping).then_some(audio))
        .push(start)
        .spacing(14)
        .align_y(Alignment::Center);

    container(column![head, tabs, grid, foot].spacing(12))
        .width(PICKER)
        .padding(14)
        .style(floating(edge()))
        .into()
}

/// Miniatura em 16:9 com o nome pequeno embaixo.
fn source_tile<'a>(
    source: &'a Source,
    thumb: Option<&'a image::Handle>,
    chosen: bool,
) -> Element<'a, Msg> {
    let preview: Element<'_, Msg> = match thumb {
        Some(h) => image(h.clone())
            .width(Length::Fill)
            .height(THUMB_HEIGHT)
            .content_fit(ContentFit::Contain)
            .into(),
        None => container(space())
            .width(Length::Fill)
            .height(THUMB_HEIGHT)
            .style(theme::fill(bg()))
            .into(),
    };
    let name = text(ellipsize(&source.to_string(), THUMB_NAME_SIZE, THUMB_NAME))
        .size(THUMB_NAME_SIZE)
        .color(if chosen { fg() } else { fg2() })
        .wrapping(Wrapping::None);
    button(column![preview, name].spacing(6))
        .padding(6)
        .width(Length::FillPortion(1))
        .style(theme::nav_item(chosen))
        .on_press(Msg::ShareSource(source.clone()))
        .into()
}

/// Corta numa linha com reticências pra caber em `width`. O `text` do iced 0.14 não corta
/// sozinho: sem quebra, vaza pro vizinho.
fn ellipsize(content: &str, size: f32, width: f32) -> String {
    let fits = |s: &str| text_width(s, size) <= width;
    if fits(content) {
        return content.to_owned();
    }
    // Maior prefixo que cabe junto com a reticência.
    let ends: Vec<usize> = content.char_indices().map(|(i, _)| i).collect();
    let n = ends.partition_point(|&end| fits(&format!("{}…", &content[..end])));
    format!("{}…", content[..ends[n.saturating_sub(1)]].trim_end())
}

/// Largura de uma linha na fonte do corpo, medida como o `text` desenha.
fn text_width(content: &str, size: f32) -> f32 {
    use iced::advanced::graphics::text::Paragraph;
    use iced::advanced::text::{Paragraph as _, Text};
    use iced::widget::text::{Alignment, LineHeight, Shaping};
    Paragraph::with_text(Text {
        content,
        bounds: Size::INFINITE,
        size: size.into(),
        line_height: LineHeight::default(),
        font: theme::BODY,
        align_x: Alignment::Default,
        align_y: iced::alignment::Vertical::Top,
        shaping: Shaping::default(),
        wrapping: Wrapping::None,
    })
    .min_bounds()
    .width
}

/// Menu da seta do botão de transmitir: liga ou desliga o áudio e troca o que sai.
fn share_menu(call: &ActiveCall) -> Element<'_, Msg> {
    let item = |glyph, label: &'static str, msg| -> Element<'_, Msg> {
        button(
            row![
                icon(glyph, 16.0, fg2()),
                text(label).size(14).font(theme::MEDIUM)
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        )
        .padding([8, 12])
        .width(Length::Fill)
        .style(theme::nav_item(false))
        .on_press(msg)
        .into()
    };
    let sound = if call.share_sound {
        item(VOLUME_X, "Desativar áudio", Msg::ShareSound)
    } else {
        item(VOLUME, "Ativar áudio", Msg::ShareSound)
    };
    let swap = item(SCREEN, "Trocar transmissão", Msg::ShareSwap);
    container(column![sound, swap].spacing(2))
        .width(SHARE_MENU)
        .padding(6)
        .style(floating(edge()))
        .into()
}

/// Painel solto sobre o palco.
pub(super) fn floating(ring: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(bg2().into()),
        text_color: Some(fg()),
        border: border::rounded(14).color(ring).width(1),
        shadow: iced::Shadow {
            color: iced::Color::from_rgba8(0, 0, 0, 0.45),
            offset: iced::Vector::new(0.0, 12.0),
            blur_radius: 32.0,
        },
        ..Default::default()
    }
}

/// Ganho real da posição do slider: 100 vale 200%. A posição padrão dá 1,0082 e mostra 100%.
fn percent(slider: u8) -> String {
    let gain = if slider == VOLUME_PADRAO {
        1.0
    } else {
        crate::audio::gain(slider)
    };
    format!("{}%", (gain * 100.0).round())
}

/// Mudo, rótulo, slider e percentual de uma chave de volume.
fn volume_line<'a>(config: &Config, key: String, label: &'a str) -> Row<'a, Msg> {
    let volume = config.volume_of(&key);
    let mute = mute_button(&key, volume == 0);
    let level = slider(0..=100u8, volume, move |v| Msg::Volume(key.clone(), v))
        .on_release(Msg::VolumeDone)
        .width(Length::Fill);
    row![
        mute,
        // Largura fixa: os dois sliders da pessoa começam no mesmo ponto.
        text(label).size(13).color(fg2()).width(LABEL),
        level,
        text(percent(volume))
            .size(13)
            .color(fg2())
            .width(42)
            .align_x(Alignment::End),
    ]
    .spacing(10)
    .align_y(Alignment::Center)
}

/// Volume de uma pessoa. Fecha no X, no Escape ou com um clique fora (`overlays`).
fn volume_card<'a>(call: &'a ActiveCall, config: &'a Config, name: &'a str) -> Element<'a, Msg> {
    let screen = name.ends_with(SCREEN_KEY);
    let close = button(container(icon(CLOSE, 16.0, fg2())).center(28))
        .padding(0)
        .style(theme::ghost)
        .on_press(Msg::CloseVolume);
    let head = row![
        container(
            text(name)
                .size(14.4)
                .font(theme::SEMIBOLD)
                .wrapping(Wrapping::None)
        )
        .width(Length::Fill)
        .clip(true),
        close
    ]
    .align_y(Alignment::Center);

    let line = volume_line(
        config,
        name.to_owned(),
        if screen { "Transmissão" } else { "Voz" },
    );
    // Da pessoa: os sons que ela toca na soundboard, num volume à parte, como no site.
    let sounds = (!screen).then(|| volume_line(config, Config::soundboard_key(name), "Soundboard"));

    // Da transmissão assistida: tela cheia completa e parar, só por aqui.
    let watched = call
        .live
        .iter()
        .flatten()
        .find(|l| Some(&l.identity) == call.watching.as_ref())
        .is_some_and(|l| Config::screen_key(voice::name_of(l)) == name);
    let actions = watched.then(|| {
        let small = |label, msg| {
            button(text(label).size(13).font(theme::SEMIBOLD).center())
                .padding([6, 12])
                .width(Length::Fill)
                .style(theme::outline)
                .on_press(msg)
        };
        row![
            small("Tela cheia", Msg::Fullscreen),
            small("Parar de assistir", Msg::Watch(None))
        ]
        .spacing(8)
    });

    // Da pessoa: quem segue audível no modo foco. Marcar vale também com o foco desligado.
    let foco = (!screen).then(|| {
        checkbox(call.foco.allowed.contains(name))
            .label(if call.foco.on {
                "Continuar ouvindo no foco"
            } else {
                "Ouvir no modo foco (Ctrl+Shift+F liga)"
            })
            .on_toggle(|_| Msg::FocoOuve(name.to_owned()))
            .size(18)
            .text_size(13)
    });

    let ring = if call.speaking(name) {
        accent()
    } else {
        edge()
    };
    container(
        column![head, line]
            .push(sounds)
            .push(foco)
            .push(actions)
            .spacing(10),
    )
    .width(PANEL.width)
    .padding(12)
    .style(floating(ring))
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentual_e_o_ganho_real_do_slider() {
        assert_eq!(percent(0), "0%");
        assert_eq!(percent(71), "100%");
        assert_eq!(percent(100), "200%");
        assert_eq!(percent(50), "50%");
    }

    #[test]
    fn rotulos_de_volume_cabem_na_coluna() {
        for label in ["Voz", "Transmissão", "Soundboard"] {
            assert!(text_width(label, 13.0) <= LABEL, "{label}");
        }
    }

    #[test]
    fn nome_comprido_corta_com_reticencias_na_largura() {
        assert_eq!(ellipsize("Spotify", 12.0, 180.0), "Spotify");
        let longo = "Concord - chamada de voz self-hosted - Google Chrome ".repeat(3);
        let curto = ellipsize(&longo, 12.0, 180.0);
        assert!(curto.ends_with('…'), "{curto}");
        assert!(text_width(&curto, 12.0) <= 180.0, "{curto}");
        assert!(longo.starts_with(curto.trim_end_matches('…')), "{curto}");
        assert!(
            curto.chars().count() > 10,
            "corta perto da borda, não no começo: {curto}"
        );
    }
}
