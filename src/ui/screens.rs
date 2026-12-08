//! Telas fora da sidebar: endereço, login, offline, home e configurações.
use iced::widget::{
    Column, Row, button, center, column, container, mouse_area, opaque, pick_list, row, scrollable,
    slider, space, stack, text, text_input, toggler,
};
use iced::{Alignment, Color, Element, Length, Theme};

use super::sidebar::{CLOSE, icon, mark, tipped};
use super::theme::{self, bg, fg, fg2, fg3, green, idle, red};
use super::voice::Probe;
use super::{
    Control, ID_SENHA, ID_SERVIDOR, ID_USUARIO, LoginForm, Main, Msg, Offline, ServerForm, Tab,
    avatar,
};
use crate::api::{self, Channel, ChannelKind, Participant, Secret};
use crate::audio::{
    self, GAIN_DEFAULT_DB, GAIN_MAX_DB, GAIN_MIN_DB, MANUAL_DEFAULT_DB, MANUAL_MAX_DB,
    MANUAL_MIN_DB, MicGain, NoiseLevel, Sensitivity,
};
use crate::config::{Config, RingStyle, ThemeMode, TileBg, VOLUME_PADRAO};
use crate::update::Check;

/// Primeira opção das listas de dispositivo: `None` na config.
const PADRAO: &str = "Padrão do sistema";

const COLUNA: f32 = 400.0;
/// Largura do cartão de canal na home, e quantos rostos cabem nele.
const CARTAO: f32 = 380.0;
const FACES: usize = 6;

pub(super) const EYE: &[u8] = include_bytes!("../../assets/icons/eye.svg");
pub(super) const EYE_OFF: &[u8] = include_bytes!("../../assets/icons/eye-off.svg");

fn page<'a>(content: impl Into<Element<'a, Msg>>) -> Element<'a, Msg> {
    container(center(content)).style(theme::fill(bg())).into()
}

fn branded<'a>(card: impl Into<Element<'a, Msg>>) -> Element<'a, Msg> {
    page(
        column![
            mark(76.0),
            text("Concord").size(34).font(theme::DISPLAY_HEAVY),
            space().height(22),
            container(card).padding(26).width(COLUNA).style(theme::card),
        ]
        .align_x(Alignment::Center)
        .spacing(8)
        .width(COLUNA),
    )
}

fn input<'a>(
    placeholder: &str,
    value: &str,
    style_id: &'static str,
) -> text_input::TextInput<'a, Msg> {
    text_input(placeholder, value)
        .id(style_id)
        .size(15.2)
        .padding([11, 13])
        .style(theme::field)
}

pub(super) fn labeled<'a>(label: &'a str, field: impl Into<Element<'a, Msg>>) -> Element<'a, Msg> {
    column![text(label).size(14).color(fg2()), field.into()]
        .spacing(6)
        .into()
}

fn primary<'a>(label: &'a str, msg: Option<Msg>) -> Element<'a, Msg> {
    button(
        text(label)
            .size(15.5)
            .font(theme::BOLD)
            .center()
            .width(Length::Fill),
    )
    .padding(13)
    .width(Length::Fill)
    .style(theme::primary)
    .on_press_maybe(msg)
    .into()
}

fn link<'a>(label: &'a str, msg: Option<Msg>) -> Element<'a, Msg> {
    button(text(label).size(14).center().width(Length::Fill))
        .padding([7, 12])
        .width(Length::Fill)
        .style(theme::ghost)
        .on_press_maybe(msg)
        .into()
}

fn error_line<'a>(error: Option<&'a str>) -> Option<Element<'a, Msg>> {
    error.map(|e| text(e).size(14).color(red()).into())
}

/// `stuck`: passou do tempo de espera, e dá pra desistir.
pub fn connecting<'a>(stuck: bool) -> Element<'a, Msg> {
    page(
        column![mark(76.0), text("Conectando…").size(15).color(fg2())]
            .push(stuck.then(|| {
                column![
                    space().height(6),
                    action("Cancelar", Msg::CancelConnect, theme::outline)
                ]
            }))
            .spacing(8)
            .align_x(Alignment::Center),
    )
}

pub fn server(f: &ServerForm) -> Element<'_, Msg> {
    let mut field = input("call.exemplo.com", &f.input, ID_SERVIDOR);
    if !f.busy {
        field = field
            .on_input(Msg::ServerInput)
            .on_submit(Msg::ServerSubmit);
    }
    branded(
        column![labeled("Endereço do servidor", field)]
            .push(error_line(f.error.as_deref()))
            .push(primary(
                if f.busy { "Conectando…" } else { "Continuar" },
                (!f.busy).then_some(Msg::ServerSubmit),
            ))
            .spacing(16),
    )
}

pub fn login(f: &LoginForm) -> Element<'_, Msg> {
    let mut username = input("", &f.username, ID_USUARIO);
    let mut password = input("", &f.password.0, ID_SENHA).secure(!f.show);
    if !f.busy {
        username = username.on_input(Msg::Username).on_submit(Msg::LoginSubmit);
        password = password
            .on_input(|s| Msg::Password(Secret(s)))
            .on_submit(Msg::LoginSubmit);
    }
    let eye = button(container(icon(if f.show { EYE_OFF } else { EYE }, 18.0, fg2())).center(42))
        .padding(0)
        .style(theme::ghost)
        .on_press(Msg::ShowPassword);
    let eye = tipped(
        eye.into(),
        if f.show {
            "Esconder a senha"
        } else {
            "Mostrar a senha"
        },
    );
    let password = row![password, eye].spacing(6).align_y(Alignment::Center);
    branded(
        column![labeled("Usuário", username), labeled("Senha", password)]
            .push(error_line(f.error.as_deref()))
            .push(primary(
                if f.busy { "Entrando…" } else { "Entrar" },
                (!f.busy && f.wait.is_none()).then_some(Msg::LoginSubmit),
            ))
            .push(
                text(&f.server)
                    .size(12.5)
                    .color(fg2())
                    .center()
                    .width(Length::Fill),
            )
            .push(link(
                "Trocar servidor",
                (!f.busy).then_some(Msg::ChangeServer),
            ))
            .spacing(16),
    )
}

pub fn offline(o: &Offline) -> Element<'_, Msg> {
    branded(
        column![
            text("Sem conexão").size(20).font(theme::SEMIBOLD),
            text(format!("Não foi possível falar com {}.", o.server))
                .size(14)
                .color(fg2()),
            text(format!("Tentando de novo em {} s…", o.wait.left))
                .size(13)
                .color(fg3()),
            primary("Tentar de novo", Some(Msg::Retry)),
            link("Trocar servidor", Some(Msg::ChangeServer)),
        ]
        .spacing(14),
    )
}

/// Canais de voz com gente, e quem está em cada um (sem repetir quem tem sessão fantasma).
pub(super) fn live_voice(m: &Main) -> Vec<(&Channel, Vec<&Participant>)> {
    m.channels
        .iter()
        .filter(|c| c.kind == ChannelKind::Voice)
        .filter_map(|c| {
            let who = api::occupants(m.presence.get(&c.slug)?);
            (!who.is_empty()).then_some((c, who))
        })
        .collect()
}

/// Canal de voz com gente: nome, rostos e o botão de entrar.
fn voice_card<'a>(m: &'a Main, c: &'a Channel, who: &[&'a Participant]) -> Element<'a, Msg> {
    let faces = Row::with_children(
        who.iter()
            .take(FACES)
            .map(|p| avatar::view(p.display_name(), m.avatar(p.display_name()), 30.0)),
    );
    let more = who.len().saturating_sub(FACES);
    let faces = faces
        .push((more > 0).then(|| text(format!("+{more}")).size(13).color(fg2())))
        .spacing(5)
        .align_y(Alignment::Center);
    container(
        row![
            column![text(&c.name).size(15).font(theme::SEMIBOLD), faces]
                .spacing(8)
                .width(Length::Fill),
            action("Entrar", Msg::JoinChannel(c.slug.clone()), theme::primary),
        ]
        .spacing(16)
        .align_y(Alignment::Center),
    )
    .padding(16)
    .width(CARTAO)
    .style(theme::card)
    .into()
}

pub fn home<'a>(m: &'a Main, config: &'a Config) -> Element<'a, Msg> {
    let live = live_voice(m);
    let dismiss = button(container(icon(CLOSE, 14.0, fg2())).center(24))
        .padding(0)
        .style(theme::ghost)
        .on_press(Msg::DismissNotice);
    let notice = m.notice.as_deref().map(|n| {
        row![
            text(n).size(14).color(idle()),
            tipped(dismiss.into(), "Dispensar")
        ]
        .spacing(8)
        .align_y(Alignment::Center)
    });
    let retry = m.notice_retry.as_ref().map(|slug| {
        action(
            "Tentar de novo",
            Msg::JoinChannel(slug.clone()),
            theme::outline,
        )
    });
    // Com o canal já num cartão, ou no aviso de tentar de novo, o botão seria repetido.
    let back = config
        .last_voice
        .as_deref()
        .filter(|slug| m.notice_retry.is_none() && live.iter().all(|(c, _)| c.slug != *slug))
        .and_then(|slug| {
            let voice = |c: &&Channel| c.slug == slug && c.kind == ChannelKind::Voice;
            m.channels.iter().find(voice)
        })
        .map(|c| {
            action(
                format!("Voltar pra {}", c.name),
                Msg::JoinChannel(c.slug.clone()),
                theme::outline,
            )
        });
    let body: Element<'a, Msg> = if live.is_empty() {
        text("Escolha um canal pra começar.")
            .size(16)
            .color(fg2())
            .into()
    } else {
        column![
            text("Na call agora")
                .size(13)
                .font(theme::BOLD)
                .color(fg3()),
            Column::with_children(live.iter().map(|(c, who)| voice_card(m, c, who))).spacing(10),
        ]
        .spacing(10)
        .into()
    };
    page(
        column![
            mark(92.0),
            space().height(8),
            text(format!("Bem-vindo de volta, {}.", m.user.username))
                .size(32)
                .font(theme::DISPLAY_HEAVY)
                .center(),
        ]
        .push(notice)
        .push(retry)
        .push(body)
        .push(back)
        .spacing(12)
        .padding(40)
        .align_x(Alignment::Center),
    )
}

pub fn settings<'a>(m: &'a Main, config: &'a Config, tab: Tab) -> Element<'a, Msg> {
    let item = |label, target| {
        button(text(label).size(14.4).font(theme::MEDIUM))
            .padding([8, 12])
            .width(Length::Fill)
            .style(theme::nav_item(tab == target))
            .on_press(Msg::OpenSettings(target))
    };
    let nav = container(
        column![
            item("Servidor", Tab::Server),
            item("Conta", Tab::Account),
            item("Perfil", Tab::Profile),
            item("Voz", Tab::Voice),
            item("Câmera", Tab::Camera),
            item("Notificações", Tab::Notifications),
            item("Aparência", Tab::Appearance),
            item("Soundboard", Tab::Soundboard),
            item("Experimental", Tab::Experimental),
            item("Sobre", Tab::About)
        ]
        .push(m.user.is_admin.then(|| item("Admin", Tab::Admin)))
        .spacing(4),
    )
    .padding(14)
    .width(170)
    .height(Length::Fill);

    let panel = match tab {
        Tab::Server => server_panel(m),
        Tab::Account => account_panel(m),
        Tab::Profile => super::profile::panel(m),
        Tab::Voice => voice_panel(m, config),
        Tab::Notifications => notifications_panel(config),
        Tab::Appearance => appearance_panel(config),
        Tab::Soundboard => super::board::library_panel(m),
        Tab::About => about_panel(m),
        Tab::Admin => super::admin::panel(m),
        Tab::Camera => camera_panel(m, config),
        Tab::Experimental => experimental_panel(m, config),
    };
    let close = button(container(icon(CLOSE, 16.0, fg2())).center(32))
        .padding(0)
        .style(theme::ghost)
        .on_press(Msg::CloseSettings);
    let body = column![
        row![space::horizontal(), close],
        // Rola quando a janela é pequena demais pro painel.
        scrollable(container(panel).padding([0, 14]))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(theme::thin_scroll)
    ]
    .padding(8);

    let window = container(row![
        nav,
        container(space())
            .width(1)
            .height(Length::Fill)
            .style(theme::fill(theme::edge())),
        body
    ])
    .width(680)
    .height(520)
    .style(theme::card);

    stack![
        opaque(
            mouse_area(
                container(space())
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .style(theme::backdrop)
            )
            .on_press(Msg::CloseSettings)
        ),
        center(opaque(window)),
    ]
    .into()
}

/// "O que tem de novo", uma vez depois de atualizar. Texto em [`crate::update::NEWS`]; a aba
/// "Em teste", com [`crate::update::EXPERIMENTAL`], só aparece se a lista tiver item.
pub fn news<'a>(testing: bool) -> Element<'a, Msg> {
    let (version, news) = crate::update::NEWS;
    let experimental = crate::update::EXPERIMENTAL;
    let testing = testing && !experimental.is_empty();
    let shown = if testing { experimental } else { news };
    let items = shown.iter().fold(column![].spacing(12), |list, item| {
        list.push(
            row![
                text("•").size(14).color(fg2()),
                text(*item).size(14).color(fg())
            ]
            .spacing(10),
        )
    });
    let tab = |label, on| {
        button(text(label).size(14.4).font(theme::MEDIUM))
            .padding([6, 12])
            .style(theme::nav_item(testing == on))
            .on_press(Msg::NewsTesting(on))
    };
    let tabs = (!experimental.is_empty())
        .then(|| row![tab("Novidades", false), tab("Em teste", true)].spacing(4));
    let open = testing.then(|| {
        action(
            "Abrir Experimental",
            Msg::OpenSettings(Tab::Experimental),
            theme::outline,
        )
    });
    let window = container(
        column![
            text(format!("Atualização v{version}: o que tem de novo?"))
                .size(20)
                .font(theme::DISPLAY)
        ]
        .push(tabs)
        .push(items)
        .push(
            row![space::horizontal()]
                .push(open)
                .push(action("OK", Msg::CloseNews, theme::primary))
                .spacing(8),
        )
        .spacing(20),
    )
    .padding(28)
    .width(520)
    .style(theme::card);

    stack![
        opaque(
            container(space())
                .width(Length::Fill)
                .height(Length::Fill)
                .style(theme::backdrop)
        ),
        center(opaque(window)),
    ]
    .into()
}

fn title<'a>(content: &'a str) -> Element<'a, Msg> {
    text(content).size(20).font(theme::DISPLAY).into()
}

pub(super) fn action<'a>(
    label: impl text::IntoFragment<'a>,
    msg: impl Into<Option<Msg>>,
    style: fn(&Theme, button::Status) -> button::Style,
) -> Element<'a, Msg> {
    button(text(label).size(14).font(theme::SEMIBOLD))
        .padding([9, 16])
        .style(style)
        .on_press_maybe(msg.into())
        .into()
}

/// Sair e Trocar servidor: o primeiro clique só pergunta, como o apagar mensagem do chat.
fn confirmed<'a>(
    m: &Main,
    (label, question, yes): (&'a str, &str, &'a str),
    msg: Msg,
    style: fn(&Theme, button::Status) -> button::Style,
) -> Element<'a, Msg> {
    if !m.confirm {
        return action(label, Msg::Confirm(true), style);
    }
    let call = if m.call.is_some() {
        " Você sai da call."
    } else {
        ""
    };
    row![
        text(format!("{question}{call}")).size(14).color(fg2()),
        action(yes, msg, style),
        action("Cancelar", Msg::Confirm(false), theme::ghost),
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .into()
}

fn server_panel(m: &Main) -> Element<'_, Msg> {
    column![
        title("Servidor"),
        labeled("Endereço", text(&m.server).size(15).color(fg())),
        confirmed(
            m,
            ("Trocar servidor", "Trocar de servidor?", "Trocar"),
            Msg::ChangeServer,
            theme::outline
        ),
    ]
    .spacing(16)
    .into()
}

fn account_panel(m: &Main) -> Element<'_, Msg> {
    let name = m.user.username.as_str();
    let identity = column![text(name).size(16).font(theme::SEMIBOLD)].push(
        m.user
            .is_admin
            .then(|| text("Administrador").size(13).color(fg2())),
    );
    let vault_warning = (!m.vault_ok).then(|| {
        text("O cofre do sistema não está disponível. Você vai precisar entrar de novo ao reabrir.")
            .size(13)
            .color(idle())
    });
    Column::new()
        .push(title("Conta"))
        .push(
            row![avatar::view(name, m.avatar(name), 48.0), identity]
                .spacing(12)
                .align_y(Alignment::Center),
        )
        .push(vault_warning)
        .push(confirmed(
            m,
            ("Sair", "Sair da conta?", "Sair"),
            Msg::Logout,
            theme::danger,
        ))
        .spacing(16)
        .into()
}

/// Opções de um dispositivo: "Padrão do sistema" e depois a lista do sistema. Com `test`,
/// um botão "Testar" do lado.
fn device_field<'a>(
    label: &'a str,
    names: &[String],
    selected: &Option<String>,
    msg: fn(Option<String>) -> Msg,
    test: Option<Msg>,
) -> Element<'a, Msg> {
    let options: Vec<String> = [PADRAO.to_owned()]
        .into_iter()
        .chain(names.iter().cloned())
        .collect();
    let current = selected.clone().unwrap_or_else(|| PADRAO.to_owned());
    let list = pick_list(options, Some(current), move |name| {
        msg((name != PADRAO).then_some(name))
    })
    .width(Length::Fill)
    .padding([9, 12])
    .text_size(14.4)
    .style(theme::pick)
    .menu_style(theme::pick_menu);
    let test = test.map(|msg| action("Testar", msg, theme::outline));
    labeled(
        label,
        row![list].push(test).spacing(8).align_y(Alignment::Center),
    )
}

/// Slider de volume com o valor em % e o "Padrão" embaixo.
fn volume_field<'a>(
    label: &'a str,
    help: Option<&'a str>,
    value: u8,
    msg: fn(u8) -> Msg,
    control: Control,
) -> Element<'a, Msg> {
    labeled(
        label,
        column![
            slider(0..=100u8, value, msg)
                .on_release(Msg::VolumeDone)
                .width(Length::Fill),
            value_line(
                help,
                format!("{}%", percent(value)),
                value == VOLUME_PADRAO,
                control,
            ),
        ]
        .spacing(2),
    )
}

/// Volume em %, pela curva do motor. Trunca: a posição padrão dá 100,8% e mostra 100%.
fn percent(slider: u8) -> u32 {
    (audio::gain(slider) * 100.0 + 0.001) as u32
}

/// Valor de um slider e o botão que volta ele ao padrão, parado quando já está nele.
fn value_line<'a>(
    help: Option<&'a str>,
    value: String,
    at_default: bool,
    control: Control,
) -> Element<'a, Msg> {
    reset_line(help, value, (!at_default).then_some(Msg::Restore(control)))
}

/// O [`value_line`] com a mensagem do "Padrão" à mão; `None` deixa o botão parado.
pub(super) fn reset_line<'a>(
    help: Option<&'a str>,
    value: String,
    reset: Option<Msg>,
) -> Element<'a, Msg> {
    let reset = button(text("Padrão").size(12.5))
        .padding([2, 8])
        .style(theme::ghost)
        .on_press_maybe(reset);
    Row::new()
        .push(help.map(|h| text(h).size(13).color(fg2())))
        .push(space::horizontal())
        .push(text(value).size(13).font(theme::MEDIUM))
        .push(reset)
        .spacing(6)
        .align_y(Alignment::Center)
        .into()
}

#[derive(Clone, Copy, PartialEq)]
struct Noise(NoiseLevel);

impl std::fmt::Display for Noise {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.0 {
            NoiseLevel::Off => "Desligada",
            NoiseLevel::Apm => "Navegador",
            NoiseLevel::Rnnoise => "RNNoise",
            NoiseLevel::Gtcrn => "GTCRN",
        })
    }
}

/// Câmera e fundo. Sem prévia aqui: a câmera só acende na call, quando a pessoa liga.
fn camera_panel<'a>(m: &'a Main, config: &'a Config) -> Element<'a, Msg> {
    let names = m.camera_devices.clone().unwrap_or_default();
    let background = row(crate::camera::Background::ALL.map(|b| {
        let style = if config.camera_background == b {
            theme::primary
        } else {
            theme::outline
        };
        action(b.label(), Msg::CameraBackground(b), style)
    }))
    .spacing(8);
    column![
        title("Câmera"),
        device_field("Câmera", &names, &config.camera, Msg::CameraDevice, None),
        labeled("Fundo", background),
        text("Liga na call, pelo botão da barra ou com Ctrl+Shift+V. O fundo troca com a câmera ligada.")
            .size(13)
            .color(fg2()),
    ]
    .spacing(14)
    .into()
}

fn voice_panel<'a>(m: &'a Main, config: &'a Config) -> Element<'a, Msg> {
    let devices = m.devices.clone().unwrap_or_default();
    let noise = pick_list(
        [
            NoiseLevel::Off,
            NoiseLevel::Apm,
            NoiseLevel::Rnnoise,
            NoiseLevel::Gtcrn,
        ]
        .map(Noise),
        Some(Noise(config.noise)),
        |n| Msg::Noise(n.0),
    )
    .width(Length::Fill)
    .padding([9, 12])
    .text_size(14.4)
    .style(theme::pick)
    .menu_style(theme::pick_menu);
    column![
        title("Voz"),
        device_field(
            "Microfone",
            &devices.inputs,
            &config.input,
            Msg::Input,
            None
        ),
        device_field(
            "Saída de áudio",
            &devices.outputs,
            &config.output,
            Msg::Output,
            Some(Msg::TestOutput),
        ),
        labeled("Redução de ruído", noise),
        sensitivity(m, config),
        mic_gain(config),
    ]
    .push(monitor(m))
    .push(volume_field(
        "Volume geral",
        None,
        config.master_volume,
        Msg::Master,
        Control::Master,
    ))
    .push(volume_field(
        "Soundboard",
        Some("Todos os sons, os seus e os dos outros."),
        config.soundboard_volume,
        Msg::SoundboardVolume,
        Control::Soundboard,
    ))
    .push(volume_field(
        "Minha soundboard",
        Some("Só no seu fone: pros outros não muda."),
        config.own_soundboard_volume,
        Msg::OwnSoundboardVolume,
        Control::OwnSoundboard,
    ))
    .spacing(14)
    .into()
}

/// "Ouvir minha voz", na aba Voz e no modificador de voz. Só sem call: o motor de teste é
/// quem leva o mic pra saída.
pub(super) fn monitor(m: &Main) -> Option<Element<'_, Msg>> {
    (m.call.is_none() && !matches!(m.probe, Probe::Failed)).then(|| {
        column![
            toggler(m.monitor)
                .label("Ouvir minha voz")
                .on_toggle(Msg::Monitor)
                .size(20)
                .text_size(14.4),
            text("Use fone pra não dar microfonia. Sua voz volta meio segundo depois.")
                .size(13)
                .color(fg2()),
        ]
        .spacing(8)
        .into()
    })
}

/// Altura da faixa do medidor com o slider do limiar por cima.
const FAIXA: f32 = 22.0;
const BARRA: f32 = 8.0;
/// Resolução das fatias do medidor.
const FATIAS: f32 = 1000.0;

/// Posição de um nível na faixa, de 0 a 1.
fn fraction(db: f32) -> f32 {
    ((db - MANUAL_MIN_DB) / (MANUAL_MAX_DB - MANUAL_MIN_DB)).clamp(0.0, 1.0)
}

/// Barra horizontal: cada trecho em sua cor, o resto no trilho. `parts` em frações da faixa.
fn meter_bar<'a>(parts: &[(Color, f32)]) -> Element<'a, Msg> {
    let mut bar = Row::new();
    let (mut used, mut total) = (0, 0.0);
    for &(color, share) in parts {
        total += share;
        let end = (total * FATIAS).round() as u16;
        let width = end.saturating_sub(used);
        used += width;
        if width > 0 {
            bar = bar.push(
                container(space())
                    .width(Length::FillPortion(width))
                    .height(Length::Fill)
                    .style(theme::fill(color)),
            );
        }
    }
    let rest = FATIAS as u16 - used;
    if rest > 0 {
        bar = bar.push(space().width(Length::FillPortion(rest)));
    }
    // A folga dos lados alinha a barra com o centro do marcador nas pontas.
    container(
        container(bar)
            .width(Length::Fill)
            .height(BARRA)
            .style(theme::meter_track),
    )
    .padding([(FAIXA - BARRA) / 2.0, f32::from(theme::MARKER) / 2.0])
    .into()
}

fn sensitivity<'a>(m: &'a Main, config: &'a Config) -> Element<'a, Msg> {
    let auto = config.sensitivity == Sensitivity::Auto;
    let toggle = toggler(auto)
        .label("Determinar automaticamente")
        .on_toggle(Msg::AutoSensitivity)
        .size(20)
        .text_size(14.4);
    let failed = m.call.is_none() && matches!(m.probe, Probe::Failed);
    let body: Element<'a, Msg> = if failed {
        text("Não foi possível abrir o microfone.")
            .size(13)
            .color(red())
            .into()
    } else {
        let level = fraction(m.level);
        match config.sensitivity {
            Sensitivity::Auto => {
                let color = if m.open { green() } else { fg3() };
                column![
                    meter_bar(&[(color, level)]),
                    text("O Concord detecta quando você está falando.")
                        .size(13)
                        .color(fg2()),
                ]
                .spacing(2)
                .into()
            }
            Sensitivity::Manual(db) => {
                let limit = fraction(db);
                let bar = meter_bar(&[
                    (idle(), level.min(limit)),
                    (green(), (level - limit).max(0.0)),
                ]);
                let marker = slider(MANUAL_MIN_DB..=MANUAL_MAX_DB, db, Msg::Threshold)
                    .step(1.0f32)
                    .on_release(Msg::VolumeDone)
                    .height(FAIXA)
                    .style(theme::threshold);
                column![
                    stack![bar, marker],
                    value_line(
                        Some("O microfone abre quando o nível passa da marca."),
                        format!("{db:.0} dB"),
                        db == MANUAL_DEFAULT_DB,
                        Control::Threshold,
                    ),
                ]
                .spacing(2)
                .into()
            }
        }
    };
    labeled("Sensibilidade de entrada", column![toggle, body].spacing(8))
}

/// Fica embaixo da sensibilidade: o medidor dela já mostra o nível com o ganho.
fn mic_gain(config: &Config) -> Element<'_, Msg> {
    let toggle = toggler(config.mic_gain == MicGain::Auto)
        .label("Ajustar automaticamente")
        .on_toggle(Msg::AutoGain)
        .size(20)
        .text_size(14.4);
    let body: Element<'_, Msg> = match config.mic_gain {
        MicGain::Auto => text("O Concord nivela sua voz sozinho.")
            .size(13)
            .color(fg2())
            .into(),
        MicGain::Manual(db) => column![
            slider(GAIN_MIN_DB..=GAIN_MAX_DB, db, Msg::Gain)
                .step(1.0f32)
                .on_release(Msg::VolumeDone)
                .width(Length::Fill),
            value_line(
                Some("A barra da sensibilidade já mostra o efeito."),
                format!("{db:+.0} dB"),
                db == GAIN_DEFAULT_DB,
                Control::Gain,
            ),
        ]
        .spacing(2)
        .into(),
    };
    labeled("Ganho de entrada", column![toggle, body].spacing(8))
}

fn notifications_panel(config: &Config) -> Element<'_, Msg> {
    let option = |label, on, msg: fn(bool) -> Msg, help| {
        column![
            toggler(on)
                .label(label)
                .on_toggle(msg)
                .size(20)
                .text_size(14.4),
            text(help).size(13).color(fg2()),
        ]
        .spacing(8)
    };
    column![
        title("Notificações"),
        option(
            "Mostrar notificações",
            config.notifications,
            Msg::Notifications,
            "Avisa quando alguém te chama pra call ou te marca com @, com a janela fechada também.",
        ),
        option(
            "Iniciar com o computador",
            config.autostart,
            Msg::Autostart,
            "Abre em segundo plano quando você entra no sistema, pra receber os avisos.",
        ),
    ]
    .spacing(16)
    .into()
}

/// Opção de uma lista da aba Aparência: o texto que aparece e o valor que ela guarda.
#[derive(Clone, Copy, PartialEq)]
struct Choice<T>(T, &'static str);

impl<T> std::fmt::Display for Choice<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.1)
    }
}

fn appearance_panel(config: &Config) -> Element<'_, Msg> {
    fn list<'a, T: Copy + PartialEq + 'a>(
        options: [Choice<T>; 2],
        current: T,
        msg: fn(T) -> Msg,
    ) -> Element<'a, Msg> {
        let selected = options.iter().copied().find(|c| c.0 == current);
        pick_list(options, selected, move |c| msg(c.0))
            .width(Length::Fill)
            .padding([9, 12])
            .text_size(14.4)
            .style(theme::pick)
            .menu_style(theme::pick_menu)
            .into()
    }
    column![
        title("Aparência"),
        labeled(
            "Tema",
            list(
                [
                    Choice(ThemeMode::Dark, "Escuro"),
                    Choice(ThemeMode::Light, "Claro")
                ],
                config.theme,
                Msg::SetTheme
            )
        ),
        labeled(
            "Borda de quem está falando",
            list(
                [
                    Choice(RingStyle::Continuous, "Contínua"),
                    Choice(RingStyle::Cut, "Recortada")
                ],
                config.ring,
                Msg::SetRing
            )
        ),
        labeled(
            "Fundo dos tiles sem câmera",
            list(
                [
                    Choice(TileBg::Flat, "Cor chapada"),
                    Choice(TileBg::Gradient, "Degradê")
                ],
                config.tile_bg,
                Msg::SetTileBg
            )
        ),
        text("O degradê escurece o topo do tile.")
            .size(13)
            .color(fg2()),
    ]
    .spacing(14)
    .into()
}

/// O que ainda está em teste. Cada interruptor vem desligado; ligado, as opções da função
/// aparecem embaixo dele.
fn experimental_panel<'a>(m: &'a Main, config: &'a Config) -> Element<'a, Msg> {
    let option = |label, on, msg: fn(bool) -> Msg, help| {
        column![
            toggler(on)
                .label(label)
                .on_toggle(msg)
                .size(20)
                .text_size(14.4),
            text(help).size(13).color(fg2()),
        ]
        .spacing(8)
    };
    column![
        title("Experimental"),
        text("Funções em teste. Podem falhar, por isso vêm desligadas.")
            .size(13)
            .color(fg2()),
        option(
            "Modificador de voz",
            config.voice_fx_on,
            Msg::SetVoiceFx,
            "Muda o tom e põe efeitos na voz que os outros ouvem.",
        )
        .push(super::voice_fx::panel(m, config)),
        option(
            "Overlay",
            config.overlay_on,
            Msg::SetOverlay,
            "Mostra por cima do jogo quem está na call e a transmissão que você assiste.",
        ),
    ]
    .spacing(16)
    .into()
}

fn about_panel(m: &Main) -> Element<'_, Msg> {
    let status = m.check.as_ref().map(|check| {
        let (line, color) = match check {
            Check::Searching | Check::Busy => ("Procurando…".to_owned(), fg2()),
            Check::Latest => ("Esta já é a versão mais nova.".to_owned(), fg2()),
            Check::Downloading(v) => (format!("Baixando a versão {v}…"), fg2()),
            Check::Ready(v) => (
                format!("Versão {v} pronta. Clique na seta verde pra reiniciar."),
                green(),
            ),
            Check::Failed(e) => (e.clone(), red()),
        };
        text(line).size(13).color(color)
    });
    let search = (!m.checking()).then_some(Msg::CheckUpdate);
    column![
        title("Sobre"),
        text(concat!("Concord ", env!("CARGO_PKG_VERSION"))).size(15),
        text("Cliente desktop nativo, em Rust.")
            .size(14)
            .color(fg2()),
        column![action("Procurar atualização", search, theme::outline)]
            .push(status)
            .spacing(8),
    ]
    .spacing(12)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_geral_em_porcentagem_pela_curva() {
        assert_eq!(percent(VOLUME_PADRAO), 100);
        assert_eq!(
            [0, 30, 50, 100].map(percent),
            [0, 18, 50, 200],
            "2·x², sem perder 1% no arredondamento"
        );
    }
}
