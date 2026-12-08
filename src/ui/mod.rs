//! Telas e estado do app. A rede roda em `Task`; o resto é síncrono.
mod admin;
mod avatar;
mod board;
mod chat;
mod drawn;
mod members;
mod people;
mod profile;
mod screens;
mod sidebar;
mod sounds;
mod stage;
mod talk;
pub mod theme;
mod voice;
mod voice_fx;

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use iced::keyboard::{self, Key, key::Named};
use iced::widget::{image, mouse_area, operation, row, stack};
use iced::{Color, Element, Event, Subscription, Task, Theme, event, mouse, time, window};
use voice::{ActiveCall, Boot, Probe};

use crate::api::{
    self, AddressError, Channel, ChannelKind, Client, Error, Member, NotifyEvent, Presence, Secret,
    User,
};
use crate::audio::{
    self, Devices, Effect, Engine, GAIN_DEFAULT_DB, MANUAL_DEFAULT_DB, MANUAL_MIN_DB, Meter,
    NoiseLevel, VoiceFx,
};
use crate::call::{self, Call, End};
use crate::config::{
    Config, RingStyle, SIDEBAR_MAX, SIDEBAR_MIN, ThemeMode, TileBg, VOLUME_PADRAO,
};
use crate::health::{self, Beat};
use crate::session;
use crate::share::{Quality, Source, Thumb};
use crate::sse::Live;
use crate::tray::TrayEvent;
use crate::update::Check;

const POLL: Duration = Duration::from_secs(4);
/// De quanto em quanto tempo confere se saiu versão nova, com o app aberto.
const CONFERE_UPDATE: Duration = Duration::from_secs(15 * 60);
/// Tempo na tela principal pra versão aberta contar como boa (`update::healthy`). A
/// primeira conferência de atualização espera isso, pra não trocar a versão ainda em teste.
const DE_PE: Duration = Duration::from_secs(10);
/// Falhas seguidas de presença até o rodapé trocar "Online" por "Sem conexão".
const FALHAS_ATE_AVISAR: u8 = 3;

/// Tempo que a saída espera o `Ended` antes de fechar a janela mesmo assim.
const ESPERA_AO_FECHAR: Duration = Duration::from_secs(2);
/// Na tela de sem conexão, de quanto em quanto tempo tenta de novo sozinho: o autostart
/// pode abrir antes de a rede subir.
const TENTA_DE_NOVO: Duration = Duration::from_secs(30);
/// Quanto o "Conectando…" espera antes de oferecer o Cancelar.
const SEM_RESPOSTA: Duration = Duration::from_secs(5);
/// Relógio do anel de fala: o hold é de 400 ms, então 100 ms apaga sem atraso visível.
const QUADRO: Duration = Duration::from_millis(100);
/// Relógio do medidor de entrada: uns 30 quadros por segundo.
const MEDIDOR: Duration = Duration::from_millis(33);
/// Relógio da transmissão assistida: 60 por segundo, pra não atrasar a de 30 fps.
const TELA: Duration = Duration::from_millis(16);
/// Relógio da prévia da própria transmissão, no ritmo em que ela é gerada.
const PREVIA: Duration = Duration::from_millis(200);
/// Relógio das câmeras: 30 por segundo, o ritmo de uma câmera.
const CAMERA: Duration = Duration::from_millis(33);
/// Com o "Não incomodar" ligado, de quanto em quanto tempo confere se a hora passou, pra o
/// menu da bandeja voltar. Pelo relógio de parede: suspender o PC conta.
const CONFERE_SILENCIO: Duration = Duration::from_secs(20);

// Quantas vezes `persist` rodou nesta thread de teste, e os sons que `chime` tocaria.
#[cfg(test)]
thread_local! {
    static SAVES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static CHIMES: std::cell::RefCell<Vec<Effect>> = const { std::cell::RefCell::new(Vec::new()) };
}

const ID_SERVIDOR: &str = "campo-servidor";
const ID_USUARIO: &str = "campo-usuario";
const ID_SENHA: &str = "campo-senha";

pub struct App {
    config: Config,
    screen: Screen,
    /// Minimizada a janela fica 0x0 e o iced para de desenhar. Quadro que sobe pra GPU só é
    /// solto no fim de um desenho, então nada sobe enquanto ela está minimizada.
    minimized: bool,
    /// Janela "o que tem de novo", decidida ao abrir: ver [`crate::update::news_pending`].
    news: bool,
    /// Aba "Em teste" da janela de novidades.
    news_testing: bool,
    /// A janela, se está aberta. Fechada, o processo segue em segundo plano.
    window: Option<window::Id>,
}

/// O que fazer quando a lista de canais chegar, ou já, com a janela aberta: o clique numa
/// notificação, ou a call de antes de reiniciar pra atualizar (`--rejoin`).
#[derive(Clone, Debug, PartialEq)]
pub enum Pending {
    /// Entra na call do canal, pelo slug.
    Join(String),
    /// Abre o chat do canal de texto, pelo id.
    Chat(i64),
}

/// O que espera a call terminar pra acontecer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Closing {
    /// Fechar a janela, e o processo segue.
    Window(window::Id),
    /// Sair do app.
    Quit,
}

enum Screen {
    Connecting,
    /// Conectando há mais de [`SEM_RESPOSTA`]: a tela ganha o Cancelar.
    Stuck,
    Server(ServerForm),
    Login(LoginForm),
    Offline(Offline),
    Main(Box<Main>),
}

/// Sem conexão: o endereço e a contagem pra tentar de novo sozinho.
struct Offline {
    server: String,
    wait: Wait,
}

impl Offline {
    fn new(server: String) -> Self {
        let wait = Wait::new(TENTA_DE_NOVO.as_secs(), Instant::now());
        Self { server, wait }
    }
}

struct ServerForm {
    input: String,
    error: Option<String>,
    busy: bool,
}

struct LoginForm {
    server: String,
    username: String,
    password: Secret,
    /// Olho do campo: mostra a senha em vez dos pontos.
    show: bool,
    error: Option<String>,
    busy: bool,
    /// Bloqueio por tentativas demais: o Entrar volta quando a contagem zera.
    wait: Option<Wait>,
}

/// Contagem regressiva: até quando, e quantos segundos faltam pra mostrar na tela.
#[derive(Clone, Copy, Debug)]
struct Wait {
    until: Instant,
    left: u64,
}

impl Wait {
    fn new(secs: u64, now: Instant) -> Self {
        Self {
            until: now + Duration::from_secs(secs),
            left: secs,
        }
    }

    /// Atualiza o que falta, arredondando pra cima: nunca mostra 0 antes do fim. `true`
    /// quando acabou.
    fn tick(&mut self, now: Instant) -> bool {
        let rest = self.until.saturating_duration_since(now);
        self.left = rest.as_secs() + u64::from(rest.subsec_nanos() > 0);
        rest.is_zero()
    }
}

struct Main {
    server: String,
    client: Client,
    user: User,
    channels: Vec<Channel>,
    presence: Presence,
    /// Espelho de `Config::members_open`: as fotos só descem com a lista aberta.
    members_open: bool,
    polling: bool,
    failures: u8,
    /// Username -> caminho do avatar.
    avatar_paths: HashMap<String, String>,
    /// Caminho -> imagem. O caminho muda quando a foto muda, então nunca envelhece.
    // ponytail: cache só na memória, baixa de novo a cada abertura; disco se pesar.
    avatars: HashMap<String, (image::Handle, Color)>,
    requested: HashSet<String>,
    settings: Option<Tab>,
    resizing: bool,
    vault_ok: bool,
    call: Option<ActiveCall>,
    next_call: u64,
    /// Aviso curto na home: motivo de a call ter acabado ou de não ter aberto.
    notice: Option<String>,
    /// Canal (slug) que o aviso oferece tentar de novo, quando a call desistiu de reconectar.
    notice_retry: Option<String>,
    /// Lista do sistema, lida ao abrir a aba Voz.
    devices: Option<Devices>,
    /// Câmeras do sistema, lidas ao abrir a aba Câmera.
    camera_devices: Option<Vec<String>>,
    /// Motor de teste da aba Voz; só existe sem call.
    probe: Probe,
    next_probe: u64,
    /// "Ouvir minha voz" ligado: vale pro motor de teste e cai junto com ele.
    monitor: bool,
    /// Sair ou Trocar servidor das configurações clicado uma vez, esperando a confirmação.
    confirm: bool,
    /// Última leitura do mic, em dBFS, e se o limitador está aberto.
    level: f32,
    open: bool,
    /// Janela que pediu pra fechar, ou saída do app, esperando a call terminar.
    closing: Option<Closing>,
    /// Modo em que a janela está de verdade: segue a tela cheia da transmissão assistida.
    full_window: bool,
    /// Versão nova já baixada e instalada, que vale na próxima abertura.
    update: Option<String>,
    /// Última conferência de atualização, pra linha do Sobre.
    check: Option<Check>,
    /// Canal de texto aberto no lugar do palco.
    chat: Option<chat::Chat>,
    /// Ver [`Pending`].
    pending: Option<Pending>,
    /// A janela está com o foco: `@` no chat aberto nela não vira notificação.
    focused: bool,
    /// A bandeja está na tela. Ela só existe logado, que é quando o segundo plano serve pra
    /// algo; sem ela não tem de onde reabrir, e o X sai do app.
    tray: bool,
    /// Chegou `@` com a janela sem foco: ponto no ícone da bandeja até a janela ganhar foco.
    unseen: bool,
    /// "Não incomodar" da bandeja: até essa hora não sai notificação nem som dela.
    quiet: Option<chrono::DateTime<chrono::Local>>,
    /// Quem tem conta no servidor, pra chamar pra call e pro `@` do chat.
    members: Vec<Member>,
    /// Menu aberto na linha de um membro da lista da direita.
    member_menu: Option<members::Menu>,
    /// Usernames online, do polling de presença. Quem está em voz conta de qualquer jeito.
    online: HashSet<String>,
    /// Canal de texto -> menções ainda não vistas, na pílula da sidebar. Só na memória.
    mentions: HashMap<i64, u32>,
    /// Aba Soundboard das configurações.
    library: board::Library,
    /// Aba Perfil das configurações.
    profile: profile::Profile,
    /// Aba Admin das configurações.
    admin: admin::State,
}

/// Slider da aba Voz com botão "Padrão".
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Control {
    Master,
    Soundboard,
    OwnSoundboard,
    Threshold,
    Gain,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tab {
    Server,
    Account,
    Voice,
    Notifications,
    Appearance,
    Soundboard,
    About,
    Profile,
    /// Só pra admin.
    Admin,
    Camera,
    /// Modificador de voz e overlay, desligados até serem testados.
    Experimental,
}

#[derive(Clone, Debug)]
pub enum Msg {
    Connected {
        server: String,
        cookie: Option<Secret>,
        result: Result<User, Error>,
    },
    ServerInput(String),
    ServerSubmit,
    Retry,
    ChangeServer,
    Username(String),
    Password(Secret),
    /// Olho do campo de senha.
    ShowPassword,
    /// Relógio de 1 s das contagens regressivas das telas de entrada.
    Clock(Instant),
    /// O "Conectando…" passou de [`SEM_RESPOSTA`].
    Stuck,
    /// "Cancelar" do "Conectando…": volta pro formulário do servidor.
    CancelConnect,
    /// X do aviso da home.
    DismissNotice,
    LoginSubmit,
    LoginDone(Result<(Secret, User), Error>),
    VaultSaved(bool),
    Channels(Result<Vec<Channel>, Error>),
    Members(Result<Vec<Member>, Error>),
    Tick,
    PollIf(Option<bool>),
    Presence(Result<(Presence, Vec<String>), Error>),
    Avatar(String, Option<(image::Handle, Color)>),
    ToggleMic,
    ToggleDeafen,
    JoinChannel(String),
    EngineStarted(u64, Result<Boot, String>),
    CallEvent(u64, call::Event),
    /// Relógio do anel de fala.
    Frame(Instant),
    /// Relógio de 1 s do tempo de call na sidebar: só pede um desenho novo.
    CallClock,
    Leave,
    OpenVolume(String),
    CloseVolume,
    Volume(String, u8),
    /// Botão de mudo de uma pessoa: zera ou volta no volume de antes.
    MutePerson(String),
    Master(u8),
    SoundboardVolume(u8),
    OwnSoundboardVolume(u8),
    /// Solta um slider: grava na config.
    VolumeDone,
    /// Botão de tela da barra.
    ShareButton,
    ShareQuality(Quality),
    /// Interruptor "Transmitir áudio".
    ShareAudio(bool),
    ShareStart,
    /// "Escolher outra" no painel com fonte lembrada: o seletor de sempre.
    ShareOther,
    ShareStop,
    /// "Trocar" no tile da própria transmissão: outra tela sem parar.
    ShareSwap,
    /// Telas e janelas lidas pro seletor do Windows, com a miniatura.
    ShareSources(Vec<(Source, Option<Thumb>)>),
    ShareSource(Source),
    /// Aba do seletor: `true` em Aplicativos.
    ShareTab(bool),
    /// Assiste a transmissão de alguém, pela identity; `None` volta pro palco.
    Watch(Option<String>),
    /// Relógio da transmissão assistida: pega o quadro mais novo.
    ScreenTick,
    /// Quadro da transmissão já na GPU.
    ScreenReady(Option<image::Allocation>),
    /// Relógio da prévia própria e a prévia já na GPU.
    PreviewTick,
    PreviewReady(Option<image::Allocation>),
    /// Relógio das câmeras e o quadro de uma, pela identity, já na GPU.
    CameraTick,
    CameraReady(String, Option<image::Allocation>),
    /// A janela ganhou ou perdeu o foco.
    Focus(bool),
    /// A janela mudou de tamanho: `true` quando foi a 0x0, minimizada.
    Minimized(bool),
    /// Põe a transmissão assistida em tela cheia, pelo menu do botão direito.
    Fullscreen,
    /// Clique na transmissão assistida: alterna entre o tile e grande com as pessoas do lado.
    FocusScreen,
    /// Fim da espera de um clique solto na transmissão grande.
    ScreenUnfocus(u64),
    /// Mouse perto ou longe do pé do palco: mostra ou esconde a barra.
    BarNear(bool),
    /// Mouse no palco: onde está e se está perto do pé.
    StageMouse(iced::Point, bool),
    /// Andamento e fim da conferência de atualização.
    Updated(Check),
    /// Clique no ícone de atualização: abre a versão nova agora.
    RestartForUpdate,
    /// Hora de conferir de novo se saiu versão nova, ou o botão do Sobre.
    CheckUpdate,
    /// A versão aberta ficou de pé na tela principal.
    Healthy,
    /// Seta do botão de transmitir: abre e fecha o menu.
    ShareMenu,
    /// Liga ou desliga o áudio da transmissão no ar.
    ShareSound,
    Input(Option<String>),
    Output(Option<String>),
    Noise(NoiseLevel),
    /// Interruptor "Determinar automaticamente".
    AutoSensitivity(bool),
    /// Marcador do limiar manual, em dBFS.
    Threshold(f32),
    /// Interruptor do ganho de entrada automático.
    AutoGain(bool),
    /// Ganho de entrada manual, em dB.
    Gain(f32),
    /// Relógio do medidor de entrada.
    MeterTick,
    /// "Testar" da saída: toca o som de entrada nela.
    TestOutput,
    /// Interruptor "Ouvir minha voz".
    Monitor(bool),
    /// Volta um slider da aba Voz ao padrão e grava.
    Restore(Control),
    /// Primeiro clique no Sair ou no Trocar servidor das configurações; `false` cancela.
    Confirm(bool),
    ProbeStarted(u64, Result<Boot, String>),
    Devices(Devices),
    CloseRequested(window::Id),
    /// Passou a espera pelo `Ended`: fecha mesmo assim.
    CloseNow(Closing),
    /// A janela fechou, por qualquer caminho.
    WindowClosed(window::Id),
    /// Outra abertura do Concord: mostra a janela, ou abre se não tem.
    Show,
    /// Sai do app: deixa a call e encerra o processo.
    Quit,
    DragStart,
    ToggleMembers,
    DragMove(f32),
    DragEnd,
    OpenSettings(Tab),
    CloseSettings,
    /// OK da janela de novidades.
    CloseNews,
    Logout,
    FocusNext,
    FocusPrevious,
    Escape,
    /// Tecla F: alterna a tela cheia da transmissão assistida.
    ToggleFullscreen,
    /// Canal de texto, pelo id: respostas de outro canal caem fora.
    Chat(i64, chat::Msg),
    /// Arquivo solto na janela: anexa, se o chat está aberto.
    FileDropped(std::path::PathBuf),
    /// Tempo real das notificações: chamado pra call e `@`.
    Notified(Live<NotifyEvent>),
    /// A notificação fechou, e `true` se foi com clique: aí faz o que ela pedia.
    NotifyClosed(Pending, bool),
    Tray(TrayEvent),
    /// Relógio do "Não incomodar": desliga quando a hora passa.
    QuietTick,
    /// Aba Aparência: tema, anel de quem fala e fundo do tile.
    SetTheme(ThemeMode),
    SetRing(RingStyle),
    SetTileBg(TileBg),
    /// Configurações › Experimental: liga o modificador de voz.
    SetVoiceFx(bool),
    /// Sliders ou preset do modificador. `true` grava na hora; arrastando, grava só ao
    /// soltar (`VolumeDone`).
    VoiceFx(VoiceFx, bool),
    /// Aba da janela de novidades: `true` mostra o que está em teste.
    NewsTesting(bool),
    /// Interruptor "Mostrar notificações".
    Notifications(bool),
    /// Interruptor "Iniciar com o computador".
    Autostart(bool),
    // Chamar pessoas pra call.
    People(people::Msg),
    /// Menu de uma pessoa na lista de membros.
    Member(members::Msg),
    /// Painel e sons da soundboard.
    Soundboard(board::Msg),
    /// Aba Soundboard das configurações: subir e apagar.
    SoundLibrary(board::Lib),
    /// Ctrl+Shift+F ou o botão: liga e desliga o modo foco.
    ToggleFoco,
    /// Marca ou desmarca quem segue audível no modo foco.
    FocoOuve(String),
    /// Tecla T ou o botão: entra no modo teatro e sai dele.
    ToggleTheater,
    /// Fechar do cartaz de "a transmissão terminou".
    CloseEnded,
    /// Aba Perfil das configurações: foto e senha.
    Profile(profile::Msg),
    /// Chat da call.
    Talk(talk::Msg),
    /// Aba Admin das configurações: usuários, canais e webhook.
    Admin(admin::Msg),
    /// Liga ou desliga a própria câmera (botão da barra e Ctrl+Shift+V).
    ToggleCamera,
    CameraDevice(Option<String>),
    CameraBackground(crate::camera::Background),
    /// Câmeras do sistema, lidas ao abrir a aba Câmera.
    CameraDevices(Vec<String>),
}

/// O que a pessoa fez, pro log: cliques e escolhas, nunca texto digitado nem título de
/// janela. Slider entra pela config, gravada ao soltar.
fn action(msg: &Msg) -> Option<String> {
    let on = |b: bool, yes: &str, no: &str| if b { yes } else { no }.to_owned();
    let device = |d: &Option<String>| d.as_deref().unwrap_or("padrão").to_owned();
    Some(match msg {
        Msg::ServerSubmit => "conectou num servidor".into(),
        Msg::LoginSubmit => "entrou com usuário e senha".into(),
        Msg::Logout => "saiu da conta".into(),
        Msg::ToggleMic => "clicou no mic".into(),
        Msg::ToggleDeafen => "clicou em ensurdecer".into(),
        Msg::ToggleCamera => "clicou na câmera".into(),
        Msg::CameraDevice(d) => format!("escolheu a câmera {}", device(d)),
        Msg::CameraBackground(b) => format!("escolheu o fundo {b}"),
        Msg::JoinChannel(slug) => format!("entrou na call {slug}"),
        Msg::Leave => "saiu da call".into(),
        Msg::OpenVolume(name) => format!("abriu o volume de {name}"),
        Msg::MutePerson(name) => format!("mudo/desmudo de {name}"),
        Msg::ShareButton => "clicou em transmitir".into(),
        Msg::ShareQuality(q) => format!("escolheu a qualidade {q:?}"),
        Msg::ShareAudio(b) => on(
            *b,
            "ligou o áudio da transmissão",
            "desligou o áudio da transmissão",
        ),
        Msg::ShareStart => "começou a transmitir".into(),
        Msg::ShareOther => "clicou em Escolher outra".into(),
        Msg::ShareStop => "parou de transmitir".into(),
        Msg::ShareSwap => "trocou o que transmite".into(),
        Msg::ShareSource(s) => on(s.window, "escolheu uma janela", "escolheu uma tela"),
        Msg::ShareSound => "clicou no áudio da transmissão no ar".into(),
        Msg::Watch(Some(who)) => format!("clicou em Assistir {who}"),
        Msg::Watch(None) => "parou de assistir".into(),
        Msg::Fullscreen => "pôs a transmissão em tela cheia".into(),
        Msg::ToggleFullscreen => "apertou F".into(),
        Msg::ToggleFoco => "ligou/desligou o modo foco".into(),
        Msg::FocoOuve(name) => format!("marcou/desmarcou {name} no modo foco"),
        Msg::ToggleTheater => "alternou o modo teatro".into(),
        Msg::CloseEnded => "fechou o aviso de transmissão encerrada".into(),
        Msg::FocusScreen => "clicou na transmissão".into(),
        Msg::ScreenUnfocus(_) => "voltou a transmissão pro tile".into(),
        Msg::Focus(b) => on(*b, "janela ganhou o foco", "janela perdeu o foco"),
        Msg::RestartForUpdate => "clicou pra abrir a versão nova".into(),
        Msg::Input(d) => format!("escolheu a entrada {}", device(d)),
        Msg::Output(d) => format!("escolheu a saída {}", device(d)),
        Msg::Noise(level) => format!("escolheu a redução de ruído {level:?}"),
        Msg::AutoSensitivity(b) => on(
            *b,
            "ligou a sensibilidade automática",
            "desligou a sensibilidade automática",
        ),
        Msg::AutoGain(b) => on(
            *b,
            "ligou o ganho automático",
            "desligou o ganho automático",
        ),
        Msg::TestOutput => "testou a saída".into(),
        Msg::Monitor(b) => on(*b, "ligou ouvir minha voz", "desligou ouvir minha voz"),
        Msg::Restore(c) => format!("voltou {c:?} ao padrão"),
        Msg::OpenSettings(tab) => format!("abriu as configurações em {tab:?}"),
        Msg::CloseSettings => "fechou as configurações".into(),
        Msg::CloseNews => "fechou as novidades da versão".into(),
        Msg::CloseRequested(_) => "fechou a janela".into(),
        Msg::Show => "abriu o Concord de novo".into(),
        Msg::Quit => "saiu do Concord".into(),
        Msg::Chat(channel, chat::Msg::Open) => format!("abriu o chat do canal {channel}"),
        Msg::NotifyClosed(_, true) => "clicou na notificação".into(),
        Msg::Tray(TrayEvent::Open) => "abriu pela bandeja".into(),
        Msg::Tray(TrayEvent::Quit) => "saiu pela bandeja".into(),
        Msg::Tray(TrayEvent::ToggleMic) => "clicou no mic pela bandeja".into(),
        Msg::Tray(TrayEvent::Leave) => "saiu da call pela bandeja".into(),
        Msg::Tray(TrayEvent::Quiet) => "clicou em não incomodar pela bandeja".into(),
        Msg::SetTheme(t) => format!("escolheu o tema {t:?}"),
        Msg::SetRing(r) => format!("escolheu o anel {r:?}"),
        Msg::SetTileBg(b) => format!("escolheu o fundo do tile {b:?}"),
        Msg::Notifications(b) => on(*b, "ligou as notificações", "desligou as notificações"),
        Msg::SetVoiceFx(b) => on(
            *b,
            "ligou o modificador de voz",
            "desligou o modificador de voz",
        ),
        Msg::VoiceFx(fx, true) => format!("mudou o modificador de voz pra {fx:?}"),
        Msg::NewsTesting(b) => on(*b, "abriu as novidades em teste", "abriu as novidades"),
        Msg::Autostart(b) => on(
            *b,
            "ligou iniciar com o computador",
            "desligou iniciar com o computador",
        ),
        Msg::People(msg) => return people::action(msg),
        Msg::Member(msg) => return members::action(msg),
        Msg::Soundboard(msg) => return board::action(msg),
        Msg::SoundLibrary(msg) => return board::library_action(msg),
        Msg::Profile(msg) => return profile::action(msg),
        Msg::Talk(msg) => return talk::action(msg),
        Msg::Admin(msg) => return admin::action(msg),
        _ => return None,
    })
}

/// `iced::exit` que sai mesmo sem janela aberta (ver `update::win::wake_on_exit`).
fn exit() -> Task<Msg> {
    #[cfg(windows)]
    crate::update::win::wake_on_exit();
    iced::exit()
}

/// Telas e janelas pro seletor do Windows. Listar e tirar as miniaturas bloqueia: lê fora
/// da thread da interface.
fn read_sources(call: &mut ActiveCall) -> Task<Msg> {
    call.share_sources = None;
    Task::future(async {
        let sources = tokio::task::spawn_blocking(crate::share::sources).await;
        Msg::ShareSources(sources.unwrap_or_default())
    })
}

/// Confere atualização. Avisa quando começa a baixar e de novo no fim.
fn check_update() -> Task<Msg> {
    Task::run(
        iced::stream::channel(2, async |mut done| {
            let mut early = done.clone();
            let end = crate::update::run(move |version| {
                let _ = early.try_send(Check::Downloading(version));
            })
            .await;
            let _ = done.try_send(end);
        }),
        Msg::Updated,
    )
}

/// Janela do app. Fechar não encerra: a saída espera o `Ended` da call e o processo segue.
pub fn window_settings() -> window::Settings {
    window::Settings {
        size: iced::Size::new(1200.0, 760.0),
        min_size: Some(iced::Size::new(860.0, 560.0)),
        icon: crate::icon::window(),
        #[cfg(target_os = "linux")]
        platform_specific: window::settings::PlatformSpecific {
            application_id: crate::update::APP_ID.into(),
            ..Default::default()
        },
        exit_on_close_request: false,
        ..window::Settings::default()
    }
}

fn command(cmd: crate::instance::Command) -> Msg {
    match cmd {
        crate::instance::Command::Show => Msg::Show,
        crate::instance::Command::Quit => Msg::Quit,
    }
}

/// Chave da assinatura das notificações: servidor, conta e a sessão do cliente.
struct Inbox(Client, String, i64);

impl Hash for Inbox {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (&self.1, self.2, self.0.session_key()).hash(state);
    }
}

fn inbox(Inbox(client, ..): &Inbox) -> impl futures_util::Stream<Item = Live<NotifyEvent>> + use<> {
    crate::notify::live(client.clone())
}

/// Som de abertura: a data local de hoje é outra que a do último.
fn should_greet(last: Option<&str>, today: &str) -> bool {
    last != Some(today)
}

fn connect(server: String) -> Task<Msg> {
    Task::future(async move {
        let cookie = session::load(server.clone()).await;
        let result = Client::new(&server, cookie.clone()).me().await;
        Msg::Connected {
            server,
            cookie,
            result,
        }
    })
}

fn address_error(e: AddressError) -> &'static str {
    match e {
        AddressError::Empty => "Digite o endereço do servidor.",
        AddressError::Invalid => "Esse endereço não é válido.",
        AddressError::NotHttps => "O endereço precisa começar com https://.",
    }
}

fn connect_error(e: Error) -> String {
    match e {
        Error::NotConcord => "Esse endereço não é um servidor Concord.".to_owned(),
        Error::Server(code) => format!("O servidor respondeu com erro ({code}). Tente de novo."),
        _ => "Não foi possível conectar. Tente de novo.".to_owned(),
    }
}

fn login_error(e: Error) -> String {
    match e {
        Error::BadCredentials => "Usuário ou senha inválidos.".to_owned(),
        Error::TooManyAttempts(s) => too_many(s),
        e => connect_error(e),
    }
}

fn too_many(secs: u64) -> String {
    if secs > 60 {
        format!(
            "Muitas tentativas. Tente de novo em {} min.",
            secs.div_ceil(60)
        )
    } else {
        format!("Muitas tentativas. Tente de novo em {secs} s.")
    }
}

impl App {
    /// Abre a janela, menos com `--background` (o autostart), que só escuta o servidor.
    pub fn boot() -> (Self, Task<Msg>) {
        let mut config = Config::load();
        crate::autostart::set(config.autostart);
        let news =
            crate::update::news_pending(config.server.is_some(), config.seen_version.as_deref());
        if !news {
            // Grava junto com a próxima mudança: a próxima versão compara com esta.
            config.seen_version = Some(env!("CARGO_PKG_VERSION").into());
        }
        let (screen, task) = match config.server.clone() {
            Some(server) => (Screen::Connecting, connect(server)),
            None => (
                Screen::Server(ServerForm {
                    input: String::new(),
                    error: None,
                    busy: false,
                }),
                operation::focus(ID_SERVIDOR),
            ),
        };
        let mut app = Self {
            config,
            screen,
            minimized: false,
            news,
            news_testing: false,
            window: None,
        };
        if crate::autostart::background() {
            log!("abriu em segundo plano");
            return (app, task);
        }
        // O foco no campo só pega com a janela já aberta.
        let open = app.open_window();
        (app, open.chain(task))
    }

    fn open_window(&mut self) -> Task<Msg> {
        let (id, open) = window::open(window_settings());
        self.window = Some(id);
        open.then(window::gain_focus)
    }

    pub fn theme(&self) -> Theme {
        theme::set_mode(self.config.theme);
        theme::theme()
    }

    pub fn subscription(&self) -> Subscription<Msg> {
        let mut subs = vec![
            keyboard::listen().filter_map(keys),
            window::close_requests().map(Msg::CloseRequested),
            window::close_events().map(Msg::WindowClosed),
            event::listen_with(focus),
            Subscription::run(crate::instance::commands).map(command),
        ];
        let counting = match &self.screen {
            Screen::Offline(_) => true,
            Screen::Login(f) => f.wait.is_some(),
            _ => false,
        };
        if counting {
            subs.push(time::every(Duration::from_secs(1)).map(Msg::Clock));
        }
        if let Screen::Connecting = &self.screen {
            subs.push(time::every(SEM_RESPOSTA).map(|_| Msg::Stuck));
        }
        if let Screen::Main(m) = &self.screen {
            subs.push(Subscription::run(crate::tray::run).map(Msg::Tray));
            if m.quiet.is_some() {
                subs.push(time::every(CONFERE_SILENCIO).map(|_| Msg::QuietTick));
            }
            // Com ou sem janela: é pra isso que o processo fica em segundo plano.
            if self.config.notifications {
                let key = Inbox(m.client.clone(), m.server.clone(), m.user.id);
                subs.push(Subscription::run_with(key, inbox).map(Msg::Notified));
            }
            // Sem janela não tem o que mostrar: nem presença nem os contadores da tela.
            if self.window.is_some() {
                subs.push(time::every(POLL).map(|_| Msg::Tick));
            }
            subs.push(time::every(CONFERE_UPDATE).map(|_| Msg::CheckUpdate));
            if m.call.as_ref().is_some_and(ActiveCall::holding) {
                subs.push(time::every(QUADRO).map(Msg::Frame));
            }
            let shown = !self.minimized;
            // O tempo de call só aparece na sidebar: sem janela, minimizada ou em tela cheia,
            // não acorda a interface.
            let sidebar =
                shown && self.window.is_some() && m.call.as_ref().is_some_and(|c| !c.stage_only());
            if sidebar {
                subs.push(time::every(Duration::from_secs(1)).map(|_| Msg::CallClock));
            }
            if shown && m.call.as_ref().is_some_and(|c| c.watching.is_some()) {
                subs.push(time::every(TELA).map(|_| Msg::ScreenTick));
            }
            if m.call.as_ref().is_some_and(ActiveCall::preview_clock) {
                subs.push(time::every(PREVIA).map(|_| Msg::PreviewTick));
            }
            if shown && m.call.as_ref().is_some_and(ActiveCall::camera_clock) {
                subs.push(time::every(CAMERA).map(|_| Msg::CameraTick));
            }
            if m.meter_clock() {
                subs.push(time::every(MEDIDOR).map(|_| Msg::MeterTick));
            }
            if m.resizing {
                subs.push(event::listen_with(drag));
            }
            if let Some(open) = &m.chat {
                subs.push(open.subscription(&m.client));
            }
        }
        Subscription::batch(subs)
    }

    /// A tela, com o contador de desenhos por cima: quadro só sobe pra GPU depois de um.
    pub fn view(&self) -> Element<'_, Msg> {
        theme::set_mode(self.config.theme);
        drawn::probe(self.page())
    }

    fn page(&self) -> Element<'_, Msg> {
        match &self.screen {
            Screen::Connecting => screens::connecting(false),
            Screen::Stuck => screens::connecting(true),
            Screen::Server(f) => screens::server(f),
            Screen::Login(f) => screens::login(f),
            Screen::Offline(o) => screens::offline(o),
            Screen::Main(m) => {
                if let Some(call) = m.call.as_ref().filter(|c| c.stage_only()) {
                    return stage::full(m, call, &self.config);
                }
                let content = match (&m.chat, &m.call) {
                    (Some(open), _) => chat::view(m, open),
                    (None, Some(call)) => stage::view(m, call, &self.config),
                    (None, None) => screens::home(m, &self.config),
                };
                let base = row![
                    sidebar::view(m, &self.config),
                    sidebar::resize_handle(),
                    content,
                    members::view(m),
                ];
                // Clique fora do menu de um membro fecha ele: o que captura o clique (botões,
                // campos) não passa por aqui. Sempre no mesmo lugar da árvore, pro campo do
                // chat não perder o foco quando o menu abre e fecha.
                let mut base = mouse_area(base);
                if m.member_menu.is_some() {
                    base = base.on_press(Msg::Member(members::Msg::Close));
                }
                match m.settings {
                    _ if self.news => stack![base, screens::news(self.news_testing)].into(),
                    Some(tab) => stack![base, screens::settings(m, &self.config, tab)].into(),
                    None => base.into(),
                }
            }
        }
    }

    pub fn update(&mut self, msg: Msg) -> Task<Msg> {
        if let Some(what) = action(&msg) {
            log!("ação: {what}");
        }
        let task = self.handle(msg);
        // Na tela principal com janela o relógio de 4 s garante uma mensagem: mais de 10 s sem
        // nenhuma é a interface travada.
        match &self.screen {
            Screen::Main(_) if self.window.is_some() => health::beat(Beat::Ui),
            _ => health::idle(Beat::Ui),
        }
        crate::tray::set(self.tray_state());
        Task::batch([task, self.sync_window()])
    }

    /// O que o menu e o ícone da bandeja mostram. O mic é o mesmo estado do botão.
    fn tray_state(&self) -> crate::tray::State {
        let Screen::Main(m) = &self.screen else {
            return Default::default();
        };
        crate::tray::State {
            mic_muted: m.call.as_ref().map(|_| self.config.mic_muted),
            unseen: m.unseen,
            quiet: m.quiet,
        }
    }

    /// A janela sai da tela cheia por qualquer caminho que pare de assistir: botão, Esc,
    /// a pessoa parar de transmitir ou a call acabar.
    fn sync_window(&mut self) -> Task<Msg> {
        let watching = matches!(&self.screen, Screen::Main(m)
            if m.call.as_ref().is_some_and(|c| c.watching.is_some()));
        crate::awake::keep(watching);
        let Screen::Main(m) = &mut self.screen else {
            return Task::none();
        };
        let want = m.call.as_ref().is_some_and(ActiveCall::fullscreen);
        if want == m.full_window {
            return Task::none();
        }
        m.full_window = want;
        let mode = if want {
            window::Mode::Fullscreen
        } else {
            window::Mode::Windowed
        };
        window::latest().and_then(move |id| window::set_mode(id, mode))
    }

    fn handle(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::Connected {
                server,
                cookie,
                result,
            } => self.connected(server, cookie, result),
            Msg::ServerInput(input) => {
                if let Screen::Server(f) = &mut self.screen {
                    f.input = input;
                    f.error = None;
                }
                Task::none()
            }
            Msg::ServerSubmit => self.submit_server(),
            Msg::Retry => match &self.screen {
                Screen::Offline(o) => {
                    let server = o.server.clone();
                    self.screen = Screen::Connecting;
                    connect(server)
                }
                _ => Task::none(),
            },
            Msg::Stuck => {
                if let Screen::Connecting = &self.screen {
                    self.screen = Screen::Stuck;
                }
                Task::none()
            }
            Msg::CancelConnect => self.cancel_connect(),
            Msg::DismissNotice => {
                if let Screen::Main(m) = &mut self.screen {
                    (m.notice, m.notice_retry) = (None, None);
                }
                Task::none()
            }
            Msg::ChangeServer => self.change_server(),
            Msg::Username(username) => {
                if let Screen::Login(f) = &mut self.screen {
                    f.username = username;
                }
                Task::none()
            }
            Msg::Password(password) => {
                if let Screen::Login(f) = &mut self.screen {
                    f.password = password;
                }
                Task::none()
            }
            Msg::ShowPassword => match &mut self.screen {
                Screen::Login(f) => {
                    f.show = !f.show;
                    // O clique no botão tira o foco do campo.
                    operation::focus(ID_SENHA)
                }
                _ => Task::none(),
            },
            Msg::Clock(now) => self.clock(now),
            Msg::LoginSubmit => self.submit_login(),
            Msg::LoginDone(result) => self.login_done(result),
            Msg::VaultSaved(ok) => {
                if let Screen::Main(m) = &mut self.screen {
                    m.vault_ok = ok;
                }
                Task::none()
            }
            Msg::Channels(Ok(channels)) => {
                let Screen::Main(m) = &mut self.screen else {
                    return Task::none();
                };
                m.channels = channels;
                self.greet();
                self.run_pending()
            }
            Msg::Channels(Err(e)) => self.main_failed(e),
            Msg::Members(Ok(members)) => {
                let Screen::Main(m) = &mut self.screen else {
                    return Task::none();
                };
                m.avatar_paths.extend(
                    members
                        .iter()
                        .filter_map(|p| Some((p.username.clone(), p.avatar_url.clone()?))),
                );
                m.members = members;
                if let Some(open) = &mut m.chat {
                    open.set_members(&m.members, &m.user.username);
                }
                m.fetch_avatars()
            }
            // Sem a lista, os avatares caem nas iniciais.
            Msg::Members(Err(_)) => Task::none(),
            Msg::Tick => {
                if let Screen::Main(m) = &self.screen {
                    m.gauges();
                }
                window::oldest()
                    .and_then(window::is_minimized)
                    .map(Msg::PollIf)
            }
            Msg::PollIf(minimized) => {
                let Screen::Main(m) = &mut self.screen else {
                    return Task::none();
                };
                // Wayland não informa se minimizou: `None` segue consultando.
                if minimized == Some(true) || m.polling {
                    return Task::none();
                }
                m.polling = true;
                let client = m.client.clone();
                Task::future(async move { Msg::Presence(client.presence().await) })
            }
            Msg::Presence(result) => self.presence(result),
            Msg::Avatar(path, handle) => {
                if let (Screen::Main(m), Some(handle)) = (&mut self.screen, handle) {
                    m.avatars.insert(path, handle);
                }
                Task::none()
            }
            // Os atalhos chegam de qualquer tela: só valem logado.
            Msg::ToggleMic | Msg::ToggleDeafen if !matches!(self.screen, Screen::Main(_)) => {
                Task::none()
            }
            Msg::ToggleMic => {
                self.config.toggle_mic();
                self.persist();
                self.apply_mute();
                self.chime(if self.config.mic_muted {
                    Effect::Off
                } else {
                    Effect::On
                });
                Task::none()
            }
            Msg::ToggleDeafen => {
                self.config.toggle_deafen();
                self.persist();
                self.apply_mute();
                self.chime(if self.config.deafened {
                    Effect::Off
                } else {
                    Effect::On
                });
                Task::none()
            }
            Msg::ToggleCamera if !matches!(self.screen, Screen::Main(_)) => Task::none(),
            Msg::ToggleCamera => {
                let (device, background) =
                    (self.config.camera.clone(), self.config.camera_background);
                if let Some(active) = self.call_mut()
                    && let Some(call) = &active.call
                {
                    if matches!(
                        active.camera,
                        crate::camera::State::Off | crate::camera::State::Failed
                    ) {
                        active.camera = crate::camera::State::Starting;
                        call.start_camera(device, background);
                    } else {
                        call.stop_camera();
                    }
                }
                Task::none()
            }
            Msg::CameraDevice(name) => {
                self.config.camera = name.clone();
                self.persist();
                // Ligada, troca a câmera na hora.
                let background = self.config.camera_background;
                if let Some(active) = self.call_mut()
                    && let Some(call) = &active.call
                    && active.camera != crate::camera::State::Off
                {
                    call.start_camera(name, background);
                }
                Task::none()
            }
            Msg::CameraBackground(background) => {
                self.config.camera_background = background;
                self.persist();
                if let Some(call) = self.call_mut().and_then(|a| a.call.as_ref()) {
                    call.set_camera_background(background);
                }
                Task::none()
            }
            Msg::CameraDevices(list) => {
                if let Screen::Main(m) = &mut self.screen {
                    m.camera_devices = Some(list);
                }
                Task::none()
            }
            Msg::JoinChannel(slug) => self.join_channel(slug),
            Msg::EngineStarted(id, result) => self.engine_started(id, result),
            Msg::CallEvent(id, event) => self.call_event(id, event),
            Msg::Soundboard(msg) => self.soundboard(msg),
            Msg::SoundLibrary(msg) => match &mut self.screen {
                Screen::Main(m) => board::library(m, &self.config, msg),
                _ => Task::none(),
            },
            Msg::Talk(msg) => match &mut self.screen {
                Screen::Main(m) => talk::update(m, msg),
                _ => Task::none(),
            },
            Msg::Profile(msg) => match &mut self.screen {
                Screen::Main(m) => profile::update(m, msg),
                _ => Task::none(),
            },
            Msg::Admin(msg) => match &mut self.screen {
                Screen::Main(m) if m.user.is_admin => admin::update(m, msg),
                _ => Task::none(),
            },
            Msg::Frame(now) => {
                if let Some(call) = self.call_mut() {
                    call.tick(now);
                }
                Task::none()
            }
            Msg::CallClock => Task::none(),
            Msg::Leave => {
                self.leave_call();
                Task::none()
            }
            Msg::OpenVolume(name) => {
                if let Some(call) = self.call_mut() {
                    call.volume_panel = Some(name);
                    call.volume_at = call.cursor;
                    call.share_panel = false;
                    call.share_menu = false;
                    call.board.open = false;
                    call.talk.open = false;
                }
                Task::none()
            }
            Msg::CloseVolume => {
                self.close_volume();
                Task::none()
            }
            Msg::Volume(name, slider) => {
                let muted = self.config.set_volume(&name, slider);
                self.push_volume(&name, slider, muted);
                Task::none()
            }
            Msg::MutePerson(name) => {
                let (slider, muted) = self.config.toggle_person(&name);
                self.push_volume(&name, slider, muted);
                self.persist();
                Task::none()
            }
            Msg::Master(slider) => {
                self.config.master_volume = slider;
                if let Some(engine) = self.engine() {
                    engine.set_master(slider);
                }
                Task::none()
            }
            Msg::SoundboardVolume(slider) => {
                self.config.soundboard_volume = slider;
                Task::none()
            }
            Msg::OwnSoundboardVolume(slider) => {
                self.config.own_soundboard_volume = slider;
                Task::none()
            }
            Msg::VolumeDone => {
                self.persist();
                Task::none()
            }
            Msg::ShareButton => {
                let Some(call) = self.call_mut() else {
                    return Task::none();
                };
                call.share_button();
                if !(cfg!(windows) && call.share_panel) {
                    return Task::none();
                }
                read_sources(call)
            }
            // No Linux a própria captura abre o portal; no Windows abre o nosso seletor.
            Msg::ShareSwap => {
                let Some(call) = self.call_mut() else {
                    return Task::none();
                };
                if !cfg!(windows) {
                    // Sem o token: o portal tem que perguntar.
                    call.share_source = None;
                    call.swap_share();
                    return Task::none();
                }
                call.share_panel = true;
                call.share_menu = false;
                call.volume_panel = None;
                call.board.open = false;
                call.talk.open = false;
                read_sources(call)
            }
            Msg::ShareSources(sources) => {
                let last = self.config.share_last.clone();
                if let Some(call) = self.call_mut() {
                    call.set_share_sources(sources, last.as_ref());
                }
                Task::none()
            }
            Msg::ShareSource(source) => {
                if let Some(call) = self.call_mut() {
                    call.share_source = Some(source);
                }
                Task::none()
            }
            Msg::ShareTab(windows) => {
                if let Some(call) = self.call_mut() {
                    call.set_share_tab(windows);
                }
                Task::none()
            }
            Msg::ShareQuality(quality) => {
                self.config.share_quality = quality;
                self.persist();
                Task::none()
            }
            Msg::ShareAudio(on) => {
                self.config.share_audio = on;
                self.persist();
                Task::none()
            }
            Msg::ShareStart => {
                let quality = self.config.share_quality;
                let audio = self.config.share_audio;
                let last = self.config.share_last.clone();
                if let Some(call) = self.call_mut() {
                    // No Linux o que sai é a lembrada: o token reabre ela sem o portal.
                    if !cfg!(windows) {
                        call.share_source = last;
                    }
                    call.start_share(quality, audio);
                }
                Task::none()
            }
            Msg::ShareOther => {
                let quality = self.config.share_quality;
                let audio = self.config.share_audio;
                if let Some(call) = self.call_mut() {
                    if cfg!(windows) {
                        call.share_other = true;
                    } else {
                        call.share_source = None;
                        call.start_share(quality, audio);
                    }
                }
                Task::none()
            }
            Msg::ShareMenu => {
                if let Some(call) = self.call_mut() {
                    call.share_menu = !call.share_menu;
                }
                Task::none()
            }
            Msg::ShareSound => {
                if let Some(call) = self.call_mut() {
                    call.toggle_share_sound();
                }
                Task::none()
            }
            Msg::ShareStop => {
                if let Some(call) = self.call_mut() {
                    call.stop_share();
                }
                Task::none()
            }
            Msg::Input(name) => {
                self.config.input = name.clone();
                self.persist();
                if let Some(engine) = self.engine() {
                    engine.set_input(name);
                }
                Task::none()
            }
            Msg::Output(name) => {
                self.config.output = name.clone();
                self.persist();
                if let Some(engine) = self.engine() {
                    engine.set_output(name);
                }
                Task::none()
            }
            Msg::Noise(level) => {
                self.config.noise = level;
                self.persist();
                if let Some(engine) = self.engine() {
                    engine.set_noise(level);
                }
                Task::none()
            }
            Msg::AutoSensitivity(auto) => {
                self.config.set_auto(auto);
                self.persist();
                self.apply_sensitivity();
                Task::none()
            }
            // Grava na config só ao soltar o slider (`VolumeDone`).
            Msg::Threshold(db) => {
                self.config.set_threshold(db);
                self.apply_sensitivity();
                Task::none()
            }
            Msg::AutoGain(auto) => {
                self.config.set_auto_gain(auto);
                self.persist();
                self.apply_gain();
                Task::none()
            }
            // Como o limiar: grava ao soltar o slider.
            Msg::Gain(db) => {
                self.config.set_gain(db);
                self.apply_gain();
                Task::none()
            }
            Msg::MeterTick => {
                if let Screen::Main(m) = &mut self.screen {
                    let reading = m.meter().map(|x| (x.level_db(), x.open()));
                    if let Some((db, open)) = reading {
                        m.level = if db.is_nan() { MANUAL_MIN_DB } else { db };
                        m.open = open;
                    }
                }
                Task::none()
            }
            Msg::TestOutput => {
                self.chime(Effect::Join);
                Task::none()
            }
            // Clicado com o motor ainda abrindo: liga quando ele abrir.
            Msg::Monitor(on) => {
                if let Screen::Main(m) = &mut self.screen {
                    m.monitor = on;
                    match (&m.call, &m.probe) {
                        (Some(call), _) => {
                            if let Some(engine) = &call.engine {
                                engine.set_call_monitor(on);
                            }
                        }
                        (None, Probe::On(engine, _)) => engine.set_monitor(on),
                        _ => {}
                    }
                }
                Task::none()
            }
            Msg::Restore(control) => {
                let task = self.handle(match control {
                    Control::Master => Msg::Master(VOLUME_PADRAO),
                    Control::Soundboard => Msg::SoundboardVolume(VOLUME_PADRAO),
                    Control::OwnSoundboard => Msg::OwnSoundboardVolume(VOLUME_PADRAO),
                    Control::Threshold => Msg::Threshold(MANUAL_DEFAULT_DB),
                    Control::Gain => Msg::Gain(GAIN_DEFAULT_DB),
                });
                self.persist();
                task
            }
            Msg::Confirm(ask) => {
                if let Screen::Main(m) = &mut self.screen {
                    m.confirm = ask;
                }
                Task::none()
            }
            Msg::ProbeStarted(id, result) => {
                if let Screen::Main(m) = &mut self.screen
                    && matches!(m.probe, Probe::Opening(open) if open == id)
                {
                    // Sem MicFrames, os blocos do mic só são descartados pelo motor.
                    m.probe = match result.ok().and_then(|boot| boot.take()) {
                        Some((engine, _frames)) => {
                            if m.monitor {
                                engine.set_monitor(true);
                            }
                            let meter = engine.meter();
                            Probe::On(engine, meter)
                        }
                        None => Probe::Failed,
                    };
                }
                // Resposta de uma abertura já cancelada: o motor cai aqui.
                Task::none()
            }
            Msg::Devices(devices) => {
                if let Screen::Main(m) = &mut self.screen {
                    m.devices = Some(devices);
                }
                Task::none()
            }
            // Sem bandeja não tem de onde reabrir: o X sai do app.
            Msg::CloseRequested(id) => match &self.screen {
                Screen::Main(m) if m.tray => self.close(Closing::Window(id)),
                _ => self.close(Closing::Quit),
            },
            Msg::Quit => self.close(Closing::Quit),
            Msg::CloseNow(closing) => match &mut self.screen {
                // O `Ended` chegou antes e já fechou, ou é de um pedido anterior.
                Screen::Main(m) if m.closing != Some(closing) => Task::none(),
                Screen::Main(m) => {
                    m.closing = None;
                    self.finish(closing)
                }
                // A tela mudou no meio (sessão vencida): fechar de novo não faz mal.
                _ => self.finish(closing),
            },
            Msg::WindowClosed(id) => self.window_closed(id),
            Msg::Show => self.show(),
            Msg::ToggleMembers => {
                self.config.members_open = !self.config.members_open;
                // Precisa do estado novo, que `action` não vê.
                let what = if self.config.members_open {
                    "abriu"
                } else {
                    "fechou"
                };
                log!("ação: {what} a lista de membros");
                self.persist();
                let Screen::Main(m) = &mut self.screen else {
                    return Task::none();
                };
                m.members_open = self.config.members_open;
                m.fetch_avatars()
            }
            Msg::DragStart => {
                if let Screen::Main(m) = &mut self.screen {
                    m.resizing = true;
                }
                Task::none()
            }
            Msg::DragMove(x) => {
                self.config.sidebar_width = x.clamp(SIDEBAR_MIN, SIDEBAR_MAX);
                Task::none()
            }
            Msg::DragEnd => {
                if let Screen::Main(m) = &mut self.screen {
                    m.resizing = false;
                }
                self.persist();
                Task::none()
            }
            Msg::OpenSettings(Tab::Admin) if !matches!(&self.screen, Screen::Main(m) if m.user.is_admin) => {
                Task::none()
            }
            Msg::OpenSettings(tab) => {
                // O botão da aba "Em teste" das novidades leva pra Experimental.
                if self.news {
                    self.close_news();
                }
                if let Screen::Main(m) = &mut self.screen {
                    m.settings = Some(tab);
                    m.confirm = false;
                }
                if tab == Tab::Admin {
                    self.stop_probe();
                    return match &mut self.screen {
                        Screen::Main(m) => admin::update(m, admin::Msg::Load),
                        _ => Task::none(),
                    };
                }
                if tab == Tab::Soundboard {
                    self.stop_probe();
                    return match &mut self.screen {
                        Screen::Main(m) => board::library(m, &self.config, board::Lib::Load),
                        _ => Task::none(),
                    };
                }
                if tab == Tab::Camera {
                    self.stop_probe();
                    // Só lista, não abre a câmera. Bloqueia: lê fora da thread da interface.
                    return Task::future(async {
                        let list = tokio::task::spawn_blocking(crate::camera::devices).await;
                        Msg::CameraDevices(list.unwrap_or_default())
                    });
                }
                // Com o modificador ligado, o "Ouvir minha voz" dele precisa do motor de teste.
                if tab == Tab::Experimental && self.config.voice_fx_on {
                    return self.start_probe();
                }
                if tab != Tab::Voice {
                    self.stop_probe();
                    return Task::none();
                }
                // `devices()` bloqueia: lê fora da thread da interface.
                let devices = Task::future(async {
                    let devices = tokio::task::spawn_blocking(audio::devices).await;
                    Msg::Devices(devices.unwrap_or_default())
                });
                Task::batch([devices, self.start_probe()])
            }
            Msg::CloseSettings => {
                self.close_settings();
                Task::none()
            }
            Msg::CloseNews => {
                self.close_news();
                Task::none()
            }
            Msg::Escape => {
                match &mut self.screen {
                    Screen::Main(_) if self.news => self.close_news(),
                    Screen::Main(m) if m.settings.is_some() => self.close_settings(),
                    Screen::Main(m) if m.call.as_ref().is_some_and(ActiveCall::stage_only) => {
                        if let Some(c) = &mut m.call {
                            c.leave_stage();
                        }
                    }
                    Screen::Main(m) if m.member_menu.is_some() => m.member_menu = None,
                    _ => self.close_volume(),
                }
                Task::none()
            }
            Msg::Watch(identity) => {
                if let Some(call) = self.call_mut() {
                    call.watch(identity);
                }
                Task::none()
            }
            Msg::ScreenTick => match self.call_mut().and_then(ActiveCall::pull_screen) {
                // Handle novo direto no widget pisca enquanto sobe pra GPU: só troca
                // depois do `allocate`.
                Some(handle) => image::allocate(handle).map(|r| Msg::ScreenReady(r.ok())),
                None => Task::none(),
            },
            Msg::ScreenReady(allocation) => {
                if let Some(call) = self.call_mut() {
                    call.screen_ready(allocation);
                }
                Task::none()
            }
            // Mesmo cuidado da transmissão assistida: só troca depois do `allocate`.
            Msg::PreviewTick => match self.call_mut().and_then(ActiveCall::pull_own) {
                Some(handle) => image::allocate(handle).map(|r| Msg::PreviewReady(r.ok())),
                None => Task::none(),
            },
            Msg::PreviewReady(allocation) => {
                if let Some(call) = self.call_mut() {
                    call.own_ready(allocation);
                }
                Task::none()
            }
            // Mesmo cuidado, uma câmera por vez: só troca depois do `allocate`.
            Msg::CameraTick => {
                let frames = self.call_mut().map(ActiveCall::pull_cameras);
                Task::batch(frames.into_iter().flatten().map(|(identity, handle)| {
                    image::allocate(handle).map(move |r| Msg::CameraReady(identity.clone(), r.ok()))
                }))
            }
            Msg::CameraReady(identity, allocation) => {
                if let Some(call) = self.call_mut() {
                    call.camera_ready(identity, allocation);
                }
                Task::none()
            }
            Msg::Focus(focused) => {
                if let Screen::Main(m) = &mut self.screen {
                    m.focused = focused;
                    // O chat aberto, que estava sem foco, volta a ser visto.
                    if focused && let Some(open) = &m.chat {
                        m.mentions.remove(&open.channel);
                    }
                    m.unseen &= !focused;
                }
                if let Some(call) = self.call_mut() {
                    call.set_focus(focused);
                }
                Task::none()
            }
            Msg::Minimized(minimized) => {
                if self.minimized != minimized {
                    self.minimized = minimized;
                    log!(
                        "ação: {}",
                        if minimized {
                            "minimizou a janela"
                        } else {
                            "restaurou a janela"
                        }
                    );
                }
                Task::none()
            }
            Msg::Fullscreen => {
                if let Some(call) = self.call_mut().filter(|c| c.watching.is_some()) {
                    call.enter_full();
                }
                Task::none()
            }
            Msg::ToggleFoco => {
                if let Some(call) = self.call_mut() {
                    call.toggle_foco();
                }
                Task::none()
            }
            Msg::FocoOuve(name) => {
                if let Some(call) = self.call_mut() {
                    call.toggle_foco_person(&name);
                }
                Task::none()
            }
            Msg::CloseEnded => {
                if let Some(call) = self.call_mut() {
                    call.ended = None;
                }
                Task::none()
            }
            Msg::ToggleTheater => {
                let covered =
                    self.news || matches!(&self.screen, Screen::Main(m) if m.settings.is_some());
                if let Some(call) = self.call_mut().filter(|c| c.watching.is_some() && !covered) {
                    // De dentro da tela cheia o T não faz nada: o Esc volta primeiro.
                    if !call.fullscreen() {
                        call.toggle_theater();
                    }
                }
                Task::none()
            }
            Msg::ToggleFullscreen => {
                // Com configurações ou novidades por cima, a tecla não é do palco.
                let covered =
                    self.news || matches!(&self.screen, Screen::Main(m) if m.settings.is_some());
                if let Some(call) = self.call_mut().filter(|c| c.watching.is_some() && !covered) {
                    if call.fullscreen() {
                        call.leave_stage();
                    } else {
                        call.enter_full();
                    }
                }
                Task::none()
            }
            Msg::FocusScreen => {
                let seq = self
                    .call_mut()
                    .filter(|c| c.watching.is_some())
                    .and_then(|c| c.screen_click(Instant::now()));
                match seq {
                    Some(seq) => Task::future(async move {
                        tokio::time::sleep(voice::DOUBLE_CLICK).await;
                        Msg::ScreenUnfocus(seq)
                    }),
                    None => Task::none(),
                }
            }
            Msg::ScreenUnfocus(seq) => {
                if let Some(call) = self.call_mut() {
                    call.screen_unfocus(seq);
                }
                Task::none()
            }
            Msg::BarNear(near) => {
                if let Some(call) = self.call_mut() {
                    call.bar_near = near;
                }
                Task::none()
            }
            Msg::Updated(check) => {
                if let Screen::Main(m) = &mut self.screen
                    && check != Check::Busy
                {
                    if let Check::Ready(version) = &check {
                        m.update = Some(version.clone());
                    }
                    m.check = Some(check);
                }
                self.restart_unseen()
            }
            // Com call, sai pelo mesmo caminho de sair do app, que deixa a sala limpa, e a
            // versão nova volta pra ela.
            Msg::RestartForUpdate => match &self.screen {
                Screen::Main(m)
                    if m.update.is_some()
                        && crate::update::restart(
                            m.call.as_ref().map(|c| c.slug.as_str()),
                            false,
                        ) =>
                {
                    Task::done(Msg::Quit)
                }
                _ => Task::none(),
            },
            Msg::CheckUpdate => match &mut self.screen {
                Screen::Main(m) if !m.checking() => {
                    m.check = Some(Check::Searching);
                    check_update()
                }
                _ => Task::none(),
            },
            Msg::Healthy => {
                crate::update::healthy();
                Task::done(Msg::CheckUpdate)
            }
            Msg::StageMouse(at, near) => {
                if let Some(call) = self.call_mut() {
                    call.cursor = at;
                    call.bar_near = near;
                }
                Task::none()
            }
            Msg::Logout => self.logout(),
            Msg::FocusNext => operation::focus_next(),
            Msg::FocusPrevious => operation::focus_previous(),
            Msg::Chat(channel, msg) => self.chat(channel, msg),
            Msg::FileDropped(path) => {
                let open = match &self.screen {
                    Screen::Main(m) => m.chat.as_ref().map(|c| c.channel),
                    _ => None,
                };
                match open {
                    Some(channel) => self.chat(channel, chat::Msg::Dropped(path)),
                    None => Task::none(),
                }
            }
            Msg::Notified(live) => self.notified(live),
            Msg::NotifyClosed(_, false) => {
                log!("notificação: fechou sem clique");
                Task::none()
            }
            Msg::NotifyClosed(pending, true) => self.open_pending(pending),
            Msg::Tray(event) => self.tray(event),
            Msg::QuietTick => {
                if let Screen::Main(m) = &mut self.screen
                    && m.quiet.is_some_and(|until| chrono::Local::now() >= until)
                {
                    log!("não incomodar: acabou a hora");
                    m.quiet = None;
                }
                Task::none()
            }
            Msg::SetTheme(mode) => {
                self.config.theme = mode;
                self.persist();
                Task::none()
            }
            Msg::SetRing(ring) => {
                self.config.ring = ring;
                self.persist();
                Task::none()
            }
            Msg::SetTileBg(bg) => {
                self.config.tile_bg = bg;
                self.persist();
                Task::none()
            }
            Msg::Notifications(on) => {
                self.config.notifications = on;
                self.persist();
                Task::none()
            }
            Msg::SetVoiceFx(on) => {
                self.config.voice_fx_on = on;
                self.persist();
                self.voice_fx_switched()
            }
            Msg::VoiceFx(fx, save) => {
                self.config.voice_fx = fx;
                if save {
                    self.persist();
                }
                self.apply_voice_fx();
                Task::none()
            }
            Msg::NewsTesting(on) => {
                self.news_testing = on;
                Task::none()
            }
            Msg::Autostart(on) => {
                self.config.autostart = on;
                self.persist();
                crate::autostart::set(on);
                Task::none()
            }
            Msg::People(msg) => match &mut self.screen {
                Screen::Main(m) => people::update(m, msg),
                _ => Task::none(),
            },
            Msg::Member(msg) => match &mut self.screen {
                Screen::Main(m) => members::update(m, msg),
                _ => Task::none(),
            },
        }
    }

    /// Mostra a janela, ou abre de novo e busca o que pode ter envelhecido.
    fn show(&mut self) -> Task<Msg> {
        match self.window {
            // O Wayland nem informa nem desfaz o minimizar: só pede quando sabe.
            Some(id) if self.minimized => window::minimize(id, false).chain(window::gain_focus(id)),
            Some(id) => window::gain_focus(id),
            None => {
                log!("janela aberta de novo");
                let open = self.open_window();
                // Canais, membros e presença podem ter horas.
                let fresh = match &mut self.screen {
                    Screen::Main(m) => m.refresh(),
                    _ => Task::none(),
                };
                Task::batch([open, fresh])
            }
        }
    }

    /// Bandeja: aparecer ou sumir muda o que o X faz; o menu abre ou sai.
    fn tray(&mut self, event: TrayEvent) -> Task<Msg> {
        match event {
            TrayEvent::Shown | TrayEvent::Missing => {
                let Screen::Main(m) = &mut self.screen else {
                    return Task::none();
                };
                m.tray = event == TrayEvent::Shown;
                log!(
                    "bandeja: {}",
                    if m.tray {
                        "na tela, fechar a janela deixa o app nela"
                    } else {
                        "fora da tela, fechar a janela sai do app"
                    }
                );
                Task::none()
            }
            TrayEvent::Open => self.show(),
            TrayEvent::Quit => self.close(Closing::Quit),
            TrayEvent::ToggleMic => self.handle(Msg::ToggleMic),
            TrayEvent::Leave => self.handle(Msg::Leave),
            TrayEvent::Quiet => {
                if let Screen::Main(m) = &mut self.screen {
                    m.quiet = match m.quiet {
                        Some(_) => None,
                        None => Some(chrono::Local::now() + chrono::TimeDelta::hours(1)),
                    };
                    log!(
                        "não incomodar: {}",
                        if m.quiet.is_some() {
                            "ligou por 1 h"
                        } else {
                            "desligou"
                        }
                    );
                }
                Task::none()
            }
        }
    }

    /// Chamado ou `@`: som e notificação do sistema, menos quando a pessoa já está vendo.
    fn notified(&mut self, live: Live<NotifyEvent>) -> Task<Msg> {
        let event = match live {
            Live::Event(event) => event,
            Live::Connected => {
                log!("notificação: conectou no servidor");
                return Task::none();
            }
            Live::Lost => return Task::none(),
            Live::Unauthorized => return self.session_expired(),
        };
        let Screen::Main(m) = &mut self.screen else {
            return Task::none();
        };
        let (kind, pending) = match &event {
            NotifyEvent::Call { channel, .. } => ("chamado", Pending::Join(channel.clone())),
            NotifyEvent::Mention { channel_id, .. } => ("menção", Pending::Chat(*channel_id)),
        };
        log!("notificação: chegou {kind}");
        let call = m.call.as_ref().map(|c| c.slug.as_str());
        let seen = self.window.is_some() && m.focused;
        let chat = m.chat.as_ref().filter(|_| seen).map(|c| c.channel);
        // A pílula da sidebar conta o que a pessoa ainda não viu, mesmo sem mostrar o aviso.
        if let NotifyEvent::Mention { channel_id, .. } = &event
            && chat != Some(*channel_id)
        {
            *m.mentions.entry(*channel_id).or_default() += 1;
        }
        if let Some(why) = crate::notify::skip(&event, call, chat) {
            log!("notificação: pulou {kind}, {why}");
            return Task::none();
        }
        // O ponto da bandeja vale até no "Não incomodar": é o aviso que não incomoda.
        m.unseen |= !seen && matches!(pending, Pending::Chat(_));
        if m.quiet.is_some_and(|until| chrono::Local::now() < until) {
            log!("notificação: pulou {kind}, não incomodar");
            return Task::none();
        }
        let (title, body) = crate::notify::text(&event, &m.channels);
        self.chime(Effect::Notify);
        log!("notificação: mostrou {kind}");
        Task::future(async move {
            let call = matches!(pending, Pending::Join(_));
            let clicked = crate::notify::show(title, body, call).await;
            Msg::NotifyClosed(pending, clicked)
        })
    }

    /// Clique na notificação: mostra a janela e faz o que ela pedia. Janela fechada abre de
    /// novo e busca os canais, e o pedido espera eles chegarem (`Msg::Channels`).
    fn open_pending(&mut self, pending: Pending) -> Task<Msg> {
        let Screen::Main(m) = &mut self.screen else {
            return Task::none();
        };
        m.pending = Some(pending);
        let reopen = self.window.is_none();
        let show = self.show();
        if reopen {
            return show;
        }
        Task::batch([show, self.run_pending()])
    }

    /// Faz o [`Pending`], se tem. As configurações abertas saem da frente.
    fn run_pending(&mut self) -> Task<Msg> {
        let Screen::Main(m) = &mut self.screen else {
            return Task::none();
        };
        let Some(pending) = m.pending.take() else {
            return Task::none();
        };
        log!("pendente: {pending:?}");
        self.close_settings();
        match pending {
            Pending::Join(slug) => self.join_channel(slug),
            Pending::Chat(channel) => self.chat(channel, chat::Msg::Open),
        }
    }

    /// Som de abertura, na primeira vez do dia que a janela abre. O boot em segundo plano não
    /// toca: abrir a janela depois busca os canais de novo, e toca aí.
    fn greet(&mut self) {
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        if self.window.is_none() || !should_greet(self.config.greeted_on.as_deref(), &today) {
            return;
        }
        log!("som de abertura, primeira janela do dia");
        self.chime(Effect::Hello);
        self.config.greeted_on = Some(today);
        self.persist();
    }

    fn soundboard(&mut self, msg: board::Msg) -> Task<Msg> {
        match &mut self.screen {
            Screen::Main(m) => board::update(m, &self.config, msg),
            _ => Task::none(),
        }
    }

    /// Som fora da call: pelo motor aberto (call ou teste da aba Voz), senão abre só a saída.
    fn chime(&self, effect: Effect) {
        if cfg!(test) {
            #[cfg(test)]
            CHIMES.with(|c| c.borrow_mut().push(effect));
            return;
        }
        match self.engine() {
            Some(engine) => engine.play(effect),
            None => audio::play_once(effect, self.config.output.as_deref()),
        }
    }

    /// Canal de texto: abre no lugar do palco, e a call continua por trás.
    fn chat(&mut self, channel: i64, msg: chat::Msg) -> Task<Msg> {
        let Screen::Main(m) = &mut self.screen else {
            return Task::none();
        };
        match msg {
            chat::Msg::Open => {
                m.mentions.remove(&channel);
                let text = |c: &&Channel| c.id == channel && c.kind == ChannelKind::Text;
                let Some(c) = m.channels.iter().find(text) else {
                    return Task::none();
                };
                if m.chat.as_ref().is_some_and(|open| open.channel == channel) {
                    return Task::none();
                }
                let (mut open, task) = chat::Chat::open(&m.client, c);
                open.set_members(&m.members, &m.user.username);
                m.chat = Some(open);
                task
            }
            chat::Msg::Close => {
                m.chat = None;
                Task::none()
            }
            chat::Msg::Expired => self.session_expired(),
            msg => match m.chat.as_mut().filter(|open| open.channel == channel) {
                Some(open) => {
                    let task = open.update(msg, &m.client);
                    Task::batch([task, m.fetch_avatars()])
                }
                None => Task::none(),
            },
        }
    }

    fn call_mut(&mut self) -> Option<&mut ActiveCall> {
        match &mut self.screen {
            Screen::Main(m) => m.call.as_mut(),
            _ => None,
        }
    }

    /// Motor da call ou, na aba Voz sem call, o de teste: mudar mic ou limiar vale pros dois.
    fn engine(&self) -> Option<&Engine> {
        let Screen::Main(m) = &self.screen else {
            return None;
        };
        match (&m.call, &m.probe) {
            (Some(call), _) => call.engine.as_ref(),
            (None, Probe::On(engine, _)) => Some(engine),
            _ => None,
        }
    }

    fn apply_sensitivity(&self) {
        if let Some(engine) = self.engine() {
            engine.set_sensitivity(self.config.sensitivity);
        }
    }

    fn apply_gain(&self) {
        if let Some(engine) = self.engine() {
            engine.set_mic_gain(self.config.mic_gain);
        }
    }

    fn apply_voice_fx(&self) {
        if let Some(engine) = self.engine() {
            engine.set_voice_fx(self.config.voice_fx());
        }
    }

    /// O interruptor do modificador vale na call na hora. Na aba Experimental, ligar abre o
    /// motor de teste pro "Ouvir minha voz", e desligar solta.
    fn voice_fx_switched(&mut self) -> Task<Msg> {
        self.apply_voice_fx();
        let here = matches!(&self.screen, Screen::Main(m) if m.settings == Some(Tab::Experimental));
        match (here, self.config.voice_fx_on) {
            (true, true) => self.start_probe(),
            (true, false) => {
                self.stop_probe();
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn close_settings(&mut self) {
        if let Screen::Main(m) = &mut self.screen {
            m.settings = None;
            m.confirm = false;
        }
        self.stop_probe();
    }

    /// Solta o motor de teste. Uma abertura em andamento fica sem dono e é descartada
    /// quando responder.
    fn stop_probe(&mut self) {
        if let Screen::Main(m) = &mut self.screen {
            m.stop_probe();
        }
    }

    /// Abre o motor de teste se a aba Voz (ou a Experimental, com o modificador ligado) está
    /// aberta e não há call nem teste.
    fn start_probe(&mut self) -> Task<Msg> {
        let Screen::Main(m) = &mut self.screen else {
            return Task::none();
        };
        let idle = matches!(m.probe, Probe::Off | Probe::Failed);
        let tab = m.settings == Some(Tab::Voice)
            || (m.settings == Some(Tab::Experimental) && self.config.voice_fx_on);
        if !tab || m.call.is_some() || !idle {
            return Task::none();
        }
        m.next_probe += 1;
        let id = m.next_probe;
        m.probe = Probe::Opening(id);
        let prefs = self.config.audio_prefs();
        // `Engine::start` bloqueia: abre o áudio fora da thread da interface.
        Task::future(async move {
            let started = tokio::task::spawn_blocking(move || Engine::start(prefs))
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            Msg::ProbeStarted(id, started.map(Boot::new))
        })
    }

    fn apply_mute(&self) {
        if let Screen::Main(m) = &self.screen
            && let Some(call) = &m.call
        {
            call.apply_mute(&self.config);
        }
    }

    fn close_volume(&mut self) {
        if let Some(call) = self.call_mut() {
            call.volume_panel = None;
            call.share_panel = false;
            call.share_menu = false;
            call.people = None;
            call.board.open = false;
            call.talk.open = false;
        }
    }

    /// Clicar no canal da call volta pra ela; em outro, sai e entra no novo.
    fn join_channel(&mut self, slug: String) -> Task<Msg> {
        let Screen::Main(m) = &mut self.screen else {
            return Task::none();
        };
        let is_voice = m
            .channels
            .iter()
            .any(|c| c.slug == slug && c.kind == ChannelKind::Voice);
        let same = m.call.as_ref().is_some_and(|c| c.slug == slug);
        // Canal de voz sai do chat: o da call volta pra ela, outro entra.
        if is_voice {
            m.chat = None;
        }
        if !is_voice || same || m.closing.is_some() {
            return Task::none();
        }
        // Dois motores abertos ao mesmo tempo brigam pelo mic. Antes de soltar a call velha:
        // o retorno dela sai do motor dela.
        m.stop_probe();
        if let Some(old) = m.call.take() {
            old.leave();
        }
        (m.notice, m.notice_retry) = (None, None);
        m.next_call += 1;
        let id = m.next_call;
        m.call = Some(ActiveCall::new(id, slug.clone()));
        let prefs = self.config.audio_prefs();
        // O "Voltar pra" da home.
        if self.config.last_voice.as_deref() != Some(slug.as_str()) {
            self.config.last_voice = Some(slug);
            self.persist();
        }
        // `Engine::start` bloqueia: abre o áudio fora da thread da interface.
        Task::future(async move {
            let started = tokio::task::spawn_blocking(move || Engine::start(prefs))
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            Msg::EngineStarted(id, started.map(Boot::new))
        })
    }

    fn engine_started(&mut self, id: u64, result: Result<Boot, String>) -> Task<Msg> {
        let Screen::Main(m) = &mut self.screen else {
            return Task::none();
        };
        // Saiu ou trocou de canal enquanto o áudio abria: o motor cai aqui.
        let Some(active) = m.call.as_mut().filter(|c| c.id == id) else {
            return Task::none();
        };
        let started =
            result.and_then(|boot| boot.take().ok_or_else(|| "motor indisponível".into()));
        let (engine, mic) = match started {
            Ok(started) => started,
            Err(e) => {
                m.call = None;
                m.notice = Some(format!("Não foi possível abrir o áudio: {e}"));
                return Task::none();
            }
        };
        engine.set_deafened(self.config.deafened);
        if m.monitor {
            engine.set_call_monitor(true);
        }
        let (call, events) = Call::join(
            m.client.clone(),
            active.slug.clone(),
            self.config.install_id.clone(),
            engine.clone(),
            mic,
            self.config.mic_muted,
        );
        let muted = self.config.muted_people();
        if !muted.is_empty() {
            call.set_muted_people(muted);
        }
        active.attach(call, engine);
        let events = futures_util::stream::unfold(events, |mut rx| async {
            rx.recv().await.map(|event| (event, rx))
        });
        Task::run(events, move |event| Msg::CallEvent(id, event))
    }

    fn call_event(&mut self, id: u64, event: call::Event) -> Task<Msg> {
        let Some(active) = self.call_mut().filter(|c| c.id == id) else {
            return Task::none();
        };
        match event {
            call::Event::Connected => {
                active.status = voice::Status::Connected;
                active.cue_own_join(Instant::now());
            }
            call::Event::Reconnecting { attempt } => {
                active.status = voice::Status::Reconnecting(attempt);
                active.unstable = false;
            }
            call::Event::Recording(on) => active.recording = on,
            call::Event::Unstable(on) => active.unstable = on,
            call::Event::Participants(list) => active.participants(list, Instant::now()),
            call::Event::Share(state) => active.set_share(state),
            call::Event::ShareChosen(source) => {
                // Sem o título: o log vai pra quem ajuda a investigar.
                match &source {
                    Some(s) if s.window => log!("transmissão: lembrou a janela"),
                    Some(_) => log!("transmissão: lembrou a tela"),
                    None => log!("transmissão: o portal não deu token, nada lembrado"),
                }
                self.config.share_last = source;
                self.persist();
            }
            call::Event::ShareAudio(view) => active.set_share_audio(view),
            call::Event::Camera(state) => active.camera = state,
            call::Event::Viewers(viewers) => active.viewers = viewers,
            call::Event::Preview(identity, picture) => active.set_preview(identity, picture),
            call::Event::Sound { by, sound } => {
                return self.soundboard(board::Msg::Heard(id, by, sound));
            }
            call::Event::SoundStop => return self.soundboard(board::Msg::Stopped(id)),
            call::Event::Chat(line) => {
                return match &mut self.screen {
                    Screen::Main(m) => talk::update(m, talk::Msg::Heard(id, line)),
                    _ => Task::none(),
                };
            }
            call::Event::Ended(end) => return self.call_ended(end),
        }
        Task::none()
    }

    fn call_ended(&mut self, end: End) -> Task<Msg> {
        let Screen::Main(m) = &mut self.screen else {
            return Task::none();
        };
        // Saída da própria pessoa (a do botão já tirou a call antes; ver `leave_call`).
        // Fechando a janela o processo acaba logo, e o som sairia cortado.
        if m.closing.is_none()
            && let Some(engine) = m.call.as_ref().and_then(|c| c.engine.as_ref())
        {
            engine.play(Effect::Leave);
        }
        let slug = m.call.as_ref().map(|c| c.slug.clone());
        m.monitor_off();
        m.call = None;
        let closing = m.closing.take();
        m.notice = voice::end_notice(end).map(str::to_owned);
        m.notice_retry = slug.filter(|_| end == End::GaveUp);
        let (expired, probe) = match end {
            End::Unauthorized => (self.session_expired(), Task::none()),
            // Configurações abertas na aba Voz voltam a medir o mic.
            _ => (Task::none(), self.start_probe()),
        };
        let close = closing.map_or_else(Task::none, |c| self.finish(c));
        Task::batch([expired, probe, close])
    }

    /// Sair da call deixa a tela na home na hora; o `Ended(Left)` que vem depois é
    /// ignorado porque a call já não existe.
    fn leave_call(&mut self) {
        let Screen::Main(m) = &mut self.screen else {
            return;
        };
        m.monitor_off();
        if let Some(active) = m.call.take() {
            if let Some(engine) = &active.engine {
                engine.play(Effect::Leave);
            }
            active.leave();
        }
    }

    /// Fechar a janela ou sair. Com call no ar, sai dela e espera o `Ended` (até
    /// [`ESPERA_AO_FECHAR`]) pra deixar a sala limpa. Segundo pedido no meio da espera faz
    /// na hora.
    fn close(&mut self, closing: Closing) -> Task<Msg> {
        self.stop_probe();
        if let Screen::Main(m) = &mut self.screen
            && m.closing.take().is_none()
            && let Some(call) = m.call.as_ref().and_then(|c| c.call.as_ref())
        {
            call.leave();
            m.closing = Some(closing);
            return Task::future(async move {
                tokio::time::sleep(ESPERA_AO_FECHAR).await;
                Msg::CloseNow(closing)
            });
        }
        self.finish(closing)
    }

    fn finish(&mut self, closing: Closing) -> Task<Msg> {
        match closing {
            // Pelo `iced::exit`, o `main` volta e marca que fechou direito.
            Closing::Quit => exit(),
            Closing::Window(id) => {
                // Call que não respondeu a tempo, ou que ainda abria o áudio, não fica sem
                // janela: o `Ended` dela, se vier, cai fora.
                if let Screen::Main(m) = &mut self.screen
                    && let Some(active) = m.call.take()
                {
                    active.leave();
                }
                window::close(id)
            }
        }
    }

    /// A janela fechou: o processo segue em segundo plano, sem nada que só serve à tela.
    fn window_closed(&mut self, id: window::Id) -> Task<Msg> {
        if self.window != Some(id) {
            return Task::none();
        }
        log!("janela fechada, segue em segundo plano");
        self.window = None;
        self.minimized = false;
        if let Screen::Main(m) = &mut self.screen {
            m.focused = false;
            m.full_window = false;
            m.chat = None;
            m.settings = None;
            m.resizing = false;
        }
        self.restart_unseen()
    }

    /// Versão nova pronta, sem janela e sem call: ninguém vê a troca, então reinicia já,
    /// em segundo plano.
    fn restart_unseen(&mut self) -> Task<Msg> {
        match &self.screen {
            Screen::Main(m)
                if self.window.is_none()
                    && m.call.is_none()
                    && m.update.is_some()
                    && crate::update::restart(None, true) =>
            {
                log!("atualização: reinicia em segundo plano pra versão nova");
                exit()
            }
            _ => Task::none(),
        }
    }

    fn connected(
        &mut self,
        server: String,
        cookie: Option<Secret>,
        result: Result<User, Error>,
    ) -> Task<Msg> {
        // Formulário parado: a pessoa cancelou a tentativa que acaba de responder.
        if matches!(&self.screen, Screen::Server(f) if !f.busy) {
            return Task::none();
        }
        let from_form = matches!(self.screen, Screen::Server(_));
        match result {
            Ok(user) => {
                self.remember_server(&server);
                self.enter_main(server, cookie, user, true)
            }
            Err(Error::Unauthorized) => {
                self.remember_server(&server);
                let forget = match cookie {
                    Some(_) => Task::future(session::delete(server.clone())).discard(),
                    None => Task::none(),
                };
                // Em segundo plano não tem quem digite a senha.
                if self.window.is_none() {
                    log!("sessão recusada sem janela: sai");
                    return forget.chain(exit());
                }
                self.screen = Screen::Login(LoginForm::new(server, None));
                Task::batch([forget, operation::focus(ID_USUARIO)])
            }
            Err(e) if from_form => {
                if let Screen::Server(f) = &mut self.screen {
                    f.busy = false;
                    f.error = Some(connect_error(e));
                }
                Task::none()
            }
            Err(_) => {
                self.screen = Screen::Offline(Offline::new(server));
                Task::none()
            }
        }
    }

    /// Sai do "Conectando…" pro formulário, com o endereço de agora. A resposta da tentativa
    /// cancelada, que ainda chega, cai fora em [`App::connected`].
    fn cancel_connect(&mut self) -> Task<Msg> {
        if !matches!(self.screen, Screen::Connecting | Screen::Stuck) {
            return Task::none();
        }
        let input = self.config.server.clone().unwrap_or_default();
        self.screen = Screen::Server(ServerForm {
            input,
            error: None,
            busy: false,
        });
        operation::focus(ID_SERVIDOR)
    }

    fn submit_server(&mut self) -> Task<Msg> {
        let Screen::Server(f) = &mut self.screen else {
            return Task::none();
        };
        if f.busy {
            return Task::none();
        }
        match api::normalize_server(&f.input) {
            Ok(server) => {
                f.busy = true;
                f.error = None;
                connect(server)
            }
            Err(e) => {
                f.error = Some(address_error(e).to_owned());
                Task::none()
            }
        }
    }

    fn change_server(&mut self) -> Task<Msg> {
        self.leave_call();
        let input = match &self.screen {
            Screen::Login(f) => f.server.clone(),
            Screen::Offline(o) => o.server.clone(),
            Screen::Main(m) => m.server.clone(),
            _ => return Task::none(),
        };
        self.screen = Screen::Server(ServerForm {
            input,
            error: None,
            busy: false,
        });
        operation::focus(ID_SERVIDOR)
    }

    fn submit_login(&mut self) -> Task<Msg> {
        let Screen::Login(f) = &mut self.screen else {
            return Task::none();
        };
        if f.busy || f.wait.is_some() || f.username.is_empty() || f.password.0.is_empty() {
            return Task::none();
        }
        f.busy = true;
        f.error = None;
        let (server, username, password) =
            (f.server.clone(), f.username.clone(), f.password.clone());
        Task::future(async move {
            let result = async {
                let cookie = Client::new(&server, None)
                    .login(&username, &password)
                    .await?;
                let user = Client::new(&server, Some(cookie.clone())).me().await?;
                Ok((cookie, user))
            };
            Msg::LoginDone(result.await)
        })
    }

    fn login_done(&mut self, result: Result<(Secret, User), Error>) -> Task<Msg> {
        let Screen::Login(f) = &mut self.screen else {
            return Task::none();
        };
        match result {
            Ok((cookie, user)) => {
                let server = f.server.clone();
                let save = Task::future(session::save(server.clone(), cookie.clone()))
                    .map(Msg::VaultSaved);
                Task::batch([self.enter_main(server, Some(cookie), user, false), save])
            }
            Err(e) => {
                f.busy = false;
                if let Error::TooManyAttempts(secs) = e {
                    f.wait = Some(Wait::new(secs, Instant::now()));
                }
                f.error = Some(login_error(e));
                Task::none()
            }
        }
    }

    /// Relógio de 1 s das contagens: o bloqueio do login e a nova tentativa do offline.
    fn clock(&mut self, now: Instant) -> Task<Msg> {
        match &mut self.screen {
            Screen::Offline(o) => {
                if o.wait.tick(now) {
                    return self.handle(Msg::Retry);
                }
                Task::none()
            }
            Screen::Login(f) => {
                if let Some(wait) = &mut f.wait {
                    if wait.tick(now) {
                        (f.wait, f.error) = (None, None);
                    } else {
                        f.error = Some(too_many(wait.left));
                    }
                }
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn enter_main(
        &mut self,
        server: String,
        cookie: Option<Secret>,
        user: User,
        vault_ok: bool,
    ) -> Task<Msg> {
        let client = Client::new(&server, cookie);
        let mut avatar_paths = HashMap::new();
        if let Some(path) = &user.avatar_url {
            avatar_paths.insert(user.username.clone(), path.clone());
        }
        let mut main = Main {
            server,
            client,
            user,
            channels: Vec::new(),
            presence: Presence::new(),
            members_open: self.config.members_open,
            polling: true,
            failures: 0,
            avatar_paths,
            avatars: HashMap::new(),
            requested: HashSet::new(),
            settings: None,
            resizing: false,
            vault_ok,
            call: None,
            full_window: false,
            next_call: 0,
            notice: None,
            notice_retry: None,
            devices: None,
            camera_devices: None,
            probe: Probe::Off,
            next_probe: 0,
            monitor: false,
            confirm: false,
            level: MANUAL_MIN_DB,
            open: false,
            closing: None,
            update: None,
            check: None,
            chat: None,
            pending: crate::update::rejoin().map(Pending::Join),
            // O foco chegou antes, na tela de entrar; muda no próximo evento.
            focused: self.window.is_some(),
            tray: false,
            unseen: false,
            quiet: None,
            members: Vec::new(),
            member_menu: None,
            online: HashSet::new(),
            mentions: HashMap::new(),
            library: board::Library::default(),
            profile: profile::Profile::default(),
            admin: admin::State::default(),
        };
        let avatars = main.fetch_avatars();
        let fresh = main.refresh();
        self.screen = Screen::Main(Box::new(main));
        Task::batch([
            avatars,
            Task::future(async {
                tokio::time::sleep(DE_PE).await;
                Msg::Healthy
            }),
            fresh,
        ])
    }

    fn presence(&mut self, result: Result<(Presence, Vec<String>), Error>) -> Task<Msg> {
        let Screen::Main(m) = &mut self.screen else {
            return Task::none();
        };
        m.polling = false;
        match result {
            Ok((presence, online)) => {
                m.presence = presence;
                m.online = online.into_iter().collect();
                m.failures = 0;
                m.fetch_avatars()
            }
            Err(Error::Unauthorized) => self.session_expired(),
            // Fica com a última lista: uma falha de rede não derruba a tela.
            Err(_) => {
                m.failures = m.failures.saturating_add(1);
                Task::none()
            }
        }
    }

    fn main_failed(&mut self, e: Error) -> Task<Msg> {
        match (e, &self.screen) {
            (Error::Unauthorized, _) => self.session_expired(),
            (_, Screen::Main(m)) => {
                let server = m.server.clone();
                self.leave_call();
                self.screen = Screen::Offline(Offline::new(server));
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn session_expired(&mut self) -> Task<Msg> {
        let Screen::Main(m) = &self.screen else {
            return Task::none();
        };
        let server = m.server.clone();
        self.leave_call();
        let forget = Task::future(session::delete(server.clone())).discard();
        // Em segundo plano não tem quem digite a senha.
        if self.window.is_none() {
            log!("sessão vencida sem janela: sai");
            return forget.chain(exit());
        }
        let error = Some("Sua sessão expirou. Entre de novo.".to_owned());
        self.screen = Screen::Login(LoginForm::new(server, error));
        Task::batch([forget, operation::focus(ID_USUARIO)])
    }

    fn logout(&mut self) -> Task<Msg> {
        let Screen::Main(m) = &self.screen else {
            return Task::none();
        };
        let (server, client) = (m.server.clone(), m.client.clone());
        self.leave_call();
        self.screen = Screen::Login(LoginForm::new(server.clone(), None));
        // Apaga do cofre antes: com o servidor fora, o logout demora até o tempo esgotar.
        let leave = Task::future(async move {
            session::delete(server).await;
            let _ = client.logout().await;
        });
        Task::batch([leave.discard(), operation::focus(ID_USUARIO)])
    }

    fn remember_server(&mut self, server: &str) {
        if self.config.server.as_deref() != Some(server) {
            self.config.server = Some(server.to_owned());
            self.persist();
        }
    }

    fn close_news(&mut self) {
        self.news = false;
        self.config.seen_version = Some(env!("CARGO_PKG_VERSION").into());
        self.persist();
    }

    /// Volume de uma pessoa já gravado na config: vai pro motor e, se a lista de mudos
    /// mudou, pra sala (`concord.muted`).
    fn push_volume(&mut self, name: &str, slider: u8, muted: Option<Vec<String>>) {
        let Some(call) = self.call_mut() else { return };
        if let (Some(muted), Some(c)) = (muted, &call.call) {
            c.set_muted_people(muted);
        }
        if let Some(engine) = &call.engine {
            engine.set_person_volume(name, slider);
        }
    }

    fn persist(&self) {
        if cfg!(test) {
            #[cfg(test)]
            SAVES.with(|n| n.set(n.get() + 1));
            return;
        }
        if let Err(e) = self.config.save() {
            eprintln!("config não salva: {e}");
        }
    }
}

impl LoginForm {
    fn new(server: String, error: Option<String>) -> Self {
        Self {
            server,
            username: String::new(),
            password: Secret(String::new()),
            show: false,
            error,
            busy: false,
            wait: None,
        }
    }
}

impl Main {
    /// Busca canais, membros e presença: ao entrar e ao reabrir a janela.
    fn refresh(&mut self) -> Task<Msg> {
        self.polling = true;
        let (a, b, c) = (
            self.client.clone(),
            self.client.clone(),
            self.client.clone(),
        );
        Task::batch([
            Task::future(async move { Msg::Channels(a.channels().await) }),
            Task::future(async move { Msg::Members(b.members().await) }),
            Task::future(async move { Msg::Presence(c.presence().await) }),
        ])
    }

    /// O que a interface segura e pode crescer, pros contadores de saúde.
    fn gauges(&self) {
        let images = self.call.as_ref().map_or(0, ActiveCall::images);
        let (messages, pictures) = self.chat.as_ref().map_or((0, 0), chat::Chat::sizes);
        health::set("imagens_call", images as i64);
        health::set("avatares", self.avatars.len() as i64);
        health::set("chat_mensagens", messages as i64);
        health::set("chat_imagens", pictures as i64);
    }

    fn stop_probe(&mut self) {
        self.monitor_off();
        self.probe = Probe::Off;
        self.level = MANUAL_MIN_DB;
        self.open = false;
    }

    /// Desliga o "Ouvir minha voz". O do motor de teste cai junto com ele; o da call tem de
    /// sair do motor, que segue aberto.
    fn monitor_off(&mut self) {
        if std::mem::take(&mut self.monitor)
            && let Some(engine) = self.call.as_ref().and_then(|c| c.engine.as_ref())
        {
            engine.set_call_monitor(false);
        }
    }

    /// Conferência de atualização no meio: o botão do Sobre espera ela acabar.
    fn checking(&self) -> bool {
        matches!(self.check, Some(Check::Searching | Check::Downloading(_)))
    }

    /// Só a aba Voz aberta com medidor pede o relógio; fora disso a janela fica parada.
    fn meter_clock(&self) -> bool {
        self.settings == Some(Tab::Voice) && self.meter().is_some()
    }

    /// Medidor da call ou, sem call, do motor de teste.
    fn meter(&self) -> Option<&Meter> {
        match (&self.call, &self.probe) {
            (Some(call), _) => call.meter.as_ref(),
            (None, Probe::On(_, meter)) => Some(meter),
            _ => None,
        }
    }

    /// Só baixa quem aparece na tela: quem está em canal, no chat aberto, a própria pessoa e,
    /// com a lista aberta, os membros.
    fn fetch_avatars(&mut self) -> Task<Msg> {
        let mut paths: Vec<String> = self
            .presence
            .values()
            .flatten()
            .map(|p| p.display_name())
            .chain(self.chat.iter().flat_map(chat::Chat::authors))
            .chain(
                // Com o painel de chamar aberto, todos aparecem na lista.
                self.call
                    .iter()
                    .filter(|c| c.people.is_some())
                    .flat_map(|_| self.members.iter().map(|p| p.username.as_str())),
            )
            .chain([self.user.username.as_str()])
            .chain(
                self.members_open
                    .then_some(&self.members)
                    .into_iter()
                    .flatten()
                    .map(|p| p.username.as_str()),
            )
            .filter_map(|name| self.avatar_paths.get(name))
            .filter(|path| !self.requested.contains(*path))
            .cloned()
            .collect();
        paths.sort();
        paths.dedup();
        Task::batch(paths.into_iter().map(|path| {
            self.requested.insert(path.clone());
            let client = self.client.clone();
            Task::future(async move {
                let handle = match client.avatar(&path).await {
                    Ok(bytes) => avatar::decode_off_thread(bytes).await,
                    Err(_) => None,
                };
                Msg::Avatar(path, handle)
            })
        }))
    }

    fn avatar(&self, name: &str) -> Option<&image::Handle> {
        Some(&self.avatars.get(self.avatar_paths.get(name)?)?.0)
    }

    /// Cor dominante da foto, pro fundo do tile.
    fn tint(&self, name: &str) -> Option<Color> {
        Some(self.avatars.get(self.avatar_paths.get(name)?)?.1)
    }
}

fn keys(event: keyboard::Event) -> Option<Msg> {
    let keyboard::Event::KeyPressed {
        key,
        modifiers,
        repeat,
        ..
    } = event
    else {
        return None;
    };
    // O `keyboard::listen` só entrega o que nenhum widget capturou: o F digitado num campo
    // ou no chat não chega aqui. Segurar a tecla não repete o atalho.
    match key.as_ref() {
        Key::Named(Named::Tab) if modifiers.shift() => Some(Msg::FocusPrevious),
        Key::Named(Named::Tab) => Some(Msg::FocusNext),
        Key::Named(Named::Escape) => Some(Msg::Escape),
        Key::Character(c) if modifiers.control() && modifiers.shift() && !repeat => {
            match c.to_lowercase().as_str() {
                "m" => Some(Msg::ToggleMic),
                "d" => Some(Msg::ToggleDeafen),
                "f" => Some(Msg::ToggleFoco),
                "v" => Some(Msg::ToggleCamera),
                _ => None,
            }
        }
        Key::Character(c) if modifiers.is_empty() && !repeat && c.eq_ignore_ascii_case("f") => {
            Some(Msg::ToggleFullscreen)
        }
        Key::Character(c) if modifiers.is_empty() && !repeat && c.eq_ignore_ascii_case("t") => {
            Some(Msg::ToggleTheater)
        }
        _ => None,
    }
}

fn drag(event: Event, _: event::Status, _: window::Id) -> Option<Msg> {
    match event {
        Event::Mouse(mouse::Event::CursorMoved { position }) => Some(Msg::DragMove(position.x)),
        Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => Some(Msg::DragEnd),
        _ => None,
    }
}

fn focus(event: Event, _: event::Status, _: window::Id) -> Option<Msg> {
    match event {
        Event::Window(window::Event::Focused) => Some(Msg::Focus(true)),
        Event::Window(window::Event::Unfocused) => Some(Msg::Focus(false)),
        Event::Window(window::Event::FileDropped(path)) => Some(Msg::FileDropped(path)),
        Event::Window(window::Event::Resized(s)) => {
            Some(Msg::Minimized(s.width == 0.0 || s.height == 0.0))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{ChannelKind, Participant};
    use crate::share::{Choice, State as ShareState};

    fn app(screen: Screen) -> App {
        App {
            config: Config::default(),
            screen,
            minimized: false,
            news: false,
            news_testing: false,
            window: Some(window::Id::unique()),
        }
    }

    fn form() -> Screen {
        Screen::Server(ServerForm {
            input: "a.b".into(),
            error: None,
            busy: true,
        })
    }

    fn login() -> Screen {
        Screen::Login(LoginForm::new("https://a.b".into(), None))
    }

    fn user() -> User {
        User {
            id: 1,
            username: "Opedro".into(),
            is_admin: true,
            avatar_url: None,
        }
    }

    /// Logado, com a bandeja na tela.
    fn main_app() -> App {
        let mut a = app(login());
        let _ = a.enter_main("https://a.b".into(), None, user(), true);
        main_of(&mut a).tray = true;
        a
    }

    fn main_of(a: &mut App) -> &mut Main {
        match &mut a.screen {
            Screen::Main(m) => m,
            _ => panic!("fora da tela principal"),
        }
    }

    #[test]
    fn servidor_sem_sessao_vai_pro_login_e_guarda_endereco() {
        let mut a = app(form());
        let _ = a.update(Msg::Connected {
            server: "https://a.b".into(),
            cookie: None,
            result: Err(Error::Unauthorized),
        });
        assert!(matches!(a.screen, Screen::Login(_)));
        assert_eq!(a.config.server.as_deref(), Some("https://a.b"));
    }

    #[test]
    fn sessao_valida_entra_direto() {
        let mut a = app(Screen::Connecting);
        let _ = a.update(Msg::Connected {
            server: "https://a.b".into(),
            cookie: Some(Secret("session=x".into())),
            result: Ok(user()),
        });
        assert!(matches!(a.screen, Screen::Main(_)));
    }

    #[test]
    fn erro_no_formulario_fica_no_formulario() {
        let mut a = app(form());
        let _ = a.update(Msg::Connected {
            server: "https://a.b".into(),
            cookie: None,
            result: Err(Error::NotConcord),
        });
        let Screen::Server(f) = &a.screen else {
            panic!()
        };
        assert!(!f.busy);
        assert_eq!(
            f.error.as_deref(),
            Some("Esse endereço não é um servidor Concord.")
        );
        assert_eq!(a.config.server, None);
    }

    #[test]
    fn servidor_fora_na_abertura_mostra_offline() {
        let mut a = app(Screen::Connecting);
        let _ = a.update(Msg::Connected {
            server: "https://a.b".into(),
            cookie: None,
            result: Err(Error::Offline),
        });
        assert!(matches!(&a.screen, Screen::Offline(o) if o.server == "https://a.b"));
        let _ = a.update(Msg::Retry);
        assert!(matches!(a.screen, Screen::Connecting));
    }

    #[test]
    fn offline_conta_os_segundos_e_tenta_de_novo_no_zero() {
        let mut a = app(Screen::Offline(Offline::new("https://a.b".into())));
        let ate = |a: &App| match &a.screen {
            Screen::Offline(o) => (o.wait.until, o.wait.left),
            _ => panic!("saiu do offline"),
        };
        let (until, left) = ate(&a);
        assert_eq!(left, TENTA_DE_NOVO.as_secs());
        let _ = a.update(Msg::Clock(until - Duration::from_secs(23)));
        assert_eq!(ate(&a).1, 23);
        let _ = a.update(Msg::Clock(until));
        assert!(matches!(a.screen, Screen::Connecting), "zerou: tenta");
        // Falhou de novo: volta a contar do começo.
        let _ = a.update(Msg::Connected {
            server: "https://a.b".into(),
            cookie: None,
            result: Err(Error::Offline),
        });
        assert_eq!(ate(&a).1, TENTA_DE_NOVO.as_secs());
    }

    #[test]
    fn conectando_demorado_oferece_cancelar_e_ignora_a_resposta_tardia() {
        let mut a = app(Screen::Connecting);
        a.config.server = Some("https://a.b".into());
        // O relógio de 5 s só vale no "Conectando…".
        let _ = a.update(Msg::Stuck);
        assert!(matches!(a.screen, Screen::Stuck));
        let mut fora = app(login());
        let _ = fora.update(Msg::Stuck);
        assert!(matches!(fora.screen, Screen::Login(_)));
        let _ = fora.update(Msg::CancelConnect);
        assert!(
            matches!(fora.screen, Screen::Login(_)),
            "só cancela o conectando"
        );

        let _ = a.update(Msg::CancelConnect);
        let Screen::Server(f) = &a.screen else {
            panic!("não voltou pro formulário")
        };
        assert_eq!(f.input, "https://a.b", "endereço de agora preenchido");
        assert!(!f.busy && f.error.is_none());
        // A resposta da tentativa cancelada não tira a pessoa do formulário.
        let _ = a.update(Msg::Connected {
            server: "https://a.b".into(),
            cookie: None,
            result: Ok(user()),
        });
        assert!(matches!(a.screen, Screen::Server(_)));
    }

    #[test]
    fn erros_de_login_na_lingua_da_web() {
        assert_eq!(
            login_error(Error::BadCredentials),
            "Usuário ou senha inválidos."
        );
        assert_eq!(
            login_error(Error::TooManyAttempts(30)),
            "Muitas tentativas. Tente de novo em 30 s."
        );
        assert_eq!(
            login_error(Error::TooManyAttempts(61)),
            "Muitas tentativas. Tente de novo em 2 min."
        );
    }

    #[test]
    fn login_vazio_nao_envia() {
        let mut a = app(login());
        let _ = a.update(Msg::LoginSubmit);
        let Screen::Login(f) = &a.screen else {
            panic!()
        };
        assert!(!f.busy);
    }

    #[test]
    fn contagem_arredonda_pra_cima_e_so_zera_no_fim() {
        let t0 = Instant::now();
        let mut w = Wait::new(90, t0);
        assert!(!w.tick(t0 + Duration::from_millis(500)));
        assert_eq!(w.left, 90, "89,5 s ainda mostra 90");
        assert!(!w.tick(t0 + Duration::from_secs(89)));
        assert_eq!(w.left, 1);
        assert!(w.tick(t0 + Duration::from_secs(90)));
        assert_eq!(w.left, 0);
        assert!(w.tick(t0 + Duration::from_secs(500)), "passou do fim");
    }

    #[test]
    fn tentativas_demais_bloqueiam_o_entrar_ate_a_contagem_zerar() {
        let mut a = app(login());
        let preenche = |a: &mut App| {
            let _ = a.update(Msg::Username("ana".into()));
            let _ = a.update(Msg::Password(Secret("x".into())));
        };
        fn form(a: &mut App) -> &mut LoginForm {
            match &mut a.screen {
                Screen::Login(f) => f,
                _ => panic!("fora do login"),
            }
        }
        preenche(&mut a);
        let _ = a.update(Msg::LoginDone(Err(Error::TooManyAttempts(90))));
        let wait = form(&mut a).wait.expect("sem contagem");
        assert_eq!(
            form(&mut a).error.as_deref(),
            Some("Muitas tentativas. Tente de novo em 2 min.")
        );
        // Bloqueado, o Entrar não envia.
        let _ = a.update(Msg::LoginSubmit);
        assert!(!form(&mut a).busy);
        // A contagem desce, e a unidade troca de min pra s em 60.
        let _ = a.update(Msg::Clock(wait.until - Duration::from_secs(60)));
        assert_eq!(
            form(&mut a).error.as_deref(),
            Some("Muitas tentativas. Tente de novo em 60 s.")
        );
        let _ = a.update(Msg::Clock(wait.until - Duration::from_secs(5)));
        assert_eq!(
            form(&mut a).error.as_deref(),
            Some("Muitas tentativas. Tente de novo em 5 s.")
        );
        // No zero o aviso some e o Entrar volta.
        let _ = a.update(Msg::Clock(wait.until));
        assert!(form(&mut a).wait.is_none() && form(&mut a).error.is_none());
        let _ = a.update(Msg::LoginSubmit);
        assert!(form(&mut a).busy);
        // Erro comum não cria contagem.
        let _ = a.update(Msg::LoginDone(Err(Error::BadCredentials)));
        assert!(form(&mut a).wait.is_none());
    }

    #[test]
    fn olho_mostra_e_esconde_a_senha_so_no_login() {
        let mut a = app(login());
        let mostra = |a: &App| matches!(&a.screen, Screen::Login(f) if f.show);
        assert!(!mostra(&a), "abre escondida");
        let _ = a.update(Msg::ShowPassword);
        assert!(mostra(&a));
        let _ = a.update(Msg::ShowPassword);
        assert!(!mostra(&a));
        let mut fora = app(Screen::Connecting);
        let _ = fora.update(Msg::ShowPassword);
        assert!(matches!(fora.screen, Screen::Connecting));
    }

    #[test]
    fn sessao_vencida_volta_pro_login_com_aviso() {
        let mut a = main_app();
        let _ = a.update(Msg::Presence(Err(Error::Unauthorized)));
        let Screen::Login(f) = &a.screen else {
            panic!()
        };
        assert_eq!(
            f.error.as_deref(),
            Some("Sua sessão expirou. Entre de novo.")
        );
    }

    #[test]
    fn falha_de_presenca_mantem_a_lista_e_avisa_depois_de_tres() {
        let mut a = main_app();
        let lista = Presence::from([("call".to_owned(), vec![])]);
        let _ = a.update(Msg::Presence(Ok((lista, vec![]))));
        for _ in 0..FALHAS_ATE_AVISAR {
            let _ = a.update(Msg::PollIf(None));
            let _ = a.update(Msg::Presence(Err(Error::Offline)));
        }
        let m = main_of(&mut a);
        assert!(m.presence.contains_key("call"));
        assert_eq!(m.failures, FALHAS_ATE_AVISAR);
        let _ = a.update(Msg::Presence(Ok((Presence::new(), vec![]))));
        assert_eq!(main_of(&mut a).failures, 0);
    }

    #[test]
    fn presenca_para_com_janela_minimizada_e_nao_sobrepoe() {
        let mut a = main_app();
        let _ = a.update(Msg::Presence(Ok((Presence::new(), vec![]))));
        let _ = a.update(Msg::PollIf(Some(true)));
        assert!(!main_of(&mut a).polling);
        let _ = a.update(Msg::PollIf(Some(false)));
        assert!(main_of(&mut a).polling);
        let _ = a.update(Msg::PollIf(None));
        assert!(main_of(&mut a).polling);
    }

    #[test]
    fn arrastar_respeita_os_limites() {
        let mut a = main_app();
        let _ = a.update(Msg::DragMove(50.0));
        assert_eq!(a.config.sidebar_width, SIDEBAR_MIN);
        let _ = a.update(Msg::DragMove(5000.0));
        assert_eq!(a.config.sidebar_width, SIDEBAR_MAX);
    }

    #[test]
    fn avatar_baixa_uma_vez_e_so_de_quem_aparece() {
        let mut a = main_app();
        let m = main_of(&mut a);
        m.avatar_paths
            .insert("Opedro".into(), "/api/avatars/1?v=a".into());
        m.avatar_paths
            .insert("ninguem".into(), "/api/avatars/2?v=b".into());
        let _ = m.fetch_avatars();
        assert_eq!(
            m.requested,
            HashSet::from(["/api/avatars/1?v=a".to_owned()])
        );
        let _ = m.fetch_avatars();
        assert_eq!(m.requested.len(), 1);
    }

    #[test]
    fn botao_de_membros_alterna_e_grava() {
        let mut a = main_app();
        assert!(a.config.members_open);
        let antes = saves();
        let _ = a.update(Msg::ToggleMembers);
        assert!(!a.config.members_open);
        assert!(!main_of(&mut a).members_open);
        assert_eq!(saves(), antes + 1);
        let _ = a.update(Msg::ToggleMembers);
        assert!(a.config.members_open);
        assert!(main_of(&mut a).members_open);
    }

    #[test]
    fn membros_agrupam_online_e_offline_em_ordem() {
        let mut a = main_app();
        let fala = |n: &str| Participant {
            identity: format!("{n}__1"),
            name: n.into(),
            muted: false,
            camera: false,
            screen_share: false,
        };
        let membro = |n: &str| Member {
            id: 0,
            username: n.into(),
            avatar_url: None,
        };
        let _ = a.update(Msg::Members(Ok(vec![
            membro("zé"),
            membro("Bruno"),
            membro("ana"),
        ])));
        let Screen::Main(m) = &mut a.screen else {
            panic!()
        };
        m.presence = Presence::from([("call".to_owned(), vec![fala("zé")])]);
        m.online = HashSet::from(["Bruno".to_owned()]);
        let (online, offline) = members::groups(m);
        // O próprio usuário e quem está em voz contam como online.
        assert_eq!(online, ["Bruno", "Opedro", "zé"]);
        assert_eq!(offline, ["ana"]);
    }

    #[test]
    fn avatar_de_membro_so_baixa_com_a_lista_aberta() {
        let mut a = main_app();
        let m = main_of(&mut a);
        m.members = vec![Member {
            id: 9,
            username: "Ana".into(),
            avatar_url: None,
        }];
        m.avatar_paths
            .insert("Ana".into(), "/api/avatars/9?v=a".into());
        m.members_open = false;
        let _ = m.fetch_avatars();
        assert!(m.requested.is_empty());
        m.members_open = true;
        let _ = m.fetch_avatars();
        assert_eq!(m.requested.len(), 1);
    }

    #[test]
    fn senha_nao_aparece_no_debug_da_mensagem() {
        let msg = Msg::Password(Secret("hunter2".into()));
        assert!(!format!("{msg:?}").contains("hunter2"));
    }

    fn canal(id: i64, name: &str, kind: ChannelKind) -> Channel {
        Channel {
            id,
            name: name.into(),
            slug: name.to_lowercase(),
            kind,
        }
    }

    /// Principal com dois canais de voz e um de texto, sem call.
    fn voice_app() -> App {
        let mut a = main_app();
        main_of(&mut a).channels = vec![
            canal(1, "Geral", ChannelKind::Text),
            canal(2, "Call", ChannelKind::Voice),
            canal(3, "Jogando", ChannelKind::Voice),
        ];
        a
    }

    fn call_of(a: &mut App) -> &mut ActiveCall {
        main_of(a).call.as_mut().expect("sem call")
    }

    fn call_id(a: &mut App) -> u64 {
        call_of(a).id
    }

    /// Entra em "call" e simula o que o `Call::join` mandaria, sem tocar no contrato.
    fn in_call(names: &[&str]) -> App {
        let mut a = voice_app();
        let _ = a.update(Msg::JoinChannel("call".into()));
        let id = call_id(&mut a);
        let _ = a.update(Msg::CallEvent(id, call::Event::Connected));
        let list = names.iter().map(|n| voice::test_live(n, false)).collect();
        let _ = a.update(Msg::CallEvent(id, call::Event::Participants(list)));
        a
    }

    /// Reiniciou pra atualizar no meio da call: a versão nova entra nela quando os canais
    /// chegam, uma vez só. Sem o `--rejoin`, abre fora de call.
    #[test]
    fn depois_de_atualizar_volta_pra_call() {
        let canais = || vec![canal(2, "Call", ChannelKind::Voice)];
        let mut a = main_app();
        main_of(&mut a).pending = Some(Pending::Join("call".into()));
        let _ = a.update(Msg::Channels(Ok(canais())));
        assert_eq!(call_of(&mut a).slug, "call");
        assert!(main_of(&mut a).pending.is_none());

        let mut a = main_app();
        let _ = a.update(Msg::Channels(Ok(canais())));
        assert!(main_of(&mut a).call.is_none());
    }

    fn chimes() -> Vec<Effect> {
        CHIMES.with(|c| c.take())
    }

    #[test]
    fn som_de_abertura_so_na_primeira_janela_do_dia() {
        assert!(should_greet(None, "2026-11-18"));
        assert!(should_greet(Some("2026-11-17"), "2026-11-18"));
        assert!(!should_greet(Some("2026-11-18"), "2026-11-18"));

        // Boot em segundo plano: os canais chegam sem janela e não toca.
        let mut a = main_app();
        a.window = None;
        chimes();
        let _ = a.update(Msg::Channels(Ok(Vec::new())));
        assert!(chimes().is_empty() && a.config.greeted_on.is_none());

        // Abre a janela: busca os canais de novo e toca, uma vez no dia.
        let _ = a.update(Msg::Show);
        let antes = saves();
        let _ = a.update(Msg::Channels(Ok(Vec::new())));
        assert_eq!(chimes(), [Effect::Hello]);
        assert_eq!(saves(), antes + 1);
        let hoje = chrono::Local::now().format("%Y-%m-%d").to_string();
        assert_eq!(a.config.greeted_on.as_deref(), Some(hoje.as_str()));
        let _ = a.update(Msg::Channels(Ok(Vec::new())));
        assert!(chimes().is_empty());
    }

    fn tecla(key: &str, modifiers: keyboard::Modifiers, repeat: bool) -> Option<Msg> {
        let key = Key::Character(key.into());
        keys(keyboard::Event::KeyPressed {
            key: key.clone(),
            modified_key: key,
            physical_key: keyboard::key::Physical::Unidentified(
                keyboard::key::NativeCode::Unidentified,
            ),
            location: keyboard::Location::Standard,
            modifiers,
            text: None,
            repeat,
        })
    }

    #[test]
    fn atalhos_de_teclado() {
        use keyboard::Modifiers as M;
        let ctrl_shift = M::CTRL | M::SHIFT;
        assert!(matches!(
            tecla("m", ctrl_shift, false),
            Some(Msg::ToggleMic)
        ));
        assert!(matches!(
            tecla("D", ctrl_shift, false),
            Some(Msg::ToggleDeafen)
        ));
        assert!(matches!(
            tecla("f", M::empty(), false),
            Some(Msg::ToggleFullscreen)
        ));
        assert!(matches!(
            tecla("V", ctrl_shift, false),
            Some(Msg::ToggleCamera)
        ));
        assert!(tecla("v", ctrl_shift, true).is_none(), "tecla segurada");
        assert!(tecla("v", M::CTRL, false).is_none(), "falta o Shift");
        assert!(tecla("m", M::CTRL, false).is_none(), "falta o Shift");
        assert!(tecla("f", M::CTRL, false).is_none(), "F com modificador");
        assert!(tecla("m", M::empty(), false).is_none(), "M solto");
        assert!(tecla("m", ctrl_shift, true).is_none(), "tecla segurada");
        assert!(tecla("f", M::empty(), true).is_none(), "tecla segurada");
    }

    /// A própria câmera ligada atualiza o tile local: antes o relógio só andava com a câmera
    /// de outra pessoa, e a prévia minha ficava congelada no primeiro quadro.
    #[test]
    fn camera_propria_ligada_liga_o_relogio_e_o_botao_acende() {
        let mut a = in_call(&["Ana"]);
        let id = call_id(&mut a);
        let mut eu = voice::test_live("Opedro", false);
        eu.is_local = true;
        eu.camera = true;
        let _ = a.update(Msg::CallEvent(id, call::Event::Participants(vec![eu])));
        assert!(call_of(&mut a).camera_clock(), "câmera minha sem relógio");

        assert_eq!(call_of(&mut a).camera, crate::camera::State::Off);
        let _ = a.update(Msg::CallEvent(
            id,
            call::Event::Camera(crate::camera::State::On),
        ));
        assert_eq!(call_of(&mut a).camera, crate::camera::State::On);
        let _ = a.update(Msg::CallEvent(
            id,
            call::Event::Camera(crate::camera::State::Failed),
        ));
        assert_eq!(call_of(&mut a).camera, crate::camera::State::Failed);
    }

    /// Sem a call conectada (o motor ainda abre) o botão e o atalho não fazem nada, e fora
    /// da tela principal o atalho também não.
    #[test]
    fn ligar_a_camera_sem_call_conectada_nao_faz_nada() {
        let mut a = in_call(&["Ana"]);
        let _ = a.update(Msg::ToggleCamera);
        assert_eq!(call_of(&mut a).camera, crate::camera::State::Off);
        let mut fora = app(form());
        let _ = fora.update(Msg::ToggleCamera);
    }

    #[test]
    fn camera_e_fundo_escolhidos_ficam_na_config() {
        use crate::camera::Background;
        let mut a = main_app();
        let _ = a.update(Msg::CameraDevice(Some("Webcam USB".into())));
        let _ = a.update(Msg::CameraBackground(Background::Desfoque));
        assert_eq!(a.config.camera.as_deref(), Some("Webcam USB"));
        assert_eq!(a.config.camera_background, Background::Desfoque);
        let _ = a.update(Msg::CameraDevice(None));
        assert_eq!(a.config.camera, None);
    }

    /// O botão da câmera fica na barra, inteiro, entre o dos fones e o da transmissão.
    #[test]
    fn botao_da_camera_cabe_na_barra() {
        let mut a = in_call(&["Ana"]);
        let id = call_id(&mut a);
        let mut ui = simulador(&a);
        let camera = ui
            .find(iced::widget::Id::new("camera"))
            .expect("botão da câmera")
            .bounds();
        let janela = iced::Rectangle::new(iced::Point::ORIGIN, iced::Size::new(1200.0, 760.0));
        assert!(camera.is_within(&janela), "fora da janela: {camera:?}");
        assert_eq!((camera.width, camera.height), (46.0, 46.0));
        let sair = ui.find("Sair").expect("Sair").bounds();
        assert!(camera.x + camera.width < sair.x, "câmera depois do Sair");
        let _ = id;
    }

    /// Na janela mínima com a lista de membros aberta, os 7 botões, a seta da transmissão e o
    /// de sair cabem no palco: com 46 cada, o "Chamar pessoas" e o "Sair" sumiam espremidos.
    #[test]
    fn barra_inteira_cabe_no_palco_da_janela_minima() {
        let mut a = in_call(&["Ana"]);
        let id = call_id(&mut a);
        call_of(&mut a).share = crate::share::State::Live;
        assert!(a.config.members_open);
        main_of(&mut a).members = vec![Member {
            id: 1,
            username: "Ana".into(),
            avatar_url: None,
        }];
        let janela = iced::Size::new(860.0, 560.0);
        let palco_fim = janela.width - 240.0;
        let mut ui = iced_test::simulator::Simulator::with_size(
            iced::Settings {
                fonts: theme::FONTS.map(Into::into).to_vec(),
                default_font: theme::BODY,
                ..iced::Settings::default()
            },
            janela,
            a.view(),
        );
        let caixa = |ui: &mut iced_test::simulator::Simulator<'_, Msg>, id: &'static str| {
            ui.find(iced::widget::Id::new(id))
                .unwrap_or_else(|_| panic!("{id}"))
                .bounds()
        };
        let camera = caixa(&mut ui, "camera");
        let chamar = caixa(&mut ui, "chamar");
        let sair = caixa(&mut ui, "sair");
        assert!(
            sair.x + sair.width <= palco_fim,
            "o sair {sair:?} passa do palco, que acaba em {palco_fim}"
        );
        assert!(
            chamar.x + chamar.width <= sair.x,
            "chamar {chamar:?} cobre o sair"
        );
        // Sem lugar, a linha espreme os últimos até largura zero em vez de passar da borda.
        for b in [camera, chamar, sair] {
            assert!(b.width >= 30.0, "botão espremido: {b:?}");
        }
        let _ = id;
    }

    #[test]
    fn aba_camera_lista_as_cameras_e_os_fundos() {
        let mut a = main_app();
        let _ = a.update(Msg::OpenSettings(Tab::Camera));
        let _ = a.update(Msg::CameraDevices(vec!["Webcam USB".into()]));
        a.config.camera = Some("Webcam USB".into());
        let mut ui = simulador(&a);
        for texto in ["Câmera", "Fundo", "Nenhum", "Desfoque", "Mesa", "Natureza"] {
            assert!(ui.find(texto).is_ok(), "falta {texto:?} na aba");
        }
    }

    #[test]
    fn f_alterna_a_tela_cheia_so_com_transmissao_assistida() {
        let mut a = in_call(&["Ana"]);
        let _ = a.update(Msg::ToggleFullscreen);
        assert_eq!(call_of(&mut a).view, voice::View::Tile, "sem assistir");
        call_of(&mut a).watching = Some("Ana__1".into());
        let _ = a.update(Msg::ToggleFullscreen);
        assert!(call_of(&mut a).fullscreen());
        let _ = a.update(Msg::ToggleFullscreen);
        assert_eq!(call_of(&mut a).view, voice::View::Focus);
        // Configurações por cima: a tecla não mexe no palco.
        main_of(&mut a).settings = Some(Tab::About);
        let _ = a.update(Msg::ToggleFullscreen);
        assert_eq!(call_of(&mut a).view, voice::View::Focus);
    }

    #[test]
    fn atalho_de_mic_e_fone_so_logado() {
        let mut a = app(login());
        let _ = a.update(Msg::ToggleMic);
        let _ = a.update(Msg::ToggleDeafen);
        assert!(!a.config.mic_muted && !a.config.deafened);
        let mut a = main_app();
        let _ = a.update(Msg::ToggleMic);
        assert!(a.config.mic_muted);
    }

    /// O F digitado no chat é do editor: o iced marca o evento como capturado e o
    /// `keyboard::listen` não entrega. Sem foco no campo, o evento passa.
    #[test]
    fn f_digitado_no_chat_nao_chega_no_atalho() {
        use iced::{Point, Settings, Size};
        use iced_test::simulator::{Simulator, click};

        let mut a = voice_app();
        let _ = a.update(Msg::Chat(1, chat::Msg::Open));
        let settings = Settings {
            fonts: theme::FONTS.map(Into::into).to_vec(),
            default_font: theme::BODY,
            ..Settings::default()
        };
        let mut ui = Simulator::with_size(settings, Size::new(1200.0, 760.0), a.view());
        assert_eq!(ui.typewrite("f"), event::Status::Ignored, "campo sem foco");
        ui.point_at(Point::new(700.0, 725.0));
        let _ = ui.simulate(click());
        assert_eq!(ui.typewrite("f"), event::Status::Captured, "campo com foco");
    }

    fn simulador(a: &App) -> iced_test::simulator::Simulator<'_, Msg> {
        let settings = iced::Settings {
            fonts: theme::FONTS.map(Into::into).to_vec(),
            default_font: theme::BODY,
            ..iced::Settings::default()
        };
        iced_test::simulator::Simulator::with_size(
            settings,
            iced::Size::new(1200.0, 760.0),
            a.view(),
        )
    }

    /// Na sidebar, o mudo da pessoa encosta à esquerda dos selos. Antes ficava por cima e
    /// cobria o LIVE de quem transmite. Mutada, o botão fica fixo, sem precisar de hover.
    #[test]
    fn mudo_da_sidebar_nao_cobre_o_live() {
        use iced_test::selector::Candidate;

        let mut a = in_call(&["Ana"]);
        let id = call_id(&mut a);
        let mut ana = voice::test_live("Ana", false);
        ana.screen_share = true;
        ana.camera = true;
        ana.muted = true;
        let _ = a.update(Msg::CallEvent(id, call::Event::Participants(vec![ana])));
        let _ = a.update(Msg::MutePerson("Ana".into()));
        let largura = a.config.sidebar_width;
        let mut ui = simulador(&a);
        let live = ui
            .find(move |c: Candidate<'_>| match c {
                Candidate::Text {
                    content: "LIVE",
                    bounds,
                    ..
                } if bounds.x < largura => Some(bounds),
                _ => None,
            })
            .expect("LIVE na sidebar");
        let mudo = ui
            .find(iced::widget::Id::from("mudo-Ana".to_owned()))
            .expect("mudo da Ana")
            .bounds();
        assert!(
            mudo.x + mudo.width <= live.x,
            "o mudo {mudo:?} cobre o LIVE {live:?}"
        );
    }

    /// A aba Aparência guarda as três escolhas na hora, e o tema vale no mesmo quadro.
    #[test]
    fn aparencia_troca_na_hora() {
        let mut a = in_call(&["Ana"]);
        let escuro = theme::fg();
        let _ = a.update(Msg::OpenSettings(Tab::Appearance));
        let mut ui = simulador(&a);
        assert!(ui.find("Tema").is_ok(), "aba sem o campo de tema");
        drop(ui);

        let _ = a.update(Msg::SetTheme(ThemeMode::Light));
        let _ = a.update(Msg::SetRing(RingStyle::Cut));
        let _ = a.update(Msg::SetTileBg(TileBg::Gradient));
        assert_eq!(
            (a.config.theme, a.config.ring, a.config.tile_bg),
            (ThemeMode::Light, RingStyle::Cut, TileBg::Gradient)
        );
        let ui = simulador(&a);
        drop(ui);
        assert_ne!(theme::fg(), escuro, "o view não trocou a paleta");
        let mut ui = simulador(&a);
        assert!(ui.find("Tema").is_ok(), "aba sumiu");
        drop(ui);

        let _ = a.update(Msg::SetTheme(ThemeMode::Dark));
        drop(simulador(&a));
        assert_eq!(theme::fg(), escuro);
    }

    /// O anel contínuo é uma borda só; o recortado deixa os cantos vazios. O degradê só existe
    /// com a opção ligada.
    #[test]
    fn anel_e_degrade_seguem_a_config() {
        let mut a = in_call(&["Ana"]);
        let achou = |a: &App, id: &str| {
            simulador(a)
                .find(iced::widget::Id::from(id.to_owned()))
                .is_ok()
        };
        assert!(achou(&a, "anel"));
        assert!(!achou(&a, "anel-topo"));
        assert!(!achou(&a, "tile-degrade"));

        let _ = a.update(Msg::SetRing(RingStyle::Cut));
        let _ = a.update(Msg::SetTileBg(TileBg::Gradient));
        assert!(!achou(&a, "anel"));
        assert!(achou(&a, "anel-topo"));
        assert!(achou(&a, "tile-degrade"));

        let mut ui = simulador(&a);
        let topo = ui
            .find(iced::widget::Id::from("anel-topo".to_owned()))
            .expect("topo do anel")
            .bounds();
        let degrade = ui
            .find(iced::widget::Id::from("tile-degrade".to_owned()))
            .expect("degradê")
            .bounds();
        assert!(topo.width < degrade.width, "o anel recortado cobre o canto");
    }

    /// Assistindo, o Parar fica na pílula da tela cheia e do mudo. Solto, sem fundo, sumia
    /// em cima do vídeo.
    #[test]
    fn parar_assistindo_fica_na_pilula() {
        let mut a = in_call(&["Carla"]);
        let id = call_id(&mut a);
        let mut carla = voice::test_live("Carla", false);
        carla.screen_share = true;
        let _ = a.update(Msg::CallEvent(id, call::Event::Participants(vec![carla])));
        let _ = a.update(Msg::Watch(Some("Carla__1".into())));
        let mut ui = simulador(&a);
        let pilula = ui
            .find(iced::widget::Id::new("ferramentas-assistindo"))
            .expect("pílula do canto")
            .bounds();
        let parar = ui.find("Parar").expect("Parar").bounds();
        assert!(
            parar.is_within(&pilula),
            "o Parar {parar:?} fica fora da pílula {pilula:?}"
        );
    }

    fn chamado(channel: &str) -> Msg {
        Msg::Notified(Live::Event(NotifyEvent::Call {
            caller: "Ana".into(),
            channel: channel.into(),
            at: String::new(),
        }))
    }

    fn mencao(channel_id: i64) -> Msg {
        Msg::Notified(Live::Event(NotifyEvent::Mention {
            author: "Bia".into(),
            channel_id,
            channel_name: "Geral".into(),
            excerpt: "oi @Opedro".into(),
            at: String::new(),
        }))
    }

    #[test]
    fn notificacao_toca_e_pula_o_que_ja_esta_na_tela() {
        let mut a = in_call(&["Ana"]);
        chimes();
        let _ = a.update(chamado("call"));
        assert!(chimes().is_empty(), "já está nessa call");
        let _ = a.update(chamado("jogando"));
        assert_eq!(chimes(), [Effect::Notify]);

        let _ = a.update(Msg::Chat(1, chat::Msg::Open));
        let _ = a.update(mencao(1));
        assert!(chimes().is_empty(), "chat aberto com foco");
        let _ = a.update(Msg::Focus(false));
        let _ = a.update(mencao(1));
        assert_eq!(chimes(), [Effect::Notify], "janela sem foco");
        let _ = a.update(Msg::Focus(true));
        let _ = a.update(mencao(7));
        assert_eq!(chimes(), [Effect::Notify], "outro canal");
    }

    #[test]
    fn pilula_conta_mencao_por_canal_e_zera_ao_abrir() {
        let mut a = in_call(&["Ana"]);
        let conta = |a: &mut App, id| main_of(a).mentions.get(&id).copied().unwrap_or(0);
        let _ = a.update(mencao(1));
        let _ = a.update(mencao(1));
        let _ = a.update(mencao(7));
        assert_eq!((conta(&mut a, 1), conta(&mut a, 7)), (2, 1));
        let _ = a.update(Msg::Chat(1, chat::Msg::Open));
        assert_eq!(conta(&mut a, 1), 0, "abrir zera");
        assert_eq!(conta(&mut a, 7), 1, "o outro fica");
        // Aberto e com foco: já está vendo, não conta.
        let _ = a.update(mencao(1));
        assert_eq!(conta(&mut a, 1), 0);
        // Aberto sem foco: conta, e voltar o foco zera.
        let _ = a.update(Msg::Focus(false));
        let _ = a.update(mencao(1));
        assert_eq!(conta(&mut a, 1), 1);
        let _ = a.update(Msg::Focus(true));
        assert_eq!(conta(&mut a, 1), 0);
        // Janela fechada em segundo plano: conta.
        let _ = a.update(Msg::Chat(1, chat::Msg::Close));
        a.window = None;
        let _ = a.update(mencao(1));
        assert_eq!(conta(&mut a, 1), 1);
    }

    #[test]
    fn ponto_da_bandeja_espera_o_foco_e_nao_incomodar_cala() {
        let mut a = in_call(&["Ana"]);
        chimes();
        let _ = a.update(Msg::Focus(true));
        let _ = a.update(mencao(7));
        assert!(!a.tray_state().unseen, "janela com foco: a pessoa viu");
        let _ = a.update(Msg::Focus(false));
        let _ = a.update(chamado("jogando"));
        assert!(!a.tray_state().unseen, "chamado não marca");
        let _ = a.update(mencao(7));
        assert!(a.tray_state().unseen);
        let _ = a.update(Msg::Focus(true));
        assert!(!a.tray_state().unseen, "a janela ganhou foco");
        assert_eq!(chimes(), [Effect::Notify; 3]);

        let _ = a.update(Msg::Tray(TrayEvent::Quiet));
        let ate = a.tray_state().quiet.expect("ligou");
        assert!(ate > chrono::Local::now() + chrono::TimeDelta::minutes(59));
        let _ = a.update(Msg::Focus(false));
        let _ = a.update(chamado("jogando"));
        let _ = a.update(mencao(7));
        assert!(chimes().is_empty(), "nem som nem notificação");
        assert!(a.tray_state().unseen, "o ponto vale no silêncio");
        let _ = a.update(Msg::QuietTick);
        assert_eq!(a.tray_state().quiet, Some(ate), "a hora não passou");

        main_of(&mut a).quiet = Some(chrono::Local::now() - chrono::TimeDelta::seconds(1));
        let _ = a.update(mencao(7));
        assert_eq!(
            chimes(),
            [Effect::Notify],
            "passou da hora, antes do relógio"
        );
        let _ = a.update(Msg::QuietTick);
        assert!(a.tray_state().quiet.is_none(), "o menu volta");
        let _ = a.update(Msg::Tray(TrayEvent::Quiet));
        let _ = a.update(Msg::Tray(TrayEvent::Quiet));
        assert!(
            a.tray_state().quiet.is_none(),
            "o segundo clique desliga antes"
        );
    }

    #[test]
    fn menu_da_bandeja_segue_o_mic_e_sai_da_call() {
        let a = voice_app();
        assert_eq!(a.tray_state().mic_muted, None, "fora de call");
        let mut a = in_call(&["Ana"]);
        let muted = a.config.mic_muted;
        assert_eq!(a.tray_state().mic_muted, Some(muted));
        let _ = a.update(Msg::Tray(TrayEvent::ToggleMic));
        assert_eq!(a.config.mic_muted, !muted, "o mesmo estado do botão");
        assert_eq!(a.tray_state().mic_muted, Some(!muted));
        let _ = a.update(Msg::Tray(TrayEvent::Leave));
        assert!(main_of(&mut a).call.is_none());
        assert_eq!(a.tray_state().mic_muted, None);
    }

    #[test]
    fn clique_na_notificacao_entra_na_call_ou_abre_o_chat() {
        // Janela aberta: faz na hora, e as configurações saem da frente.
        let mut a = voice_app();
        main_of(&mut a).settings = Some(Tab::About);
        let _ = a.update(Msg::NotifyClosed(Pending::Join("call".into()), true));
        assert_eq!(call_of(&mut a).slug, "call");
        assert!(main_of(&mut a).settings.is_none());
        let _ = a.update(Msg::NotifyClosed(Pending::Chat(1), true));
        assert_eq!(main_of(&mut a).chat.as_ref().map(|c| c.channel), Some(1));

        // Fechou sem clique: nada.
        let mut a = voice_app();
        let _ = a.update(Msg::NotifyClosed(Pending::Join("call".into()), false));
        assert!(main_of(&mut a).call.is_none());

        // Sem janela: abre ela e espera a lista nova de canais.
        let mut a = voice_app();
        a.window = None;
        let _ = a.update(Msg::NotifyClosed(Pending::Join("jogando".into()), true));
        assert!(a.window.is_some());
        assert!(main_of(&mut a).call.is_none());
        let canais = main_of(&mut a).channels.clone();
        let _ = a.update(Msg::Channels(Ok(canais)));
        assert_eq!(call_of(&mut a).slug, "jogando");
    }

    #[test]
    fn sem_bandeja_o_x_sai_do_app() {
        let mut a = in_call(&["Ana"]);
        let id = a.window.expect("teste com janela");
        let _ = a.update(Msg::Tray(TrayEvent::Missing));
        assert!(!main_of(&mut a).tray);
        // Sai do processo (`iced::exit`): não passa pelo fechar só a janela, que tira a call.
        let _ = a.update(Msg::CloseRequested(id));
        assert!(main_of(&mut a).call.is_some());

        let _ = a.update(Msg::Tray(TrayEvent::Shown));
        assert!(main_of(&mut a).tray);
        let _ = a.update(Msg::CloseRequested(id));
        assert!(main_of(&mut a).call.is_none(), "fecha só a janela");
    }

    #[test]
    fn interruptores_de_notificacao_e_autostart_gravam() {
        let mut a = main_app();
        let antes = saves();
        let _ = a.update(Msg::Notifications(false));
        let _ = a.update(Msg::Autostart(false));
        assert!(!a.config.notifications && !a.config.autostart);
        assert_eq!(saves(), antes + 2);
    }

    #[test]
    fn clicar_no_canal_de_voz_entra_sem_tela_previa() {
        let mut a = voice_app();
        a.config.mic_muted = true;
        let _ = a.update(Msg::JoinChannel("call".into()));
        let c = call_of(&mut a);
        assert_eq!(
            (c.slug.as_str(), c.status),
            ("call", voice::Status::Connecting)
        );
        assert!(a.config.mic_muted, "o mic segue o estado salvo");
    }

    #[test]
    fn canal_de_texto_ou_desconhecido_nao_entra() {
        let mut a = voice_app();
        let _ = a.update(Msg::JoinChannel("geral".into()));
        let _ = a.update(Msg::JoinChannel("nao-existe".into()));
        assert!(main_of(&mut a).call.is_none());
    }

    #[test]
    fn home_lista_so_voz_com_gente_sem_repetir_quem_tem_sessao_fantasma() {
        let mut a = voice_app();
        let pessoa = |name: &str| Participant {
            identity: format!("{name}__1"),
            name: name.into(),
            muted: false,
            camera: false,
            screen_share: false,
        };
        main_of(&mut a).presence = Presence::from([
            (
                "call".to_owned(),
                vec![pessoa("Ana"), pessoa("Bruno"), pessoa("Ana")],
            ),
            ("jogando".to_owned(), vec![]),
            // Chave de canal de texto não vira cartão.
            ("geral".to_owned(), vec![pessoa("Carla")]),
        ]);
        let m = main_of(&mut a);
        let live = screens::live_voice(m);
        assert_eq!(live.len(), 1);
        let (canal, quem) = &live[0];
        assert_eq!(canal.slug, "call");
        let nomes: Vec<_> = quem.iter().map(|p| p.display_name()).collect();
        assert_eq!(nomes, ["Ana", "Bruno"]);
        m.presence.clear();
        assert!(
            screens::live_voice(m).is_empty(),
            "sem ninguém, volta o texto"
        );
    }

    #[test]
    fn entrar_numa_call_guarda_o_canal_pro_voltar_pra() {
        let mut a = voice_app();
        assert_eq!(a.config.last_voice, None);
        let _ = a.update(Msg::JoinChannel("geral".into()));
        assert_eq!(a.config.last_voice, None, "texto não conta");
        let _ = a.update(Msg::JoinChannel("call".into()));
        assert_eq!(a.config.last_voice.as_deref(), Some("call"));
        let _ = a.update(Msg::JoinChannel("jogando".into()));
        assert_eq!(a.config.last_voice.as_deref(), Some("jogando"));
        // Sair não apaga: é o que a home oferece depois.
        let _ = a.update(Msg::Leave);
        assert_eq!(a.config.last_voice.as_deref(), Some("jogando"));
    }

    #[test]
    fn desistir_de_reconectar_oferece_tentar_de_novo_e_o_x_dispensa_o_aviso() {
        let mut a = in_call(&["Ana"]);
        let id = call_id(&mut a);
        let _ = a.update(Msg::CallEvent(id, call::Event::Ended(End::GaveUp)));
        let m = main_of(&mut a);
        assert!(m.call.is_none() && m.notice.is_some());
        assert_eq!(m.notice_retry.as_deref(), Some("call"));
        // Tentar de novo entra no mesmo canal e leva o aviso.
        let _ = a.update(Msg::JoinChannel("call".into()));
        let m = main_of(&mut a);
        assert!(m.notice.is_none() && m.notice_retry.is_none());
        assert_eq!(call_of(&mut a).slug, "call");

        // Outros avisos não oferecem; o X leva o aviso embora.
        let id = call_id(&mut a);
        let _ = a.update(Msg::CallEvent(id, call::Event::Ended(End::RoomClosed)));
        let m = main_of(&mut a);
        assert!(m.notice.is_some() && m.notice_retry.is_none());
        let _ = a.update(Msg::DismissNotice);
        assert!(main_of(&mut a).notice.is_none());
    }

    #[test]
    fn clicar_no_canal_atual_volta_pra_call_sem_reconectar() {
        let mut a = in_call(&["Ana"]);
        let id = call_id(&mut a);
        let _ = a.update(Msg::JoinChannel("call".into()));
        assert_eq!(call_id(&mut a), id);
        assert!(call_of(&mut a).live.is_some(), "a sala não foi zerada");
    }

    #[test]
    fn trocar_de_canal_sai_e_entra_no_novo_e_ignora_eventos_do_antigo() {
        let mut a = in_call(&["Ana"]);
        let antigo = call_id(&mut a);
        let _ = a.update(Msg::JoinChannel("jogando".into()));
        let novo = call_id(&mut a);
        assert_ne!(antigo, novo);
        assert_eq!(call_of(&mut a).slug, "jogando");
        assert!(call_of(&mut a).live.is_none());
        let _ = a.update(Msg::CallEvent(antigo, call::Event::Ended(End::Left)));
        let _ = a.update(Msg::EngineStarted(antigo, Err("velho".into())));
        assert_eq!(
            call_id(&mut a),
            novo,
            "o fim da call antiga não derruba a nova"
        );
    }

    #[test]
    fn sair_volta_pra_home_e_o_ended_atrasado_nao_faz_nada() {
        let mut a = in_call(&["Ana"]);
        let id = call_id(&mut a);
        let _ = a.update(Msg::Leave);
        assert!(main_of(&mut a).call.is_none());
        let _ = a.update(Msg::CallEvent(id, call::Event::Ended(End::Left)));
        assert!(main_of(&mut a).notice.is_none());
    }

    #[test]
    fn mudo_e_surdo_valem_com_e_sem_call() {
        for com_call in [false, true] {
            let mut a = if com_call {
                in_call(&["Ana"])
            } else {
                voice_app()
            };
            let _ = a.update(Msg::ToggleDeafen);
            assert!(a.config.deafened && a.config.mic_muted);
            let _ = a.update(Msg::ToggleMic);
            assert!(
                !a.config.deafened && !a.config.mic_muted,
                "desmutar tira o surdo"
            );
            let _ = a.update(Msg::ToggleMic);
            assert!(a.config.mic_muted);
            // Fone desligado, mic ligado, mic desligado.
            assert_eq!(chimes(), [Effect::Off, Effect::On, Effect::Off]);
        }
    }

    #[test]
    fn conectando_reconectando_e_conectado() {
        let mut a = in_call(&[]);
        let id = call_id(&mut a);
        assert_eq!(call_of(&mut a).status, voice::Status::Connected);
        let _ = a.update(Msg::CallEvent(id, call::Event::Reconnecting { attempt: 3 }));
        assert_eq!(call_of(&mut a).status, voice::Status::Reconnecting(3));
        let _ = a.update(Msg::CallEvent(id, call::Event::Connected));
        assert_eq!(call_of(&mut a).status, voice::Status::Connected);
    }

    #[test]
    fn ended_volta_pra_home_com_aviso_conforme_o_motivo() {
        for (end, aviso) in [
            (End::Left, None),
            (
                End::Duplicate,
                Some("Você entrou nessa call de outro lugar."),
            ),
            (End::Removed, Some("Você foi removido da call.")),
            (End::RoomClosed, Some("A sala foi fechada.")),
            (End::GaveUp, Some("Não foi possível reconectar à call.")),
        ] {
            let mut a = in_call(&["Ana"]);
            let id = call_id(&mut a);
            let _ = a.update(Msg::CallEvent(id, call::Event::Ended(end)));
            let m = main_of(&mut a);
            assert!(m.call.is_none(), "{end:?}");
            assert_eq!(m.notice.as_deref(), aviso, "{end:?}");
        }
    }

    #[test]
    fn sessao_vencida_na_call_usa_o_caminho_de_sessao_expirada() {
        let mut a = in_call(&["Ana"]);
        let id = call_id(&mut a);
        let _ = a.update(Msg::CallEvent(id, call::Event::Ended(End::Unauthorized)));
        let Screen::Login(f) = &a.screen else {
            panic!("não voltou pro login")
        };
        assert_eq!(
            f.error.as_deref(),
            Some("Sua sessão expirou. Entre de novo.")
        );
    }

    #[test]
    fn ended_com_a_janela_fechando_limpa_o_pedido() {
        let mut a = in_call(&["Ana"]);
        let id = call_id(&mut a);
        main_of(&mut a).closing = Some(Closing::Window(window::Id::unique()));
        let _ = a.update(Msg::CallEvent(id, call::Event::Ended(End::Left)));
        assert!(main_of(&mut a).closing.is_none());
    }

    #[test]
    fn fechar_a_janela_segue_sem_ela_e_reabrir_busca_tudo_de_novo() {
        let mut a = in_call(&["Ana"]);
        let id = a.window.expect("teste com janela");
        // Call que ainda abria o áudio não espera o `Ended`: sai junto com a janela.
        let _ = a.update(Msg::CloseRequested(id));
        assert!(main_of(&mut a).call.is_none());
        a.minimized = true;
        main_of(&mut a).full_window = true;
        main_of(&mut a).settings = Some(Tab::About);
        let _ = a.update(Msg::WindowClosed(window::Id::unique()));
        assert_eq!(a.window, Some(id), "outra janela não conta");
        let _ = a.update(Msg::WindowClosed(id));
        assert_eq!(a.window, None);
        assert!(!a.minimized);
        let m = main_of(&mut a);
        assert!(!m.full_window && m.settings.is_none() && m.chat.is_none());
        assert!(
            matches!(a.screen, Screen::Main(_)),
            "o processo segue logado"
        );

        let _ = a.update(Msg::Presence(Ok((Presence::new(), vec![]))));
        assert!(!main_of(&mut a).polling);
        let _ = a.update(Msg::Show);
        assert!(a.window.is_some_and(|novo| novo != id));
        assert!(main_of(&mut a).polling, "presença buscada de novo");
    }

    #[test]
    fn sem_janela_sessao_recusada_nao_abre_o_login() {
        let mut a = main_app();
        a.window = None;
        let _ = a.update(Msg::Presence(Err(Error::Unauthorized)));
        assert!(
            matches!(a.screen, Screen::Main(_)),
            "sai em vez de pedir senha"
        );

        let mut a = app(Screen::Connecting);
        a.window = None;
        let _ = a.update(Msg::Connected {
            server: "https://a.b".into(),
            cookie: Some(Secret("session=x".into())),
            result: Err(Error::Unauthorized),
        });
        assert!(matches!(a.screen, Screen::Connecting));
    }

    #[test]
    fn falha_do_motor_mostra_o_erro_e_volta_pra_home() {
        let mut a = voice_app();
        let _ = a.update(Msg::JoinChannel("call".into()));
        let id = call_id(&mut a);
        let _ = a.update(Msg::EngineStarted(id, Err("sem placa de som".into())));
        let m = main_of(&mut a);
        assert!(m.call.is_none());
        assert_eq!(
            m.notice.as_deref(),
            Some("Não foi possível abrir o áudio: sem placa de som")
        );
        let _ = a.update(Msg::JoinChannel("call".into()));
        assert!(main_of(&mut a).notice.is_none(), "entrar limpa o aviso");
    }

    #[test]
    fn sidebar_da_call_usa_a_sala_sem_nome_repetido_e_o_anel_segura_400_ms() {
        let mut a = voice_app();
        let _ = a.update(Msg::JoinChannel("call".into()));
        let id = call_id(&mut a);
        let antes = Instant::now();
        let falando = voice::test_live("Zé", true);
        let mut fantasma = voice::test_live("ana", false);
        fantasma.identity = "ana__2".into();
        let lista = vec![falando, voice::test_live("ana", false), fantasma];
        let _ = a.update(Msg::CallEvent(id, call::Event::Participants(lista)));
        let nomes: Vec<_> = call_of(&mut a)
            .live
            .iter()
            .flatten()
            .map(|l| l.name.clone())
            .collect();
        assert_eq!(nomes, ["ana", "Zé"]);
        assert!(call_of(&mut a).speaking("Zé"));

        let _ = a.update(Msg::Frame(antes + Duration::from_secs(5)));
        assert!(call_of(&mut a).speaking("Zé"), "falando não apaga sozinho");

        let lista = vec![
            voice::test_live("Zé", false),
            voice::test_live("ana", false),
        ];
        let _ = a.update(Msg::CallEvent(id, call::Event::Participants(lista)));
        let parou = Instant::now();
        let _ = a.update(Msg::Frame(parou + Duration::from_millis(300)));
        assert!(call_of(&mut a).speaking("Zé"));
        let _ = a.update(Msg::Frame(parou + Duration::from_secs(1)));
        assert!(!call_of(&mut a).speaking("Zé"));
    }

    #[test]
    fn espectadores_viram_nomes_na_ordem_e_sem_quem_saiu() {
        let mut a = in_call(&["Ana", "Bia", "Cai"]);
        let id = call_id(&mut a);
        assert!(call_of(&mut a).viewers_of("Ana__1").is_empty());
        let quem = vec![
            "Cai__1".to_owned(),
            "Zeca__1".to_owned(),
            "Bia__1".to_owned(),
        ];
        let _ = a.update(Msg::CallEvent(
            id,
            call::Event::Viewers(HashMap::from([("Ana__1".to_owned(), quem)])),
        ));
        assert_eq!(call_of(&mut a).viewers_of("Ana__1"), ["Cai", "Bia"]);
        assert!(call_of(&mut a).viewers_of("Bia__1").is_empty());
        let _ = a.update(Msg::CallEvent(id, call::Event::Viewers(HashMap::new())));
        assert!(call_of(&mut a).viewers_of("Ana__1").is_empty());
    }

    #[test]
    fn assistir_tela_cheia_e_volta_quando_a_pessoa_para() {
        let mut a = in_call(&["Ana"]);
        let id = call_id(&mut a);
        let transmitindo = |on| {
            let mut l = voice::test_live("Ana", false);
            l.screen_share = on;
            vec![l]
        };
        let _ = a.update(Msg::CallEvent(
            id,
            call::Event::Participants(transmitindo(true)),
        ));
        let _ = a.update(Msg::Watch(Some("Ana__1".into())));
        assert_eq!(call_of(&mut a).watching.as_deref(), Some("Ana__1"));
        assert_eq!(call_of(&mut a).view, voice::View::Tile, "começa no tile");

        let _ = a.update(Msg::FocusScreen);
        assert_eq!(call_of(&mut a).view, voice::View::Focus, "clique aumenta");
        let _ = a.update(Msg::FocusScreen);
        assert_eq!(
            call_of(&mut a).view,
            voice::View::Full,
            "dois cliques seguidos: tela cheia"
        );
        assert!(main_of(&mut a).full_window, "a janela segue a tela cheia");
        let _ = a.update(Msg::Escape);

        let _ = a.update(Msg::Fullscreen);
        assert!(main_of(&mut a).full_window, "a janela segue a tela cheia");
        let _ = a.update(Msg::Escape);
        assert_eq!(
            call_of(&mut a).view,
            voice::View::Focus,
            "Esc volta pro grande"
        );
        assert_eq!(
            call_of(&mut a).watching.as_deref(),
            Some("Ana__1"),
            "e segue assistindo"
        );
        assert!(!main_of(&mut a).full_window);

        let _ = a.update(Msg::Fullscreen);
        let _ = a.update(Msg::CallEvent(
            id,
            call::Event::Participants(transmitindo(false)),
        ));
        assert_eq!(call_of(&mut a).watching, None, "parou de transmitir");
        assert!(
            !main_of(&mut a).full_window,
            "a janela não fica presa em tela cheia"
        );
    }

    fn transmitindo(on: bool) -> Vec<call::Live> {
        let mut l = voice::test_live("Ana", false);
        l.screen_share = on;
        vec![l]
    }

    /// Assistindo a Ana, com a transmissão no ar.
    fn assistindo() -> (App, u64) {
        let mut a = in_call(&["Ana"]);
        let id = call_id(&mut a);
        let _ = a.update(Msg::CallEvent(
            id,
            call::Event::Participants(transmitindo(true)),
        ));
        let _ = a.update(Msg::Watch(Some("Ana__1".into())));
        (a, id)
    }

    #[test]
    fn atalho_do_modo_foco_e_do_teatro() {
        use keyboard::Modifiers as M;
        let ctrl_shift = M::CTRL | M::SHIFT;
        assert!(matches!(
            tecla("F", ctrl_shift, false),
            Some(Msg::ToggleFoco)
        ));
        assert!(tecla("f", ctrl_shift, true).is_none(), "tecla segurada");
        assert!(matches!(
            tecla("t", M::empty(), false),
            Some(Msg::ToggleTheater)
        ));
        assert!(tecla("t", M::CTRL, false).is_none(), "T com modificador");
    }

    #[test]
    fn modo_foco_nasce_desligado_marca_pessoas_e_aparece_na_faixa() {
        let mut a = in_call(&["Ana", "Bia"]);
        assert!(!call_of(&mut a).foco.on, "nasce desligado");
        assert!(simulador(&a).find("MODO FOCO").is_err(), "sem faixa");

        // Marcar com o foco desligado só guarda: ninguém é calado.
        let _ = a.update(Msg::FocoOuve("Ana".into()));
        assert!(!call_of(&mut a).foco.on);
        let _ = a.update(Msg::ToggleFoco);
        assert!(call_of(&mut a).foco.on);
        assert!(simulador(&a).find("MODO FOCO").is_ok());
        assert!(
            simulador(&a).find("você está ouvindo só Ana").is_ok(),
            "diz quem segue audível"
        );

        let _ = a.update(Msg::FocoOuve("Ana".into()));
        assert!(simulador(&a).find("você está ouvindo só ninguém").is_ok());

        // Desligar tira a faixa e guarda as marcas, que valem na próxima vez.
        let _ = a.update(Msg::FocoOuve("Bia".into()));
        let _ = a.update(Msg::ToggleFoco);
        assert!(!call_of(&mut a).foco.on);
        assert_eq!(call_of(&mut a).foco.allowed.len(), 1);
        assert!(simulador(&a).find("MODO FOCO").is_err());
    }

    #[test]
    fn foco_vale_so_nesta_call() {
        let mut a = in_call(&["Ana"]);
        let _ = a.update(Msg::ToggleFoco);
        let _ = a.update(Msg::Leave);
        let _ = a.update(Msg::JoinChannel("call".into()));
        assert!(!call_of(&mut a).foco.on, "call nova nasce sem foco");
    }

    #[test]
    fn teatro_e_tela_cheia_convivem() {
        let (mut a, _) = assistindo();
        let _ = a.update(Msg::ToggleTheater);
        assert_eq!(call_of(&mut a).view, voice::View::Theater);
        assert!(call_of(&mut a).stage_only());
        assert!(!main_of(&mut a).full_window, "teatro não pega o monitor");
        // Sem sidebar: o canal "Jogando" só existe nela.
        assert!(simulador(&a).find("Jogando").is_err(), "teatro sem sidebar");

        // F no teatro liga a tela cheia do sistema; Esc volta pro teatro, não pro Foco.
        let _ = a.update(Msg::ToggleFullscreen);
        assert_eq!(call_of(&mut a).view, voice::View::Full);
        assert!(main_of(&mut a).full_window);
        let _ = a.update(Msg::Escape);
        assert_eq!(call_of(&mut a).view, voice::View::Theater);
        assert!(!main_of(&mut a).full_window);
        // F de novo e F outra vez: mesmo caminho de volta.
        let _ = a.update(Msg::ToggleFullscreen);
        let _ = a.update(Msg::ToggleFullscreen);
        assert_eq!(call_of(&mut a).view, voice::View::Theater);

        // Esc no teatro sai pro Foco, e a tela cheia vinda do Foco continua voltando pra ele.
        let _ = a.update(Msg::Escape);
        assert_eq!(call_of(&mut a).view, voice::View::Focus);
        assert!(simulador(&a).find("Jogando").is_ok(), "sidebar de volta");
        let _ = a.update(Msg::ToggleFullscreen);
        let _ = a.update(Msg::Escape);
        assert_eq!(call_of(&mut a).view, voice::View::Focus);

        // O T na tela cheia não faz nada; fora dela, alterna.
        let _ = a.update(Msg::ToggleFullscreen);
        let _ = a.update(Msg::ToggleTheater);
        assert_eq!(call_of(&mut a).view, voice::View::Full);
        let _ = a.update(Msg::Escape);
        let _ = a.update(Msg::ToggleTheater);
        assert_eq!(call_of(&mut a).view, voice::View::Theater);
        let _ = a.update(Msg::ToggleTheater);
        assert_eq!(call_of(&mut a).view, voice::View::Focus);
    }

    #[test]
    fn teatro_tem_o_mudo_da_live_e_a_transmissao_parada_tira_do_teatro() {
        let (mut a, id) = assistindo();
        let _ = a.update(Msg::ToggleTheater);
        let _ = a.update(Msg::MutePerson("Ana · tela".into()));
        assert_eq!(a.config.volume_of("Ana · tela"), 0, "mudou a live");
        assert_eq!(a.config.volume_of("Ana"), 71, "a voz não");
        let _ = a.update(Msg::CallEvent(
            id,
            call::Event::Participants(transmitindo(false)),
        ));
        assert_eq!(call_of(&mut a).view, voice::View::Tile);
        assert!(!call_of(&mut a).stage_only());
    }

    #[test]
    fn cartaz_de_fim_de_transmissao_fica_ate_fechar_ou_a_pessoa_voltar() {
        let (mut a, id) = assistindo();
        assert!(call_of(&mut a).ended.is_none());
        let _ = a.update(Msg::CallEvent(
            id,
            call::Event::Participants(transmitindo(false)),
        ));
        assert_eq!(call_of(&mut a).watching, None);
        assert_eq!(
            call_of(&mut a).ended.as_ref().map(|e| e.name.as_str()),
            Some("Ana")
        );
        assert!(simulador(&a).find("A transmissão terminou").is_ok());

        // Fechar tira o cartaz.
        let _ = a.update(Msg::CloseEnded);
        assert!(call_of(&mut a).ended.is_none());
        assert!(simulador(&a).find("A transmissão terminou").is_err());

        // Sem fechar, a pessoa voltando reabre a transmissão sozinha.
        let _ = a.update(Msg::Watch(Some("Ana__1".into())));
        let _ = a.update(Msg::CallEvent(
            id,
            call::Event::Participants(transmitindo(true)),
        ));
        let _ = a.update(Msg::Watch(Some("Ana__1".into())));
        let _ = a.update(Msg::CallEvent(
            id,
            call::Event::Participants(transmitindo(false)),
        ));
        assert!(call_of(&mut a).ended.is_some());
        let _ = a.update(Msg::CallEvent(
            id,
            call::Event::Participants(transmitindo(true)),
        ));
        assert!(call_of(&mut a).ended.is_none());
        assert_eq!(call_of(&mut a).watching.as_deref(), Some("Ana__1"));
    }

    /// Na janela mínima o texto da faixa cede, e o Desligar fica no palco: antes ele passava
    /// por cima da lista de membros.
    #[test]
    fn desligar_da_faixa_do_foco_nao_invade_os_membros() {
        use iced_test::selector::Candidate;

        let mut a = in_call(&["Ana", "Bruno com nome bem comprido demais"]);
        let _ = a.update(Msg::ToggleFoco);
        let settings = iced::Settings {
            fonts: theme::FONTS.map(Into::into).to_vec(),
            default_font: theme::BODY,
            ..iced::Settings::default()
        };
        let mut ui = iced_test::simulator::Simulator::with_size(
            settings,
            iced::Size::new(860.0, 560.0),
            a.view(),
        );
        let desligar = ui.find("Desligar").expect("Desligar").bounds();
        let membros = ui
            .find(|c: Candidate<'_>| match c {
                Candidate::Text {
                    content, bounds, ..
                } if content.starts_with("Membros") => Some(bounds),
                _ => None,
            })
            .expect("Membros");
        assert!(
            desligar.x + desligar.width <= membros.x,
            "o Desligar {desligar:?} invade a lista {membros:?}"
        );
    }

    #[test]
    fn parar_de_assistir_por_conta_propria_nao_mostra_cartaz() {
        let (mut a, _) = assistindo();
        let _ = a.update(Msg::Watch(None));
        assert!(call_of(&mut a).ended.is_none());
    }

    #[test]
    fn arrastar_o_volume_grava_por_nome_e_so_lista_quem_esta_em_zero() {
        let mut a = in_call(&["Ana", "Bia"]);
        let _ = a.update(Msg::OpenVolume("Ana".into()));
        assert_eq!(call_of(&mut a).volume_panel.as_deref(), Some("Ana"));
        assert_eq!(a.config.volume_of("Ana"), 71);

        for v in [60, 30, 0] {
            let _ = a.update(Msg::Volume("Ana".into(), v));
        }
        assert_eq!(a.config.volume_of("Ana"), 0);
        assert_eq!(a.config.muted_people(), ["Ana"]);
        let _ = a.update(Msg::Volume("Bia".into(), 0));
        assert_eq!(a.config.muted_people(), ["Ana", "Bia"]);
        let _ = a.update(Msg::Volume("Ana".into(), 12));
        assert_eq!(a.config.muted_people(), ["Bia"]);
        let _ = a.update(Msg::VolumeDone);

        let _ = a.update(Msg::Escape);
        assert!(call_of(&mut a).volume_panel.is_none(), "a call segue");
    }

    #[test]
    fn config_de_voz_vale_com_e_sem_call() {
        let mut a = in_call(&["Ana"]);
        let _ = a.update(Msg::Input(Some("USB".into())));
        let _ = a.update(Msg::Output(None));
        let _ = a.update(Msg::Noise(NoiseLevel::Off));
        let _ = a.update(Msg::Master(40));
        let p = a.config.audio_prefs();
        assert_eq!(p.input.as_deref(), Some("USB"));
        assert_eq!((p.output, p.noise, p.master), (None, NoiseLevel::Off, 40));
    }

    #[test]
    fn escolher_gtcrn_guarda_na_config() {
        let mut a = in_call(&["Ana"]);
        let _ = a.update(Msg::Noise(NoiseLevel::Gtcrn));
        assert_eq!(a.config.audio_prefs().noise, NoiseLevel::Gtcrn);
    }

    #[test]
    fn trocar_de_servidor_e_encerrar_sessao_saem_da_call() {
        for msg in [Msg::ChangeServer, Msg::Logout] {
            let mut a = in_call(&["Ana"]);
            let _ = a.update(msg);
            assert!(!matches!(a.screen, Screen::Main(_)));
        }
    }

    fn share(a: &mut App, state: ShareState) {
        let id = call_id(a);
        let _ = a.update(Msg::CallEvent(id, call::Event::Share(state)));
    }

    #[test]
    fn painel_de_tela_abre_escolhe_e_grava() {
        let mut a = in_call(&["Ana"]);
        assert!(!call_of(&mut a).share_panel);
        assert_eq!(a.config.share_quality, Quality::Alta);
        let _ = a.update(Msg::ShareButton);
        assert!(call_of(&mut a).share_panel);

        let antes = saves();
        let _ = a.update(Msg::ShareQuality(Quality::Economica));
        assert_eq!(a.config.share_quality, Quality::Economica);
        assert_eq!(saves(), antes + 1);
        assert!(call_of(&mut a).share_panel, "trocar não fecha");

        let _ = a.update(Msg::ShareStart);
        assert!(!call_of(&mut a).share_panel);
    }

    /// O token muda a cada uso: o último que o portal deu fica, e `None` esquece.
    #[test]
    fn fonte_lembrada_grava_troca_e_esquece() {
        let mut a = in_call(&["Ana"]);
        let id = call_id(&mut a);
        let fonte = |token: &str| crate::share::Source {
            title: "Tela inteira".into(),
            token: Some(token.into()),
            ..Default::default()
        };
        let antes = saves();
        for (chosen, esperado) in [
            (Some(fonte("a")), Some(fonte("a"))),
            (Some(fonte("b")), Some(fonte("b"))),
            (None, None),
        ] {
            let _ = a.update(Msg::CallEvent(id, call::Event::ShareChosen(chosen)));
            assert_eq!(a.config.share_last, esperado);
        }
        assert_eq!(saves(), antes + 3);
    }

    /// No Linux o "Transmitir de novo" leva o token; "Escolher outra" e o Trocar vão sem ele,
    /// e o portal pergunta.
    #[cfg(not(windows))]
    #[test]
    fn transmitir_de_novo_leva_o_token_e_trocar_nao() {
        let mut a = in_call(&["Ana"]);
        let lembrada = crate::share::Source {
            token: Some("t".into()),
            ..Default::default()
        };
        a.config.share_last = Some(lembrada.clone());
        let _ = a.update(Msg::ShareButton);
        let _ = a.update(Msg::ShareStart);
        assert_eq!(call_of(&mut a).share_source, Some(lembrada));
        share(&mut a, ShareState::Live);
        let _ = a.update(Msg::ShareSwap);
        assert_eq!(call_of(&mut a).share_source, None, "Trocar sem token");

        share(&mut a, ShareState::Off);
        let _ = a.update(Msg::ShareButton);
        let _ = a.update(Msg::ShareOther);
        assert_eq!(
            call_of(&mut a).share_source,
            None,
            "Escolher outra sem token"
        );
        assert!(!call_of(&mut a).share_panel);
    }

    fn audio(a: &mut App, choice: Choice, apps: &[&str], ask: bool) {
        let id = call_id(a);
        let apps = apps.iter().map(|s| s.to_string()).collect();
        let view = crate::share::View { choice, apps, ask };
        let _ = a.update(Msg::CallEvent(id, call::Event::ShareAudio(view)));
    }

    #[test]
    fn menu_da_seta_liga_e_desliga_o_audio_e_some_com_a_transmissao() {
        let mut a = in_call(&["Ana"]);
        let antes = saves();
        let _ = a.update(Msg::ShareAudio(false));
        assert!(!a.config.share_audio);
        assert_eq!(saves(), antes + 1);

        share(&mut a, ShareState::Live);
        audio(&mut a, Choice::All, &["Jogo"], false);
        assert!(call_of(&mut a).share_sound, "tela inteira leva o som");
        audio(&mut a, Choice::Silent, &["A", "B"], true);
        assert!(
            !call_of(&mut a).share_sound,
            "janela sem app óbvio começa muda"
        );
        assert!(!call_of(&mut a).menu_open(), "nada abre sozinho");

        let _ = a.update(Msg::ShareMenu);
        assert!(call_of(&mut a).share_menu);
        assert!(call_of(&mut a).menu_open());
        let _ = a.update(Msg::ShareSound);
        assert!(call_of(&mut a).share_sound, "ligar");
        assert!(!call_of(&mut a).share_menu, "escolher fecha o menu");
        let _ = a.update(Msg::ShareSound);
        assert!(!call_of(&mut a).share_sound, "desligar");

        let _ = a.update(Msg::ShareMenu);
        let _ = a.update(Msg::Escape);
        assert!(!call_of(&mut a).share_menu);

        let _ = a.update(Msg::ShareMenu);
        share(&mut a, ShareState::Live);
        assert!(call_of(&mut a).share_audio.is_some(), "sala nova mantém");
        share(&mut a, ShareState::Off);
        assert!(call_of(&mut a).share_audio.is_none());
        assert!(!call_of(&mut a).share_menu);
    }

    fn som(id: i64, name: &str) -> api::Sound {
        api::Sound {
            id,
            name: name.into(),
            url: format!("/api/sounds/{id}?v=s{id}.mp3"),
            trim_start: 0.0,
            trim_end: None,
            uploaded_by: None,
        }
    }

    fn tocou(a: &mut App, by: &str, sound: api::Sound) -> usize {
        let id = call_id(a);
        a.update(Msg::CallEvent(
            id,
            call::Event::Sound {
                by: by.into(),
                sound,
            },
        ))
        .units()
    }

    #[test]
    fn soundboard_clique_avisa_baixa_e_espera_o_cooldown() {
        let mut a = in_call(&["Ana"]);
        let _ = a.update(Msg::Soundboard(board::Msg::Open));
        assert!(call_of(&mut a).board.open && call_of(&mut a).menu_open());
        let _ = a.update(Msg::CloseVolume);
        assert!(!call_of(&mut a).board.open, "clicar fora fecha");

        let t = a.update(Msg::Soundboard(board::Msg::Play(som(1, "buzina"))));
        assert_eq!(t.units(), 2, "baixa o som e agenda o fim do aviso");
        let aviso = |a: &mut App| call_of(a).board.notice.clone();
        assert_eq!(aviso(&mut a).as_deref(), Some("Você tocou buzina"));
        let t = a.update(Msg::Soundboard(board::Msg::Play(som(2, "sino"))));
        assert_eq!(t.units(), 0, "segundo clique em 800 ms não vai");
        assert_eq!(aviso(&mut a).as_deref(), Some("Você tocou buzina"));

        let _ = a.update(Msg::Soundboard(board::Msg::Stop));
        assert_eq!(aviso(&mut a), None, "parar tira o aviso");
    }

    /// Print do Pedro: "peido" (uma linha) ficava num botão mais baixo que "porra é mt bom"
    /// (duas), e a fileira saía torta.
    #[test]
    fn soundboard_fileira_tem_botoes_da_mesma_altura() {
        use iced_test::selector::Candidate;

        let mut a = in_call(&["Ana"]);
        let id = call_id(&mut a);
        let _ = a.update(Msg::Soundboard(board::Msg::Open));
        let sons = ["peido", "porra é mt bom", "vaca leiteira", "venon"]
            .iter()
            .zip(1..)
            .map(|(nome, i)| som(i, nome))
            .collect();
        let _ = a.update(Msg::Soundboard(board::Msg::Listed(id, Ok(sons))));
        let mut ui = simulador(&a);
        let mut meio = |nome: &'static str| {
            let b = ui
                .find(move |c: Candidate<'_>| match c {
                    Candidate::Text {
                        content, bounds, ..
                    } if content == nome => Some(bounds),
                    _ => None,
                })
                .unwrap_or_else(|_| panic!("sem o som {nome}"));
            b.y + b.height / 2.0
        };
        let (um, dois, tres) = (meio("peido"), meio("porra é mt bom"), meio("vaca leiteira"));
        assert!(
            (um - dois).abs() < 0.5 && (tres - dois).abs() < 0.5,
            "nomes da mesma fileira fora do mesmo meio: {um} {dois} {tres}"
        );
    }

    fn fala(id: &str, from: &str, at: i64, text: &str) -> crate::talk::Line {
        crate::talk::Line {
            id: id.into(),
            identity: format!("{from}__1"),
            from: from.into(),
            at,
            text: text.into(),
            mine: false,
        }
    }

    #[test]
    fn chat_da_call_conta_nao_lidas_ignora_repetida_e_fecha_os_outros_paineis() {
        let mut a = in_call(&["Ana"]);
        let id = call_id(&mut a);
        let ouve = |a: &mut App, id, line| a.update(Msg::CallEvent(id, call::Event::Chat(line)));
        let _ = ouve(&mut a, id, fala("m1", "Ana", 1, "oi"));
        let _ = ouve(&mut a, id, fala("m1", "Ana", 1, "oi"));
        assert_eq!(call_of(&mut a).talk.unread, 1, "repetida do JSON antigo");
        let _ = ouve(&mut a, id + 1, fala("m2", "Ana", 2, "de outra call"));
        assert_eq!(call_of(&mut a).talk.unread, 1);

        let _ = a.update(Msg::Soundboard(board::Msg::Open));
        let t = a.update(Msg::Talk(talk::Msg::Open));
        assert_eq!(t.units(), 1, "foca o campo");
        let call = call_of(&mut a);
        assert!(call.talk.open && !call.board.open && call.menu_open());
        assert_eq!(call.talk.unread, 0, "abrir lê");
        let _ = ouve(&mut a, id, fala("m3", "Ana", 3, "aberto"));
        assert_eq!(call_of(&mut a).talk.unread, 0);

        let _ = a.update(Msg::Soundboard(board::Msg::Open));
        assert!(!call_of(&mut a).talk.open, "um painel por vez");
        let _ = a.update(Msg::Talk(talk::Msg::Open));
        let _ = a.update(Msg::CloseVolume);
        assert!(!call_of(&mut a).talk.open, "clicar fora fecha");
    }

    #[test]
    fn chat_da_call_sem_sala_guarda_o_texto_no_campo() {
        let mut a = in_call(&["Ana"]);
        let _ = a.update(Msg::Talk(talk::Msg::Open));
        let _ = a.update(Msg::Talk(talk::Msg::Draft("oi".into())));
        let _ = a.update(Msg::Talk(talk::Msg::Send));
        assert_eq!(call_of(&mut a).talk.draft(), "oi", "a sala ainda não abriu");
    }

    /// Mensagem comprida quebra dentro do painel, e o painel tem o campo e o Enviar.
    #[test]
    fn chat_da_call_quebra_a_mensagem_dentro_do_painel() {
        use iced_test::selector::Candidate;

        let mut a = in_call(&["Ana"]);
        let id = call_id(&mut a);
        let longa = "palavra ".repeat(60);
        let _ = a.update(Msg::CallEvent(
            id,
            call::Event::Chat(fala("m1", "Ana", 1_700_000_000_000, longa.trim())),
        ));
        let _ = a.update(Msg::Talk(talk::Msg::Open));
        let mut ui = simulador(&a);
        let titulo = ui.find("Chat da call").expect("título do painel").bounds();
        let enviar = ui.find("Enviar").expect("Enviar").bounds();
        let texto = ui
            .find(move |c: Candidate<'_>| match c {
                Candidate::Text {
                    content, bounds, ..
                } if content.starts_with("palavra palavra") => Some(bounds),
                _ => None,
            })
            .expect("mensagem");
        assert!(
            texto.width <= 340.0 && texto.x >= titulo.x - 1.0,
            "{texto:?}"
        );
        assert!(enviar.y > texto.y, "o campo fica embaixo da lista");
        assert!(enviar.x > titulo.x && enviar.x < titulo.x + 340.0 + 28.0);
    }

    fn perfil(a: &mut App) -> &mut profile::Profile {
        &mut main_of(a).profile
    }

    #[test]
    fn perfil_foto_nova_troca_o_caminho_e_busca_a_imagem() {
        let mut a = main_app();
        let t = a.update(Msg::Profile(profile::Msg::PickPhoto));
        assert_eq!(t.units(), 1, "abre o seletor");
        let t = a.update(Msg::Profile(profile::Msg::PickPhoto));
        assert_eq!(t.units(), 0, "enquanto sobe, outro clique não faz nada");
        let _ = a.update(Msg::Profile(profile::Msg::Photo(
            Err("Sem conexão.".into()),
        )));
        assert_eq!(perfil(&mut a).photo_error(), Some("Sem conexão."));

        let nome = main_of(&mut a).user.username.clone();
        let _ = a.update(Msg::Profile(profile::Msg::PickPhoto));
        let t = a.update(Msg::Profile(profile::Msg::Photo(Ok(
            "/api/avatars/1?v=nova.jpg".into(),
        ))));
        assert_eq!(t.units(), 1, "baixa a foto nova");
        let m = main_of(&mut a);
        assert_eq!(m.avatar_paths[&nome], "/api/avatars/1?v=nova.jpg");
        assert_eq!(
            m.user.avatar_url.as_deref(),
            Some("/api/avatars/1?v=nova.jpg")
        );
        assert!(m.requested.contains("/api/avatars/1?v=nova.jpg"));
    }

    #[test]
    fn perfil_senha_confere_antes_de_mandar_e_guarda_o_cookie_novo() {
        use crate::api::PasswordError;
        let mut a = main_app();
        let digita = |a: &mut App, atual: &str, nova: &str, conf: &str| {
            let _ = a.update(Msg::Profile(profile::Msg::Current(Secret(atual.into()))));
            let _ = a.update(Msg::Profile(profile::Msg::New(Secret(nova.into()))));
            let _ = a.update(Msg::Profile(profile::Msg::Confirm(Secret(conf.into()))));
            a.update(Msg::Profile(profile::Msg::Submit))
        };
        let t = digita(&mut a, "velha", "", "");
        assert_eq!(t.units(), 0);
        assert_eq!(perfil(&mut a).error(), Some("Preencha os três campos."));
        let t = digita(&mut a, "velha", "uma senha nova longa", "outra coisa");
        assert_eq!(t.units(), 0);
        assert_eq!(
            perfil(&mut a).error(),
            Some("A confirmação não bate com a nova senha.")
        );
        let t = digita(
            &mut a,
            "velha",
            "uma senha nova longa",
            "uma senha nova longa",
        );
        assert_eq!(t.units(), 1, "manda ao servidor");
        let t = a.update(Msg::Profile(profile::Msg::Submit));
        assert_eq!(t.units(), 0, "enquanto espera, não manda de novo");

        let motivo = "A senha tem que ter pelo menos 12 caracteres.";
        let _ = a.update(Msg::Profile(profile::Msg::Changed(Err(
            PasswordError::Rejected(motivo.into()),
        ))));
        assert_eq!(perfil(&mut a).error(), Some(motivo), "o erro do servidor");

        let antes = main_of(&mut a).client.session_key();
        let t = a.update(Msg::Profile(profile::Msg::Changed(Ok(Some(Secret(
            "session=novo".into(),
        ))))));
        assert_eq!(t.units(), 1, "cookie novo vai pro cofre");
        assert_ne!(main_of(&mut a).client.session_key(), antes);
        let p = perfil(&mut a);
        assert!(
            p.is_done() && p.error().is_none() && p.is_blank(),
            "campos limpos"
        );
    }

    #[test]
    fn soundboard_nas_configuracoes_busca_ao_abrir_e_apagar_pergunta() {
        let mut a = main_app();
        let t = a.update(Msg::OpenSettings(Tab::Soundboard));
        assert_eq!(t.units(), 1, "busca a lista");
        let t = a.update(Msg::SoundLibrary(board::Lib::Delete(4)));
        assert_eq!(t.units(), 0, "o primeiro clique só pergunta");
        let t = a.update(Msg::SoundLibrary(board::Lib::Confirm(4)));
        assert_eq!(t.units(), 1, "o segundo apaga");
        let apagado = Ok(());
        let t = a.update(Msg::SoundLibrary(board::Lib::Deleted(apagado)));
        assert_eq!(t.units(), 1, "e busca a lista de novo");
        let t = a.update(Msg::SoundLibrary(board::Lib::Upload));
        assert_eq!(t.units(), 1, "abre o seletor");
        let t = a.update(Msg::SoundLibrary(board::Lib::Upload));
        assert_eq!(t.units(), 0, "um envio por vez");
        let _ = a.update(Msg::SoundLibrary(board::Lib::Picked(None)));
        let t = a.update(Msg::SoundLibrary(board::Lib::Upload));
        assert_eq!(t.units(), 1, "cancelar o seletor libera");
    }

    fn lib_msg(a: &mut App, m: board::Lib) -> usize {
        a.update(Msg::SoundLibrary(m)).units()
    }

    fn lista_da_aba(a: &App) -> Vec<(i64, String, f64, Option<f64>)> {
        let Screen::Main(m) = &a.screen else {
            panic!("fora da tela principal")
        };
        match &m.library.list {
            Some(Ok(l)) => l
                .iter()
                .map(|s| (s.id, s.name.clone(), s.trim_start, s.trim_end))
                .collect(),
            _ => panic!("sem lista"),
        }
    }

    #[test]
    fn soundboard_renomear_nas_configuracoes() {
        let mut a = main_app();
        let _ = a.update(Msg::OpenSettings(Tab::Soundboard));
        let _ = lib_msg(&mut a, board::Lib::Loaded(Ok(vec![som(1, "buzina")])));
        let _ = lib_msg(&mut a, board::Lib::Rename(1));
        let nome = |a: &mut App| main_of(a).library.rename.clone();
        assert_eq!(
            nome(&mut a),
            Some((1, "buzina".into())),
            "campo com o nome atual"
        );
        // Igual ao que já era: fecha sem mandar nada.
        assert_eq!(lib_msg(&mut a, board::Lib::RenameSave), 0);
        assert_eq!(nome(&mut a), None);
        // Só espaço: o servidor recusa nome vazio, então nem vai.
        let _ = lib_msg(&mut a, board::Lib::Rename(1));
        let _ = lib_msg(&mut a, board::Lib::RenameInput("   ".into()));
        assert_eq!(lib_msg(&mut a, board::Lib::RenameSave), 0);
        assert_eq!(nome(&mut a), None);
        let _ = lib_msg(&mut a, board::Lib::Rename(1));
        let _ = lib_msg(&mut a, board::Lib::RenameInput("  Buzina   alta ".into()));
        assert_eq!(lib_msg(&mut a, board::Lib::RenameSave), 1, "manda o PATCH");
        // Falhou: o campo fica pra tentar de novo, com o erro.
        let _ = lib_msg(&mut a, board::Lib::Renamed(Err(Error::Server(403))));
        assert!(nome(&mut a).is_some());
        let erro = main_of(&mut a).library.error.clone().unwrap();
        assert!(erro.contains("quem subiu"), "{erro}");
        // O servidor devolve o som já com o nome novo: a lista passa a usar ele.
        let novo = som(1, "Buzina alta");
        let _ = lib_msg(&mut a, board::Lib::Renamed(Ok(novo)));
        assert_eq!(nome(&mut a), None);
        assert_eq!(lista_da_aba(&a)[0].1, "Buzina alta");
    }

    #[test]
    fn soundboard_cortar_ouvir_e_salvar_nas_configuracoes() {
        board::HEARD.with(|h| h.borrow_mut().clear());
        let heard = || board::HEARD.with(|h| h.borrow().clone());
        let mut a = main_app();
        let _ = a.update(Msg::OpenSettings(Tab::Soundboard));
        let mut cortado = som(1, "buzina");
        cortado.trim_start = 0.5;
        cortado.trim_end = Some(5.0);
        let _ = lib_msg(&mut a, board::Lib::Loaded(Ok(vec![cortado.clone()])));
        // "Ouvir" baixa com o corte salvo e toca só aqui.
        assert_eq!(lib_msg(&mut a, board::Lib::Preview(cortado.clone())), 1);
        let _ = lib_msg(&mut a, board::Lib::Previewed(Ok(vec![1i16; 4800].into())));
        assert_eq!(heard(), [4800]);
        // Abre o editor: baixa o som inteiro.
        assert_eq!(lib_msg(&mut a, board::Lib::Trim(cortado.clone())), 1);
        let t = |a: &mut App| {
            let t = main_of(a).library.trim.as_ref().unwrap();
            (t.start, t.end, t.length, t.saving)
        };
        assert_eq!(
            lib_msg(&mut a, board::Lib::TrimSave),
            0,
            "não salva sem o áudio"
        );
        let pcm: std::sync::Arc<[i16]> = (0..96_000)
            .map(|i| (i % 3000) as i16)
            .collect::<Vec<_>>()
            .into();
        let _ = lib_msg(&mut a, board::Lib::TrimLoaded(1, Ok(pcm)));
        // Corte salvo além do fim do arquivo (2 s) encolhe pro que existe.
        assert_eq!(t(&mut a), (0.5, 2.0, 2.0, false));
        assert_eq!(
            main_of(&mut a).library.trim.as_ref().unwrap().peaks.len(),
            96
        );
        let _ = lib_msg(&mut a, board::Lib::TrimStart(0.75));
        let _ = lib_msg(&mut a, board::Lib::TrimEnd(1.25));
        assert_eq!(t(&mut a), (0.75, 1.25, 2.0, false));
        // A prévia é o pedaço da tela: 0,5 s a 48 kHz.
        let _ = lib_msg(&mut a, board::Lib::TrimPreview);
        assert_eq!(heard(), [4800, 24_000]);
        let _ = lib_msg(&mut a, board::Lib::TrimWhole);
        assert_eq!(t(&mut a), (0.0, 2.0, 2.0, false));
        let _ = lib_msg(&mut a, board::Lib::TrimStart(0.75));
        let _ = lib_msg(&mut a, board::Lib::TrimEnd(1.25));
        assert_eq!(lib_msg(&mut a, board::Lib::TrimSave), 1, "manda o PATCH");
        assert_eq!(lib_msg(&mut a, board::Lib::TrimSave), 0, "um de cada vez");
        let _ = lib_msg(&mut a, board::Lib::Trimmed(Err(Error::Offline)));
        assert!(
            !t(&mut a).3,
            "falhou: volta a poder salvar, com o editor aberto"
        );
        assert!(main_of(&mut a).library.error.is_some());
        let mut salvo = cortado;
        (salvo.trim_start, salvo.trim_end) = (0.75, Some(1.25));
        let _ = lib_msg(&mut a, board::Lib::Trimmed(Ok(salvo)));
        assert!(main_of(&mut a).library.trim.is_none(), "salvou: fecha");
        assert_eq!(lista_da_aba(&a)[0].2, 0.75);
        assert_eq!(lista_da_aba(&a)[0].3, Some(1.25));
    }

    #[test]
    fn soundboard_editor_de_corte_cabe_na_janela_e_fica_embaixo_da_linha() {
        use iced_test::selector::Candidate;

        let mut a = main_app();
        let _ = a.update(Msg::OpenSettings(Tab::Soundboard));
        let mut meu = som(1, "buzina");
        meu.uploaded_by = Some(1);
        let _ = lib_msg(&mut a, board::Lib::Loaded(Ok(vec![meu.clone()])));
        let _ = lib_msg(&mut a, board::Lib::Trim(meu));
        let pcm: std::sync::Arc<[i16]> = vec![8000i16; 48_000].into();
        let _ = lib_msg(&mut a, board::Lib::TrimLoaded(1, Ok(pcm)));
        let mut ui = simulador(&a);
        let texto = |ui: &mut iced_test::Simulator<'_, Msg>, alvo: &'static str| {
            ui.find(move |c: Candidate<'_>| match c {
                Candidate::Text {
                    content, bounds, ..
                } if content == alvo => Some(bounds),
                _ => None,
            })
            .unwrap_or_else(|_| panic!("sem o texto {alvo}"))
        };
        let linha = texto(&mut ui, "Renomear");
        let salvar = texto(&mut ui, "Salvar");
        let fechar = texto(&mut ui, "Fechar");
        assert!(
            salvar.y > linha.y + linha.height,
            "o editor fica abaixo da linha"
        );
        assert!(fechar.x > salvar.x, "Fechar depois de Salvar");
        assert!(
            fechar.x + fechar.width <= 1200.0,
            "cabe na janela: {fechar:?}"
        );
    }

    #[test]
    fn soundboard_som_da_sala_respeita_cooldown_volume_e_cache() {
        let mut a = in_call(&["Ana", "Bia", "Caio"]);
        let id = call_id(&mut a);
        assert_eq!(tocou(&mut a, "Ana", som(1, "buzina")), 2, "baixa e avisa");
        assert_eq!(
            call_of(&mut a).board.notice.as_deref(),
            Some("Ana tocou buzina")
        );
        assert_eq!(tocou(&mut a, "Ana", som(2, "sino")), 0, "cooldown da Ana");

        // Baixado uma vez, o mesmo som não desce de novo.
        let pcm: std::sync::Arc<[i16]> = vec![100; 480].into();
        let key = board::key(&som(1, "buzina"));
        let _ = a.update(Msg::Soundboard(board::Msg::Ready(id, key, Ok(pcm), 1.0)));
        assert_eq!(
            tocou(&mut a, "Bia", som(1, "buzina")),
            1,
            "do cache, só o aviso"
        );

        // Soundboard da pessoa em zero: avisa, como o site, mas nem baixa.
        a.config.volumes.insert(Config::soundboard_key("Caio"), 0);
        assert_eq!(tocou(&mut a, "Caio", som(3, "apito")), 1);
        assert_eq!(
            call_of(&mut a).board.notice.as_deref(),
            Some("Caio tocou apito")
        );

        // O aviso velho não apaga o novo; o último apaga.
        let _ = a.update(Msg::Soundboard(board::Msg::Expire(id, 1)));
        assert!(call_of(&mut a).board.notice.is_some());
        let _ = a.update(Msg::Soundboard(board::Msg::Expire(id, 3)));
        assert!(call_of(&mut a).board.notice.is_none());

        let _ = tocou(&mut a, "Duda", som(4, "x"));
        let _ = a.update(Msg::CallEvent(id, call::Event::SoundStop));
        assert!(
            call_of(&mut a).board.notice.is_none(),
            "parar de outro tira o aviso"
        );
    }

    #[test]
    fn aviso_da_soundboard_nao_cobre_os_paineis_acima_da_barra() {
        let mut a = in_call(&["Ana"]);
        let _ = tocou(&mut a, "Ana", som(1, "buzina"));
        assert!(board::notice(call_of(&mut a)).is_some());
        let _ = a.update(Msg::Talk(talk::Msg::Open));
        assert!(
            board::notice(call_of(&mut a)).is_none(),
            "chat da call aberto"
        );
        let _ = a.update(Msg::People(people::Msg::Open));
        assert!(
            board::notice(call_of(&mut a)).is_none(),
            "Chamar pessoas aberto"
        );
        let _ = a.update(Msg::CloseVolume);
        assert!(
            board::notice(call_of(&mut a)).is_some(),
            "sem painel, volta"
        );
    }

    #[test]
    fn clicar_fora_fecha_qualquer_painel() {
        let mut a = in_call(&["Ana"]);
        let _ = a.update(Msg::OpenVolume("Ana".into()));
        assert!(call_of(&mut a).menu_open());
        let _ = a.update(Msg::CloseVolume);
        assert!(!call_of(&mut a).menu_open());
        share(&mut a, ShareState::Live);
        let _ = a.update(Msg::ShareMenu);
        let _ = a.update(Msg::CloseVolume);
        assert!(!call_of(&mut a).menu_open());
    }

    #[test]
    fn escape_e_painel_de_volume_fecham_o_painel_de_tela() {
        let mut a = in_call(&["Ana"]);
        let _ = a.update(Msg::ShareButton);
        let _ = a.update(Msg::Escape);
        assert!(!call_of(&mut a).share_panel);

        let _ = a.update(Msg::ShareButton);
        let _ = a.update(Msg::OpenVolume("Ana".into()));
        assert!(!call_of(&mut a).share_panel);
        let _ = a.update(Msg::ShareButton);
        assert!(call_of(&mut a).volume_panel.is_none(), "um painel por vez");
    }

    #[test]
    fn estados_da_transmissao_vem_da_call() {
        let mut a = in_call(&["Ana"]);
        for state in [ShareState::Choosing, ShareState::Live, ShareState::Off] {
            share(&mut a, state);
            assert_eq!(call_of(&mut a).share, state);
        }
    }

    #[test]
    fn com_transmissao_em_andamento_o_botao_nao_abre_o_painel() {
        for state in [ShareState::Choosing, ShareState::Live] {
            let mut a = in_call(&["Ana"]);
            share(&mut a, state);
            let _ = a.update(Msg::ShareButton);
            assert!(!call_of(&mut a).share_panel);
        }
    }

    /// Prévia já "na GPU", pros testes e prints: tela azul com uma janela clara.
    fn alocada(w: u32, h: u32) -> image::Allocation {
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let janela = (w / 6..w * 5 / 6).contains(&x) && (h / 6..h * 5 / 6).contains(&y);
                let px = match (janela, y < h / 6 + h / 12) {
                    (true, true) => [70, 76, 92, 255],
                    (true, false) => [236, 238, 242, 255],
                    _ => [(40 + x * 60 / w) as u8, (60 + y * 80 / h) as u8, 150, 255],
                };
                rgba.extend_from_slice(&px);
            }
        }
        let handle = image::Handle::from_rgba(w, h, rgba);
        // SAFETY: renderer nenhum guarda memória por esta `Allocation`; ela só leva o handle,
        // que o tiny-skia carrega na hora de desenhar.
        unsafe { iced_test::core::image::allocate(&handle, iced::Size::new(w, h)) }
    }

    /// Minimizada, o iced não desenha e não solta os quadros já na GPU: a log de um usuário
    /// mostrou 13 GB de VRAM em 1 min assistindo 1080p com a janela minimizada.
    /// Quadro só sobe pra GPU depois de um desenho, que solta o trocado. Janela escondida não
    /// desenha (minimizada no Windows, fora de vista no Wayland): a log mostrou 11 GB em 1 min.
    #[test]
    fn quadro_novo_espera_um_desenho() {
        let mut a = in_call(&["Ana"]);
        let _ = a.update(Msg::Watch(Some("Ana".into())));
        assert!(call_of(&mut a).can_upload(), "nada subiu ainda");
        let _ = a.update(Msg::ScreenReady(Some(alocada(64, 36))));
        assert!(!call_of(&mut a).can_upload(), "sem desenho, nada sobe");
        let _ = a.update(Msg::ScreenReady(Some(alocada(64, 36))));
        assert!(!call_of(&mut a).can_upload());
        drawn::draw_for_test();
        assert!(call_of(&mut a).can_upload());
    }

    #[test]
    fn janela_minimizada_nao_sobe_quadro() {
        let ev = |w, h| {
            let e = Event::Window(window::Event::Resized(iced::Size::new(w, h)));
            focus(e, event::Status::Ignored, window::Id::unique())
        };
        let mut a = in_call(&["Ana"]);
        assert!(matches!(ev(0.0, 0.0), Some(Msg::Minimized(true))));
        let _ = a.update(ev(0.0, 0.0).unwrap());
        assert!(a.minimized);
        let _ = a.update(ev(1280.0, 720.0).unwrap());
        assert!(!a.minimized);
    }

    #[test]
    fn previa_propria_para_sem_foco_e_some_com_a_transmissao() {
        let mut a = in_call(&["Ana"]);
        assert!(
            !call_of(&mut a).preview_clock(),
            "sem transmissão, sem relógio"
        );
        share(&mut a, ShareState::Live);
        assert!(call_of(&mut a).preview_clock());
        let _ = a.update(Msg::Focus(false));
        assert!(call_of(&mut a).preview_paused);
        assert!(!call_of(&mut a).preview_clock(), "sem foco nada sobe");
        let _ = a.update(Msg::Focus(true));
        assert!(call_of(&mut a).preview_clock());

        let _ = a.update(Msg::PreviewReady(Some(alocada(48, 27))));
        assert!(call_of(&mut a).own.is_some());
        share(&mut a, ShareState::Off);
        assert!(call_of(&mut a).own.is_none());
        let _ = a.update(Msg::PreviewReady(Some(alocada(48, 27))));
        assert!(call_of(&mut a).own.is_none(), "atrasada, depois de parar");
    }

    #[test]
    fn camera_aparece_ligada_e_volta_pra_foto_muda() {
        let mut a = in_call(&["Ana"]);
        let id = call_id(&mut a);
        let camera = |on| {
            let mut l = voice::test_live("Ana", false);
            l.camera = on;
            vec![l]
        };
        assert!(!call_of(&mut a).camera_clock(), "sem câmera, sem relógio");
        let _ = a.update(Msg::CameraReady("Ana__1".into(), Some(alocada(64, 36))));
        assert!(
            call_of(&mut a).cameras.is_empty(),
            "atrasado, câmera desligada"
        );

        let _ = a.update(Msg::CallEvent(id, call::Event::Participants(camera(true))));
        assert!(call_of(&mut a).camera_clock());
        let _ = a.update(Msg::CameraReady("Ana__1".into(), Some(alocada(64, 36))));
        assert!(call_of(&mut a).cameras.contains_key("Ana__1"));

        let _ = a.update(Msg::CallEvent(id, call::Event::Participants(camera(false))));
        assert!(call_of(&mut a).cameras.is_empty(), "muda: volta pra foto");
        assert!(!call_of(&mut a).camera_clock());
    }

    #[test]
    fn trocar_no_ar_nao_para_a_transmissao() {
        let mut a = in_call(&["Ana"]);
        share(&mut a, ShareState::Live);
        let _ = a.update(Msg::ShareSwap);
        // No Linux o portal abre direto; no Windows abre o nosso seletor.
        assert_eq!(call_of(&mut a).share_panel, cfg!(windows));
        call_of(&mut a).share_panel = true;
        let _ = a.update(Msg::ShareButton);
        assert!(
            !call_of(&mut a).share_panel,
            "o X do seletor fecha ele, sem parar"
        );
        assert_eq!(call_of(&mut a).share, ShareState::Live);
    }

    #[test]
    fn falha_fica_ate_a_pessoa_tentar_de_novo() {
        let mut a = in_call(&["Ana"]);
        share(&mut a, ShareState::Failed);
        assert_eq!(call_of(&mut a).share, ShareState::Failed);
        // "Tentar de novo" refaz o pedido sem passar pelo painel de qualidade.
        let _ = a.update(Msg::ShareStart);
        assert!(!call_of(&mut a).share_panel);
        let _ = a.update(Msg::ShareButton);
        assert_eq!(call_of(&mut a).share, ShareState::Off);
        assert!(call_of(&mut a).share_panel);
    }

    #[test]
    fn sair_ou_trocar_de_canal_zera_a_transmissao() {
        for msg in [Msg::Leave, Msg::JoinChannel("jogando".into())] {
            let mut a = in_call(&["Ana"]);
            let antiga = call_id(&mut a);
            share(&mut a, ShareState::Live);
            let _ = a.update(msg);
            // A call antiga ainda avisa que parou; isso não pode cair na nova.
            let _ = a.update(Msg::CallEvent(
                antiga,
                call::Event::Share(ShareState::Failed),
            ));
            if let Some(nova) = main_of(&mut a).call.as_ref() {
                assert_eq!(nova.share, ShareState::Off);
            }
        }
    }

    #[test]
    fn fim_da_call_leva_a_transmissao_junto() {
        for end in [End::RoomClosed, End::Unauthorized] {
            let mut a = in_call(&["Ana"]);
            let id = call_id(&mut a);
            share(&mut a, ShareState::Live);
            let _ = a.update(Msg::CallEvent(id, call::Event::Ended(end)));
            if let Screen::Main(m) = &a.screen {
                assert!(m.call.is_none());
            }
        }
    }

    fn probe_of(a: &mut App) -> &Probe {
        &main_of(a).probe
    }

    fn voice_tab() -> App {
        let mut a = voice_app();
        let _ = a.update(Msg::OpenSettings(Tab::Voice));
        a
    }

    fn saves() -> u32 {
        SAVES.with(|n| n.get())
    }

    #[test]
    fn experimental_vem_desligado_e_os_interruptores_gravam() {
        let mut a = main_app();
        assert!(!a.config.voice_fx_on);
        let antes = saves();
        let _ = a.update(Msg::SetVoiceFx(true));
        assert!(a.config.voice_fx_on);
        assert_eq!(saves(), antes + 1);
        let lida: Config = serde_json::from_str("{}").unwrap();
        assert!(
            !lida.voice_fx_on && !lida.overlay_on,
            "config antiga, sem os campos, fica desligada"
        );
    }

    #[test]
    fn modificador_de_voz_grava_e_chega_no_motor() {
        use crate::audio::{Command, Preset};
        let mut a = voice_app();
        let _ = a.update(Msg::OpenSettings(Tab::Experimental));
        assert!(
            matches!(probe_of(&mut a), Probe::Off),
            "desligado não abre o mic"
        );
        let _ = a.update(Msg::SetVoiceFx(true));
        assert!(
            matches!(probe_of(&mut a), Probe::Opening(_)),
            "ligado abre o motor de teste pro Ouvir minha voz"
        );
        let (engine, recebido) = Engine::fake();
        main_of(&mut a).probe = Probe::On(engine.clone(), engine.meter());
        let antes = saves();
        let _ = a.update(Msg::VoiceFx(Preset::Robot.fx(), true));
        assert_eq!(a.config.voice_fx, Preset::Robot.fx());
        assert_eq!(saves(), antes + 1, "preset grava na hora");
        let mexido = VoiceFx {
            pitch: -3,
            ..Preset::Robot.fx()
        };
        let _ = a.update(Msg::VoiceFx(mexido, false));
        assert_eq!(saves(), antes + 1, "arrastando não grava");
        let _ = a.update(Msg::VolumeDone);
        assert_eq!(saves(), antes + 2, "soltar grava");
        let _ = a.update(Msg::Monitor(true));
        assert!(
            main_of(&mut a).monitor,
            "o mesmo Ouvir minha voz da aba Voz"
        );
        let _ = a.update(Msg::SetVoiceFx(false));
        assert!(
            matches!(probe_of(&mut a), Probe::Off),
            "desligar solta o mic"
        );
        let enviados: Vec<_> = recebido
            .try_iter()
            .filter_map(|c| match c {
                Command::VoiceFx(fx) => Some(fx),
                _ => None,
            })
            .collect();
        assert_eq!(enviados, [Some(Preset::Robot.fx()), Some(mexido), None]);
        assert_eq!(a.config.voice_fx, mexido, "os sliders ficam guardados");
        let lida: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(lida.voice_fx, VoiceFx::default());
        assert_eq!(
            lida.audio_prefs().voice_fx,
            None,
            "config antiga abre sem efeito"
        );
    }

    #[test]
    fn aba_em_teste_das_novidades_leva_pra_experimental() {
        let mut a = main_app();
        a.news = true;
        let _ = a.update(Msg::NewsTesting(true));
        assert!(a.news_testing);
        let _ = a.update(Msg::OpenSettings(Tab::Experimental));
        assert!(!a.news, "fecha as novidades");
        assert_eq!(
            a.config.seen_version.as_deref(),
            Some(env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(main_of(&mut a).settings, Some(Tab::Experimental));
    }

    #[test]
    fn novidades_fecham_no_ok_e_no_esc_e_gravam_a_versao() {
        for msg in [Msg::CloseNews, Msg::Escape] {
            let mut a = main_app();
            a.news = true;
            main_of(&mut a).settings = Some(Tab::Voice);
            let antes = saves();
            let _ = a.update(msg);
            assert!(!a.news);
            assert_eq!(
                a.config.seen_version.as_deref(),
                Some(env!("CARGO_PKG_VERSION"))
            );
            assert_eq!(saves(), antes + 1);
            assert!(
                main_of(&mut a).settings.is_some(),
                "o Esc fecha só as novidades"
            );
        }
    }

    #[test]
    fn automatico_e_manual_guardam_o_valor() {
        use crate::audio::{MANUAL_DEFAULT_DB, Sensitivity};
        let mut a = voice_tab();
        assert_eq!(a.config.sensitivity, Sensitivity::Auto);
        let _ = a.update(Msg::AutoSensitivity(false));
        assert_eq!(a.config.sensitivity, Sensitivity::Manual(MANUAL_DEFAULT_DB));
        let _ = a.update(Msg::Threshold(-55.0));
        let _ = a.update(Msg::AutoSensitivity(true));
        assert_eq!(a.config.sensitivity, Sensitivity::Auto);
        assert_eq!(a.config.audio_prefs().sensitivity, Sensitivity::Auto);
        let _ = a.update(Msg::Threshold(-10.0));
        let _ = a.update(Msg::AutoSensitivity(false));
        assert_eq!(a.config.sensitivity, Sensitivity::Manual(-55.0));
        assert_eq!(
            a.config.audio_prefs().sensitivity,
            Sensitivity::Manual(-55.0)
        );
    }

    #[test]
    fn padrao_volta_o_slider_e_grava() {
        use crate::audio::{MicGain, Sensitivity};
        let mut a = voice_tab();
        let _ = a.update(Msg::Master(30));
        let _ = a.update(Msg::SoundboardVolume(20));
        let _ = a.update(Msg::OwnSoundboardVolume(10));
        assert_eq!(
            (a.config.soundboard_volume, a.config.own_soundboard_volume),
            (20, 10)
        );
        let _ = a.update(Msg::AutoSensitivity(false));
        let _ = a.update(Msg::Threshold(-60.0));
        let _ = a.update(Msg::AutoGain(false));
        let _ = a.update(Msg::Gain(9.0));
        let antes = saves();
        for c in [
            Control::Master,
            Control::Soundboard,
            Control::OwnSoundboard,
            Control::Threshold,
            Control::Gain,
        ] {
            let _ = a.update(Msg::Restore(c));
        }
        assert_eq!(saves(), antes + 5);
        assert_eq!(a.config.master_volume, VOLUME_PADRAO);
        assert_eq!(a.config.soundboard_volume, VOLUME_PADRAO);
        assert_eq!(a.config.own_soundboard_volume, VOLUME_PADRAO);
        assert_eq!(a.config.sensitivity, Sensitivity::Manual(MANUAL_DEFAULT_DB));
        assert_eq!(a.config.mic_gain, MicGain::Manual(GAIN_DEFAULT_DB));
    }

    #[test]
    fn testar_saida_toca_a_entrada() {
        let mut a = voice_tab();
        chimes();
        let _ = a.update(Msg::TestOutput);
        assert_eq!(chimes(), [Effect::Join]);
    }

    #[test]
    fn ouvir_minha_voz_cai_com_o_motor_de_teste() {
        let mut a = voice_tab();
        let _ = a.update(Msg::Monitor(true));
        assert!(main_of(&mut a).monitor, "espera o motor abrir");
        let _ = a.update(Msg::OpenSettings(Tab::About));
        assert!(!main_of(&mut a).monitor, "trocou de aba");
        let _ = a.update(Msg::OpenSettings(Tab::Voice));
        let _ = a.update(Msg::Monitor(true));
        let _ = a.update(Msg::CloseSettings);
        assert!(!main_of(&mut a).monitor, "fechou o modal");
    }

    /// Na call, o retorno vai pro motor da call, sem atraso extra, e sai dele ao fechar as
    /// configurações e ao sair da call: o motor segue aberto, e a voz seguiria no fone.
    #[test]
    fn ouvir_minha_voz_na_call_liga_e_desliga_no_motor_da_call() {
        use crate::audio::Command;
        let retornos = |r: &std::sync::mpsc::Receiver<Command>| -> Vec<Option<usize>> {
            r.try_iter()
                .filter_map(|c| match c {
                    Command::Monitor(b) => Some(b),
                    _ => None,
                })
                .collect()
        };
        let mut a = in_call(&["Ana"]);
        let (engine, recebido) = Engine::fake();
        call_of(&mut a).engine = Some(engine);
        let _ = a.update(Msg::OpenSettings(Tab::Voice));
        let _ = a.update(Msg::Monitor(true));
        assert!(main_of(&mut a).monitor);
        assert_eq!(retornos(&recebido), [Some(0)], "na call, sem atraso extra");
        let _ = a.update(Msg::CloseSettings);
        assert!(!main_of(&mut a).monitor);
        assert_eq!(retornos(&recebido), [None], "fechou o modal");

        let _ = a.update(Msg::OpenSettings(Tab::Voice));
        let _ = a.update(Msg::Monitor(true));
        let _ = a.update(Msg::Leave);
        assert_eq!(retornos(&recebido), [Some(0), None], "saiu da call");
        assert!(!main_of(&mut a).monitor);
    }

    #[test]
    fn sair_e_trocar_servidor_perguntam_antes() {
        let mut a = voice_app();
        let _ = a.update(Msg::OpenSettings(Tab::Account));
        let _ = a.update(Msg::Confirm(true));
        assert!(main_of(&mut a).confirm);
        let _ = a.update(Msg::Confirm(false));
        assert!(!main_of(&mut a).confirm, "cancelou");
        let _ = a.update(Msg::Confirm(true));
        let _ = a.update(Msg::OpenSettings(Tab::Server));
        assert!(!main_of(&mut a).confirm, "outra aba não herda a pergunta");
        let _ = a.update(Msg::Confirm(true));
        let _ = a.update(Msg::Escape);
        let _ = a.update(Msg::OpenSettings(Tab::Server));
        assert!(!main_of(&mut a).confirm, "reabrir começa sem pergunta");
    }

    #[test]
    fn ganho_automatico_e_manual_guardam_o_valor() {
        use crate::audio::MicGain;
        let mut a = voice_tab();
        assert_eq!(a.config.mic_gain, MicGain::Auto);
        let antes = saves();
        let _ = a.update(Msg::AutoGain(false));
        assert_eq!(a.config.mic_gain, MicGain::Manual(0.0));
        assert_eq!(saves(), antes + 1);
        let _ = a.update(Msg::Gain(6.0));
        assert_eq!(saves(), antes + 1, "grava só ao soltar");
        let _ = a.update(Msg::VolumeDone);
        let _ = a.update(Msg::AutoGain(true));
        assert_eq!(a.config.audio_prefs().mic_gain, MicGain::Auto);
        let _ = a.update(Msg::AutoGain(false));
        assert_eq!(a.config.audio_prefs().mic_gain, MicGain::Manual(6.0));
    }

    #[test]
    fn slider_do_limiar_respeita_a_faixa() {
        use crate::audio::{MANUAL_MAX_DB, MANUAL_MIN_DB, Sensitivity};
        let mut a = voice_tab();
        let _ = a.update(Msg::AutoSensitivity(false));
        let _ = a.update(Msg::Threshold(-900.0));
        assert_eq!(a.config.sensitivity, Sensitivity::Manual(MANUAL_MIN_DB));
        let _ = a.update(Msg::Threshold(15.0));
        assert_eq!(a.config.sensitivity, Sensitivity::Manual(MANUAL_MAX_DB));
    }

    #[test]
    fn config_so_grava_ao_soltar_o_slider() {
        let mut a = voice_tab();
        let _ = a.update(Msg::AutoSensitivity(false));
        let antes = saves();
        for db in [-50.0, -45.0, -42.0] {
            let _ = a.update(Msg::Threshold(db));
        }
        assert_eq!(saves(), antes, "arrastar não grava");
        let _ = a.update(Msg::VolumeDone);
        assert_eq!(saves(), antes + 1);
        let _ = a.update(Msg::AutoSensitivity(true));
        assert_eq!(saves(), antes + 2, "o interruptor grava na hora");
    }

    #[test]
    fn motor_de_teste_abre_so_na_aba_voz_sem_call() {
        let mut a = voice_app();
        let _ = a.update(Msg::OpenSettings(Tab::Account));
        assert!(matches!(probe_of(&mut a), Probe::Off));
        let _ = a.update(Msg::OpenSettings(Tab::Voice));
        assert!(matches!(probe_of(&mut a), Probe::Opening(1)));
        let _ = a.update(Msg::OpenSettings(Tab::Voice));
        assert!(
            matches!(probe_of(&mut a), Probe::Opening(1)),
            "abrir de novo não abre um segundo motor"
        );
        let _ = a.update(Msg::OpenSettings(Tab::About));
        assert!(
            matches!(probe_of(&mut a), Probe::Off),
            "trocar de aba solta"
        );
    }

    #[test]
    fn linha_de_atualizacao_segue_a_conferencia() {
        let mut a = main_app();
        let _ = a.update(Msg::CheckUpdate);
        assert_eq!(main_of(&mut a).check, Some(Check::Searching));
        let _ = a.update(Msg::Updated(Check::Downloading("0.2.0".into())));
        let _ = a.update(Msg::CheckUpdate);
        assert_eq!(
            main_of(&mut a).check,
            Some(Check::Downloading("0.2.0".into())),
            "no meio não começa outra"
        );
        let _ = a.update(Msg::Updated(Check::Busy));
        assert!(main_of(&mut a).checking(), "a ocupada não apaga a linha");
        let _ = a.update(Msg::Updated(Check::Ready("0.2.0".into())));
        assert_eq!(
            main_of(&mut a).update.as_deref(),
            Some("0.2.0"),
            "seta verde"
        );
        let _ = a.update(Msg::Updated(Check::Failed("x".into())));
        assert_eq!(
            main_of(&mut a).update.as_deref(),
            Some("0.2.0"),
            "a seta fica"
        );
    }

    #[test]
    fn fechar_as_configuracoes_solta_o_motor_de_teste() {
        for msg in [Msg::CloseSettings, Msg::Escape] {
            let mut a = voice_tab();
            let _ = a.update(msg);
            assert!(matches!(probe_of(&mut a), Probe::Off));
            assert!(main_of(&mut a).settings.is_none());
        }
    }

    #[test]
    fn motor_de_teste_que_falha_mostra_erro_e_tenta_de_novo_ao_reabrir() {
        let mut a = voice_tab();
        let _ = a.update(Msg::ProbeStarted(1, Err("sem placa".into())));
        assert!(matches!(probe_of(&mut a), Probe::Failed));
        assert!(!main_of(&mut a).meter_clock());
        let _ = a.update(Msg::OpenSettings(Tab::Voice));
        assert!(matches!(probe_of(&mut a), Probe::Opening(2)));
    }

    #[test]
    fn resposta_atrasada_do_motor_de_teste_e_descartada() {
        let mut a = voice_tab();
        let _ = a.update(Msg::CloseSettings);
        let _ = a.update(Msg::ProbeStarted(1, Err("tarde".into())));
        assert!(matches!(probe_of(&mut a), Probe::Off), "aba já fechada");

        let _ = a.update(Msg::OpenSettings(Tab::Voice));
        assert!(matches!(probe_of(&mut a), Probe::Opening(2)));
        let _ = a.update(Msg::ProbeStarted(1, Err("da abertura antiga".into())));
        assert!(
            matches!(probe_of(&mut a), Probe::Opening(2)),
            "outra abertura em andamento não é afetada"
        );
    }

    #[test]
    fn entrar_na_call_solta_o_motor_de_teste_e_nao_abre_outro() {
        let mut a = voice_tab();
        let _ = a.update(Msg::JoinChannel("call".into()));
        assert!(matches!(probe_of(&mut a), Probe::Off));
        assert!(main_of(&mut a).call.is_some());
        let _ = a.update(Msg::ProbeStarted(1, Err("tarde".into())));
        assert!(matches!(probe_of(&mut a), Probe::Off));
        let _ = a.update(Msg::OpenSettings(Tab::Voice));
        assert!(
            matches!(probe_of(&mut a), Probe::Off),
            "com call, a aba usa o motor da call"
        );
    }

    #[test]
    fn fim_da_call_com_a_aba_voz_aberta_volta_a_medir() {
        let mut a = in_call(&["Ana"]);
        let _ = a.update(Msg::OpenSettings(Tab::Voice));
        let id = call_id(&mut a);
        let _ = a.update(Msg::CallEvent(id, call::Event::Ended(End::RoomClosed)));
        assert!(matches!(probe_of(&mut a), Probe::Opening(_)));
    }

    #[test]
    fn sem_medidor_nao_ha_relogio_nem_leitura() {
        let mut a = voice_tab();
        assert!(!main_of(&mut a).meter_clock());
        let _ = a.update(Msg::MeterTick);
        assert_eq!(main_of(&mut a).level, MANUAL_MIN_DB);
        let _ = a.update(Msg::ProbeStarted(1, Err("x".into())));
        let _ = a.update(Msg::MeterTick);
        assert!(!main_of(&mut a).open);
    }

    #[test]
    fn avisos_de_gravacao_e_conexao_seguem_os_eventos() {
        let mut a = voice_app();
        let _ = a.update(Msg::JoinChannel("call".into()));
        let id = call_id(&mut a);
        let _ = a.update(Msg::CallEvent(id, call::Event::Recording(true)));
        let _ = a.update(Msg::CallEvent(id, call::Event::Unstable(true)));
        assert!(call_of(&mut a).recording && call_of(&mut a).unstable);
        // Cair e reconectar apaga o aviso de rede ruim; a gravação vem de novo na sala nova.
        let _ = a.update(Msg::CallEvent(id, call::Event::Reconnecting { attempt: 1 }));
        assert!(call_of(&mut a).recording && !call_of(&mut a).unstable);
        let _ = a.update(Msg::CallEvent(id, call::Event::Recording(false)));
        assert!(!call_of(&mut a).recording);
    }

    fn com_membros(a: &mut App) {
        main_of(a).members = [(1, "Opedro"), (2, "Ana"), (3, "Bruno")]
            .map(|(id, username)| Member {
                id,
                username: username.into(),
                avatar_url: None,
            })
            .to_vec();
    }

    #[test]
    fn menu_de_membro_oferece_chamar_e_mencionar_conforme_o_caso() {
        let mut a = in_call(&["Ana"]);
        com_membros(&mut a);
        let oferta = |a: &mut App, quem: &str| {
            let o = members::items(main_of(a), quem);
            (o.call, o.mention)
        };
        assert_eq!(oferta(&mut a, "Ana"), (None, false), "já está na call");
        assert_eq!(oferta(&mut a, "Bruno"), (Some(3), false));
        assert_eq!(oferta(&mut a, "Opedro"), (None, false), "eu mesmo");
        assert_eq!(oferta(&mut a, "Zé"), (None, false), "sem conta na lista");
        // Com um chat aberto, dá pra mencionar (menos eu).
        let _ = a.update(Msg::Chat(1, chat::Msg::Open));
        assert_eq!(oferta(&mut a, "Ana"), (None, true));
        assert_eq!(oferta(&mut a, "Bruno"), (Some(3), true));
        assert_eq!(oferta(&mut a, "Opedro"), (None, false));
        // Sem call, só mencionar.
        let _ = a.update(Msg::Leave);
        assert_eq!(oferta(&mut a, "Bruno"), (None, true));
        let _ = a.update(Msg::Chat(1, chat::Msg::Close));
        assert_eq!(oferta(&mut a, "Bruno"), (None, false));
    }

    #[test]
    fn menu_de_membro_abre_fecha_chama_e_ignora_resposta_de_outro() {
        use members::Msg as M;
        let mut a = in_call(&["Ana"]);
        com_membros(&mut a);
        let menu = |a: &mut App| main_of(a).member_menu.as_ref().map(|x| x.name.clone());
        let estado = |a: &mut App| format!("{:?}", main_of(a).member_menu.as_ref().unwrap().state);
        let membro = Msg::Member;

        let _ = a.update(membro(M::Open("Bruno".into())));
        assert_eq!(menu(&mut a).as_deref(), Some("Bruno"));
        let _ = a.update(membro(M::Open("Bruno".into())));
        assert_eq!(menu(&mut a), None, "clicar de novo fecha");
        let _ = a.update(membro(M::Open("Bruno".into())));
        let _ = a.update(Msg::Escape);
        assert_eq!(menu(&mut a), None, "Esc fecha");
        let _ = a.update(membro(M::Open("Bruno".into())));
        let _ = a.update(membro(M::Close));
        assert_eq!(menu(&mut a), None, "clique fora fecha");

        let _ = a.update(membro(M::Open("Bruno".into())));
        let _ = a.update(membro(M::Call(3)));
        assert_eq!(estado(&mut a), "Sending");
        // Resposta de outro menu cai fora; a certa mostra o aviso e depois fecha.
        let _ = a.update(membro(M::Sent("Ana".into(), Ok((1, 1)))));
        assert_eq!(estado(&mut a), "Sending");
        let _ = a.update(membro(M::Sent("Bruno".into(), Ok((1, 1)))));
        assert_eq!(estado(&mut a), "Done(\"Chamado enviado\")");
        let _ = a.update(membro(M::Finish("Ana".into())));
        assert!(menu(&mut a).is_some());
        let _ = a.update(membro(M::Finish("Bruno".into())));
        assert_eq!(menu(&mut a), None);

        // Erro: mesma mensagem do painel de chamar, e dá pra tentar de novo.
        let _ = a.update(membro(M::Open("Bruno".into())));
        let _ = a.update(membro(M::Call(3)));
        let espera = Err(Error::TooManyAttempts(1500));
        let _ = a.update(membro(M::Sent("Bruno".into(), espera)));
        assert!(estado(&mut a).contains("Muitos chamados. Tenta de novo em 25 min"));
        let _ = a.update(membro(M::Call(3)));
        assert_eq!(estado(&mut a), "Sending");

        // Mencionar fecha o menu.
        let _ = a.update(Msg::Chat(1, chat::Msg::Open));
        let _ = a.update(membro(M::Open("Ana".into())));
        let _ = a.update(membro(M::Mention("Ana".into())));
        assert_eq!(menu(&mut a), None);
    }

    #[test]
    fn chamar_pessoas_abre_manda_fecha_e_ignora_resposta_velha() {
        let mut a = in_call(&["Ana"]);
        com_membros(&mut a);
        let id = call_id(&mut a);
        let pessoas = Msg::People;

        let _ = a.update(pessoas(people::Msg::Open));
        assert!(call_of(&mut a).people.is_some());
        assert!(call_of(&mut a).menu_open(), "o fundo pega o clique de fora");
        assert!(
            call_of(&mut a).bar_visible(),
            "a barra não some com o painel"
        );
        // Sem ninguém marcado, Chamar não faz nada.
        let _ = a.update(pessoas(people::Msg::Send));
        let estado = |a: &mut App| format!("{:?}", call_of(a).people);
        assert!(estado(&mut a).contains("Idle"), "{}", estado(&mut a));

        let _ = a.update(pessoas(people::Msg::Pick(2)));
        let _ = a.update(pessoas(people::Msg::Send));
        assert!(estado(&mut a).contains("Sending"));
        // Enquanto manda, marcar e mandar de novo não mexe.
        let _ = a.update(pessoas(people::Msg::Pick(3)));
        let _ = a.update(pessoas(people::Msg::Send));
        assert!(estado(&mut a).contains("picked: [2]"), "{}", estado(&mut a));
        // Resposta de outra call, ou de antes, cai fora.
        let _ = a.update(pessoas(people::Msg::Sent(id + 1, Ok((1, 1)))));
        assert!(estado(&mut a).contains("Sending"));
        let _ = a.update(pessoas(people::Msg::Sent(id, Ok((1, 1)))));
        assert!(estado(&mut a).contains("Chamado enviado"));
        let _ = a.update(pessoas(people::Msg::Finish(id + 1)));
        assert!(call_of(&mut a).people.is_some());
        let _ = a.update(pessoas(people::Msg::Finish(id)));
        assert!(call_of(&mut a).people.is_none());

        // Esc e clique fora (CloseVolume) fecham; o botão da barra alterna.
        let _ = a.update(pessoas(people::Msg::Open));
        let _ = a.update(Msg::Escape);
        assert!(call_of(&mut a).people.is_none());
        let _ = a.update(pessoas(people::Msg::Open));
        let _ = a.update(Msg::CloseVolume);
        assert!(call_of(&mut a).people.is_none());
        let _ = a.update(pessoas(people::Msg::Open));
        let _ = a.update(pessoas(people::Msg::Open));
        assert!(call_of(&mut a).people.is_none());

        // Erro: o painel fica aberto, com a lista liberada pra tentar de novo.
        let _ = a.update(pessoas(people::Msg::Open));
        let _ = a.update(pessoas(people::Msg::Pick(2)));
        let _ = a.update(pessoas(people::Msg::Send));
        let _ = a.update(pessoas(people::Msg::Sent(id, Err(Error::Offline))));
        assert!(estado(&mut a).contains("Failed"));
        let _ = a.update(pessoas(people::Msg::Pick(3)));
        assert!(estado(&mut a).contains("Idle") && estado(&mut a).contains("picked: [2, 3]"));
    }

    /// Prints do tema claro e das opções de anel e fundo, em `snapshots/claro-*.png` e
    /// `snapshots/opcoes-*.png`: `cargo test -- --ignored prints_do_claro`. Não apaga os outros.
    #[test]
    #[ignore]
    fn prints_do_claro() {
        use iced::{Settings, Size};
        use iced_test::simulator::Simulator;

        fn print(a: &App, nome: &str) {
            let settings = Settings {
                fonts: theme::FONTS.map(Into::into).to_vec(),
                default_font: theme::BODY,
                ..Settings::default()
            };
            let mut ui = Simulator::with_size(settings, Size::new(1200.0, 760.0), a.view());
            let print = ui.snapshot(&a.theme()).unwrap();
            assert!(
                print
                    .matches_image(format!("snapshots/{nome}.png"))
                    .unwrap()
            );
        }

        let nomes = ["Opedro", "Ana", "Bruno", "Carla"];
        let palco = || {
            let mut a = voice_app();
            let _ = a.update(Msg::JoinChannel("call".into()));
            let id = call_id(&mut a);
            let _ = a.update(Msg::CallEvent(id, call::Event::Connected));
            let lista = nomes
                .iter()
                .enumerate()
                .map(|(i, nome)| {
                    let mut l = voice::test_live(nome, i == 1 || i == 3);
                    l.muted = i == 2 || i == 0;
                    l.is_local = i == 0;
                    l
                })
                .collect();
            let _ = a.update(Msg::CallEvent(id, call::Event::Participants(lista)));
            (a, id)
        };
        let fotos = |a: &mut App| {
            for (nome, cor) in
                nomes
                    .iter()
                    .zip([[82, 38, 15], [121, 82, 88], [255, 216, 69], [110, 75, 45]])
            {
                let foto = ::image::RgbaImage::from_pixel(
                    8,
                    8,
                    ::image::Rgba([cor[0], cor[1], cor[2], 255]),
                );
                let tom = Color::from_rgb8(cor[0], cor[1], cor[2]);
                let m = main_of(a);
                m.avatar_paths.insert((*nome).into(), format!("/{nome}"));
                m.avatars.insert(
                    format!("/{nome}"),
                    (image::Handle::from_rgba(8, 8, foto.into_raw()), tom),
                );
            }
        };

        // Anel e fundo: o padrão, o degradê e o anel recortado, nos dois temas.
        for (tema, prefixo) in [
            (ThemeMode::Dark, "opcoes-escuro"),
            (ThemeMode::Light, "claro"),
        ] {
            for (anel, fundo, nome) in [
                (RingStyle::Continuous, TileBg::Flat, "padrao"),
                (RingStyle::Continuous, TileBg::Gradient, "degrade"),
                (RingStyle::Cut, TileBg::Flat, "recortado"),
            ] {
                let (mut a, _) = palco();
                fotos(&mut a);
                a.config.theme = tema;
                a.config.ring = anel;
                a.config.tile_bg = fundo;
                print(&a, &format!("{prefixo}-{nome}"));
            }
        }

        // Tema claro nas telas principais.
        let (mut a, id) = palco();
        a.config.theme = ThemeMode::Light;
        main_of(&mut a).members = ["Ana", "Bruno", "Opedro", "carlos"]
            .iter()
            .zip(1..)
            .map(|(username, id)| Member {
                id,
                username: (*username).into(),
                avatar_url: None,
            })
            .collect();
        main_of(&mut a).online = HashSet::from(["carlos".to_owned()]);
        print(&a, "claro-palco");
        let _ = a.update(Msg::OpenVolume("Ana".into()));
        print(&a, "claro-palco-volume");
        let _ = a.update(Msg::CloseVolume);

        let _ = a.update(Msg::Soundboard(board::Msg::Open));
        let sons = ["aplausos", "buzina", "grilo", "risada"]
            .iter()
            .zip(1..)
            .map(|(nome, i)| som(i, nome))
            .collect();
        let _ = a.update(Msg::Soundboard(board::Msg::Listed(id, Ok(sons))));
        let _ = tocou(&mut a, "Ana", som(2, "buzina"));
        print(&a, "claro-palco-soundboard");
        let _ = a.update(Msg::Soundboard(board::Msg::Open));
        let _ = a.update(Msg::CloseVolume);

        let fala = |id: &str, from: &str, at: i64, text: &str| crate::talk::Line {
            id: id.into(),
            identity: format!("{from}__1"),
            from: from.into(),
            at,
            text: text.into(),
            mine: false,
        };
        let _ = a.update(Msg::CallEvent(
            id,
            call::Event::Chat(fala("m0", "Ana", 1_700_000_000_000, "Tá no canal geral.")),
        ));
        let _ = a.update(Msg::CallEvent(
            id,
            call::Event::Chat(fala("m1", "Bruno", 1_700_000_060_000, "Achei, valeu!")),
        ));
        let _ = a.update(Msg::Talk(talk::Msg::Open));
        let _ = a.update(Msg::Talk(talk::Msg::Draft("Beleza, entrando".into())));
        print(&a, "claro-palco-chat");
        let _ = a.update(Msg::Talk(talk::Msg::Open));

        let _ = a.update(Msg::FocoOuve("Ana".into()));
        let _ = a.update(Msg::ToggleFoco);
        print(&a, "claro-palco-modo-foco");
        let _ = a.update(Msg::ToggleFoco);

        let mut lista = call_of(&mut a).live.clone().unwrap();
        lista
            .iter_mut()
            .filter(|l| l.name == "Ana")
            .for_each(|l| l.screen_share = true);
        let _ = a.update(Msg::CallEvent(id, call::Event::Participants(lista)));
        print(&a, "claro-palco-transmissao-de-outro");

        // Home com sidebar, fora da call.
        let mut a = voice_app();
        a.config.theme = ThemeMode::Light;
        main_of(&mut a).members = ["Ana", "Bruno", "Opedro", "carlos"]
            .iter()
            .zip(1..)
            .map(|(username, id)| Member {
                id,
                username: (*username).into(),
                avatar_url: None,
            })
            .collect();
        main_of(&mut a).online = HashSet::from(["carlos".to_owned()]);
        print(&a, "claro-principal");
        a.news = true;
        print(&a, "claro-novidades");
        a.news = false;

        for (tab, nome) in [
            (Tab::Voice, "claro-config-voz"),
            (Tab::Appearance, "claro-config-aparencia"),
            (Tab::Profile, "claro-config-perfil"),
            (Tab::Camera, "claro-config-camera"),
            (Tab::Notifications, "claro-config-notificacoes"),
            (Tab::About, "claro-config-sobre"),
        ] {
            main_of(&mut a).settings = Some(tab);
            main_of(&mut a).vault_ok = false;
            if tab == Tab::Voice {
                a.config.input = Some("Microfone USB (hw:1,0)".into());
                main_of(&mut a).devices = Some(Devices {
                    inputs: vec!["Microfone USB (hw:1,0)".into()],
                    outputs: vec!["Alto-falantes".into()],
                });
            }
            print(&a, nome);
        }
        // O seletor de tema aberto na aba nova, no escuro, é o print `config-aparencia`.
        let mut a = voice_app();
        main_of(&mut a).settings = Some(Tab::Appearance);
        print(&a, "opcoes-escuro-config-aparencia");
    }

    /// Gera `snapshots/*.png` sem abrir janela: `cargo test -- --ignored prints`.
    #[test]
    #[ignore]
    fn prints_das_telas() {
        use iced::{Settings, Size};
        use iced_test::simulator::Simulator;

        fn print(a: &App, nome: &str) {
            print_at(a, nome, Size::new(1200.0, 760.0));
        }

        fn print_at(a: &App, nome: &str, size: Size) {
            print_scrolled(a, nome, size, 0.0);
        }

        /// Rola o painel das configurações `lines` linhas pra baixo antes do print.
        fn print_scrolled(a: &App, nome: &str, size: Size, lines: f32) {
            let settings = Settings {
                fonts: theme::FONTS.map(Into::into).to_vec(),
                default_font: theme::BODY,
                ..Settings::default()
            };
            let mut ui = Simulator::with_size(settings, size, a.view());
            if lines > 0.0 {
                ui.point_at(iced::Point::new(
                    size.width / 2.0 + 100.0,
                    size.height / 2.0,
                ));
                let _ = ui.simulate([Event::Mouse(mouse::Event::WheelScrolled {
                    delta: mouse::ScrollDelta::Lines { x: 0.0, y: -lines },
                })]);
            }
            let print = ui.snapshot(&a.theme()).unwrap();
            assert!(
                print
                    .matches_image(format!("snapshots/{nome}.png"))
                    .unwrap()
            );
        }

        let _ = std::fs::remove_dir_all("snapshots");
        let erro = Some("Esse endereço não é um servidor Concord.".to_owned());
        print(
            &app(Screen::Server(ServerForm {
                input: "call.exemplo.com".into(),
                error: erro,
                busy: false,
            })),
            "servidor",
        );
        let mut l = LoginForm::new(
            "https://call.exemplo.com".into(),
            Some("Usuário ou senha inválidos.".into()),
        );
        l.username = "Opedro".into();
        l.password = Secret("segredo".into());
        print(&app(Screen::Login(l)), "login");
        let mut l = LoginForm::new("https://call.exemplo.com".into(), None);
        l.username = "Opedro".into();
        l.password = Secret("segredo".into());
        l.show = true;
        print(&app(Screen::Login(l)), "login-senha-visivel");
        let mut l = LoginForm::new("https://call.exemplo.com".into(), None);
        l.username = "Opedro".into();
        l.password = Secret("segredo".into());
        l.error = Some(too_many(90));
        l.wait = Some(Wait::new(90, Instant::now()));
        print(&app(Screen::Login(l)), "login-bloqueado");
        let mut o = Offline::new("https://call.exemplo.com".into());
        o.wait.left = 23;
        print(&app(Screen::Offline(o)), "offline");
        print(&app(Screen::Connecting), "conectando");
        print(&app(Screen::Stuck), "conectando-cancelar");

        let canal = |id, name: &str, kind| Channel {
            id,
            name: name.into(),
            slug: name.into(),
            kind,
        };
        let pessoa = |name: &str, muted, camera, screen_share| Participant {
            identity: format!("{name}__1"),
            name: name.into(),
            muted,
            camera,
            screen_share,
        };
        let mut a = main_app();
        let m = main_of(&mut a);
        m.channels = vec![
            canal(1, "geral", ChannelKind::Text),
            canal(2, "memes", ChannelKind::Text),
            canal(3, "Call", ChannelKind::Voice),
            canal(4, "Jogando", ChannelKind::Voice),
        ];
        m.presence = Presence::from([(
            "Call".to_owned(),
            vec![
                pessoa("Zé da Silva", true, false, false),
                pessoa("Ana", false, true, false),
                pessoa(
                    "Bruno com nome bem comprido demais pra caber",
                    false,
                    false,
                    true,
                ),
                pessoa("Ana", true, false, false),
            ],
        )]);
        main_of(&mut a).members = [
            "Ana",
            "Bruno com nome bem comprido demais pra caber",
            "Opedro",
            "Zé da Silva",
            "carlos",
            "Dani",
        ]
        .iter()
        .zip(1..)
        .map(|(username, id)| Member {
            id,
            username: (*username).into(),
            avatar_url: None,
        })
        .collect();
        main_of(&mut a).online = HashSet::from(["carlos".to_owned()]);
        print(&a, "principal");
        let _ = a.update(Msg::ToggleMembers);
        print(&a, "principal-membros-fechada");
        let _ = a.update(Msg::ToggleMembers);
        a.news = true;
        print(&a, "novidades");
        a.news_testing = true;
        print(&a, "novidades-em-teste");
        a.news_testing = false;
        a.news = false;

        a.config.toggle_deafen();
        main_of(&mut a).failures = FALHAS_ATE_AVISAR;
        for (tab, nome) in [
            (Tab::Server, "config-servidor"),
            (Tab::Account, "config-conta"),
            (Tab::Profile, "config-perfil"),
            (Tab::Voice, "config-voz"),
            (Tab::Camera, "config-camera"),
            (Tab::Notifications, "config-notificacoes"),
            (Tab::Appearance, "config-aparencia"),
            (Tab::Experimental, "config-experimental"),
            (Tab::About, "config-sobre"),
        ] {
            main_of(&mut a).settings = Some(tab);
            main_of(&mut a).vault_ok = false;
            if tab == Tab::Camera {
                a.config.camera = Some("Webcam HD (/dev/video0)".into());
                a.config.camera_background = crate::camera::Background::Desfoque;
                main_of(&mut a).camera_devices = Some(vec![
                    "Webcam HD (/dev/video0)".into(),
                    "Câmera virtual".into(),
                ]);
            }
            if tab == Tab::Voice {
                a.config.input = Some("Microfone USB (hw:1,0)".into());
                main_of(&mut a).devices = Some(Devices {
                    inputs: vec!["Microfone USB (hw:1,0)".into()],
                    outputs: vec!["Alto-falantes".into()],
                });
            }
            print(&a, nome);
        }
        // Modificador de voz ligado: um preset escolhido, e mexido com todos os sliders à vista.
        main_of(&mut a).settings = Some(Tab::Experimental);
        a.config.voice_fx_on = true;
        a.config.voice_fx = crate::audio::Preset::Robot.fx();
        print(&a, "config-experimental-voz");
        a.config.voice_fx = VoiceFx {
            pitch: 5,
            robot: 40,
            robot_hz: 60,
            radio: 20,
            echo: 30,
            echo_ms: 250,
            reverb: 50,
        };
        print_scrolled(
            &a,
            "config-experimental-voz-fim",
            Size::new(1200.0, 760.0),
            30.0,
        );
        a.config.voice_fx_on = false;
        // Soundboard sem admin: o "Apagar" só no som que a pessoa subiu.
        let _ = a.update(Msg::OpenSettings(Tab::Soundboard));
        main_of(&mut a).user.is_admin = false;
        let mut meu = som(1, "minha buzina");
        meu.uploaded_by = Some(1);
        let mut outro = som(2, "risada da Ana");
        outro.uploaded_by = Some(7);
        let lista = Ok(vec![meu, outro, som(3, "sino de conta apagada")]);
        let _ = a.update(Msg::SoundLibrary(board::Lib::Loaded(lista)));
        print(&a, "config-soundboard");
        let _ = a.update(Msg::SoundLibrary(board::Lib::Delete(1)));
        let erro = Err(Error::Unsupported);
        let _ = a.update(Msg::SoundLibrary(board::Lib::Uploaded(erro)));
        print(&a, "config-soundboard-apagar");
        let _ = a.update(Msg::SoundLibrary(board::Lib::Cancel));
        let _ = a.update(Msg::SoundLibrary(board::Lib::Rename(1)));
        let nome = board::Lib::RenameInput("minha buzina alta".into());
        let _ = a.update(Msg::SoundLibrary(nome));
        print(&a, "config-soundboard-renomear");
        let _ = a.update(Msg::SoundLibrary(board::Lib::RenameCancel));
        let mut cortavel = som(1, "minha buzina");
        cortavel.uploaded_by = Some(1);
        let _ = a.update(Msg::SoundLibrary(board::Lib::Trim(cortavel.clone())));
        print(&a, "config-soundboard-cortar-carregando");
        // 1,5 s: um ataque, um decaimento e uma cauda.
        let pcm: Vec<i16> = (0..72_000)
            .map(|i| {
                let t = i as f32 / 48_000.0;
                let env = if t < 0.3 {
                    t / 0.3
                } else {
                    (-(t - 0.3) * 3.0).exp()
                };
                ((t * 2_200.0).sin() * env * 20_000.0) as i16
            })
            .collect();
        let _ = a.update(Msg::SoundLibrary(board::Lib::TrimLoaded(1, Ok(pcm.into()))));
        let _ = a.update(Msg::SoundLibrary(board::Lib::TrimStart(0.15)));
        let _ = a.update(Msg::SoundLibrary(board::Lib::TrimEnd(1.1)));
        print(&a, "config-soundboard-cortar");
        let _ = a.update(Msg::SoundLibrary(board::Lib::TrimLoaded(
            1,
            Err("sem faixa".into()),
        )));
        print(&a, "config-soundboard-cortar-erro");
        let _ = a.update(Msg::SoundLibrary(board::Lib::TrimClose));
        main_of(&mut a).user.is_admin = true;

        // Perfil: foto trocada, e senha recusada e aceita.
        let _ = a.update(Msg::OpenSettings(Tab::Profile));
        let _ = a.update(Msg::Profile(profile::Msg::Photo(Err(
            "Formato não aceito: use JPG, PNG, WebP ou GIF.".into(),
        ))));
        let _ = a.update(Msg::Profile(profile::Msg::Current(Secret("atual".into()))));
        let _ = a.update(Msg::Profile(profile::Msg::New(Secret("curta".into()))));
        let _ = a.update(Msg::Profile(profile::Msg::Confirm(Secret("curta".into()))));
        let _ = a.update(Msg::Profile(profile::Msg::Changed(Err(
            crate::api::PasswordError::Rejected(
                "A senha tem que ter pelo menos 12 caracteres.".into(),
            ),
        ))));
        print(&a, "config-perfil-erros");
        let _ = a.update(Msg::Profile(profile::Msg::Show));
        print(&a, "config-perfil-senha-visivel");
        let _ = a.update(Msg::Profile(profile::Msg::Changed(Ok(None))));
        let _ = a.update(Msg::Profile(profile::Msg::Photo(Ok(
            "/api/avatars/1?v=a.jpg".into(),
        ))));
        print(&a, "config-perfil-pronto");
        main_of(&mut a).settings = None;

        // Linha do "Procurar atualização": baixando (botão parado), pronta e erro.
        main_of(&mut a).settings = Some(Tab::About);
        main_of(&mut a).check = Some(Check::Downloading("0.2.0".into()));
        print(&a, "sobre-baixando");
        main_of(&mut a).check = Some(Check::Ready("0.2.0".into()));
        main_of(&mut a).update = Some("0.2.0".into());
        print(&a, "sobre-pronta");
        main_of(&mut a).update = None;
        main_of(&mut a).check = Some(Check::Failed(
            "A versão 0.2.0 não abriu neste computador. Fica esta até sair a próxima.".into(),
        ));
        print(&a, "sobre-erro");
        main_of(&mut a).check = None;

        // Sensibilidade de entrada: automático (com voz e em silêncio), manual (abaixo e
        // acima do limiar), erro do motor e a janela mínima.
        main_of(&mut a).settings = Some(Tab::Voice);
        main_of(&mut a).vault_ok = true;
        let voz = |a: &mut App, auto: bool, db: f32, level: f32, open: bool| {
            a.config.set_auto(auto);
            a.config.set_threshold(db);
            let m = main_of(a);
            (m.level, m.open, m.probe) = (level, open, Probe::Off);
        };
        voz(&mut a, true, -40.0, -28.0, true);
        print(&a, "voz-auto-falando");
        voz(&mut a, true, -40.0, -62.0, false);
        print(&a, "voz-auto-silencio");
        a.config.noise = NoiseLevel::Gtcrn;
        print(&a, "voz-gtcrn");
        a.config.noise = NoiseLevel::default();
        voz(&mut a, false, -40.0, -55.0, false);
        print(&a, "voz-manual-abaixo");
        voz(&mut a, false, -40.0, -22.0, true);
        print(&a, "voz-manual-acima");
        print_at(&a, "voz-manual-janela-minima", Size::new(860.0, 560.0));
        // Ganho de entrada manual, com a sensibilidade manual acima mostrando o nível.
        a.config.set_auto_gain(false);
        a.config.set_gain(6.0);
        print(&a, "voz-ganho-manual");
        a.config.set_auto_gain(true);
        voz(&mut a, false, -40.0, -22.0, true);
        main_of(&mut a).probe = Probe::Failed;
        print(&a, "voz-erro");
        // Fim da aba: Testar, Ouvir minha voz e os botões Padrão, parados no padrão e não.
        main_of(&mut a).probe = Probe::Off;
        print_scrolled(&a, "voz-fim-padrao", Size::new(1200.0, 760.0), 30.0);
        a.config.master_volume = 40;
        a.config.soundboard_volume = 50;
        a.config.own_soundboard_volume = 0;
        a.config.set_threshold(-55.0);
        a.config.set_auto_gain(false);
        a.config.set_gain(6.0);
        main_of(&mut a).monitor = true;
        print_scrolled(&a, "voz-fim-mexido", Size::new(1200.0, 760.0), 30.0);
        a.config.master_volume = VOLUME_PADRAO;
        a.config.soundboard_volume = VOLUME_PADRAO;
        a.config.own_soundboard_volume = VOLUME_PADRAO;
        a.config.set_threshold(MANUAL_DEFAULT_DB);
        a.config.set_auto_gain(true);
        main_of(&mut a).monitor = false;

        // Sair e Trocar servidor esperando a confirmação.
        main_of(&mut a).confirm = true;
        main_of(&mut a).settings = Some(Tab::Account);
        print(&a, "config-conta-confirma");
        main_of(&mut a).settings = Some(Tab::Server);
        print(&a, "config-servidor-confirma");
        let _ = a.update(Msg::JoinChannel("Call".into()));
        main_of(&mut a).confirm = true;
        print(&a, "config-servidor-confirma-na-call");
        print_at(
            &a,
            "config-servidor-confirma-janela-minima",
            Size::new(860.0, 560.0),
        );

        // Palco: 1, 4 e 9 pessoas, com quem fala e quem está mudo.
        let nomes = [
            "Opedro",
            "Ana",
            "Bruno com nome bem comprido demais",
            "Carla",
            "Duda",
            "Edu",
            "Fabi",
            "Gabi",
            "Hugo",
            "Iara",
            "Jota",
        ];
        let palco = |n: usize| {
            let mut a = voice_app();
            let _ = a.update(Msg::JoinChannel("call".into()));
            let id = call_id(&mut a);
            let _ = a.update(Msg::CallEvent(id, call::Event::Connected));
            let lista = nomes[..n]
                .iter()
                .enumerate()
                .map(|(i, nome)| {
                    let mut l = voice::test_live(nome, i == 1 || i == 3);
                    l.muted = i == 2 || i == 0;
                    l.is_local = i == 0;
                    l
                })
                .collect();
            let _ = a.update(Msg::CallEvent(id, call::Event::Participants(lista)));
            (a, id)
        };
        for (n, nome) in [
            (1, "palco-1"),
            (4, "palco-4"),
            (9, "palco-9"),
            (11, "palco-11"),
        ] {
            print(&palco(n).0, nome);
        }
        // Transmissão da Ana com 1, 3 e 5 espectadores, vista de quem não assiste.
        for (quantos, nome) in [
            (1, "tela-1-espectador"),
            (3, "tela-3-espectadores"),
            (5, "tela-5-espectadores"),
        ] {
            let (mut a, id) = palco(7);
            let mut lista = call_of(&mut a).live.clone().unwrap();
            lista
                .iter_mut()
                .filter(|l| l.name == "Ana")
                .for_each(|l| l.screen_share = true);
            let _ = a.update(Msg::CallEvent(id, call::Event::Participants(lista)));
            let quem = nomes[2..2 + quantos]
                .iter()
                .map(|n| format!("{n}__1"))
                .collect();
            let _ = a.update(Msg::CallEvent(
                id,
                call::Event::Viewers(HashMap::from([("Ana__1".to_owned(), quem)])),
            ));
            print(&a, nome);
        }
        // Fotos sintéticas: o fundo do tile toma a cor dominante de cada uma.
        let (mut a, _) = palco(4);
        for (nome, cor) in
            nomes
                .iter()
                .zip([[82, 38, 15], [121, 82, 88], [255, 216, 69], [110, 75, 45]])
        {
            let foto =
                ::image::RgbaImage::from_pixel(8, 8, ::image::Rgba([cor[0], cor[1], cor[2], 255]));
            let tom = Color::from_rgb8(cor[0], cor[1], cor[2]);
            let m = main_of(&mut a);
            m.avatar_paths.insert((*nome).into(), format!("/{nome}"));
            m.avatars.insert(
                format!("/{nome}"),
                (image::Handle::from_rgba(8, 8, foto.into_raw()), tom),
            );
        }
        print(&a, "palco-cores");
        // Câmera ligada: o quadro cobre o tile, em 16:9 e em 4:3, com o anel por cima.
        let (mut a, id) = palco(4);
        let lista = nomes[..4]
            .iter()
            .enumerate()
            .map(|(i, nome)| {
                let mut l = voice::test_live(nome, i == 1);
                l.is_local = i == 0;
                l.camera = i == 1 || i == 2;
                l
            })
            .collect();
        let _ = a.update(Msg::CallEvent(id, call::Event::Participants(lista)));
        for (who, h) in [
            ("Ana__1", 360),
            ("Bruno com nome bem comprido demais__1", 480),
        ] {
            let _ = a.update(Msg::CameraReady(who.into(), Some(alocada(640, h))));
        }
        print(&a, "palco-camera");
        // Minha câmera ligada: o botão aceso na barra e a prévia no meu tile.
        let (mut a, id) = palco(4);
        let lista = nomes[..4]
            .iter()
            .enumerate()
            .map(|(i, nome)| {
                let mut l = voice::test_live(nome, i == 1);
                l.is_local = i == 0;
                l.camera = i == 0;
                l
            })
            .collect();
        let _ = a.update(Msg::CallEvent(id, call::Event::Participants(lista)));
        let camera = call::Event::Camera(crate::camera::State::On);
        let _ = a.update(Msg::CallEvent(id, camera));
        let _ = a.update(Msg::CameraReady(
            "Opedro__1".into(),
            Some(alocada(640, 360)),
        ));
        print(&a, "palco-camera-propria");
        let (mut a, id) = palco(4);
        let _ = a.update(Msg::CallEvent(id, call::Event::Reconnecting { attempt: 3 }));
        let _ = a.update(Msg::OpenVolume("Ana".into()));
        a.config.volumes.insert("Ana".into(), 0);
        print(&a, "palco-reconectando-volume");
        let _ = a.update(Msg::CallEvent(id, call::Event::Connected));
        let _ = a.update(Msg::ToggleDeafen);
        a.config.volumes.insert("Ana".into(), 40);
        print(&a, "palco-surdo-volume");
        a.config.volumes.insert("Ana".into(), 100);
        print(&a, "palco-volume-200");

        // Soundboard: painel com os sons e o aviso de quem tocou, vazio, com erro, o aviso com
        // o painel fechado e o volume da soundboard no cartão da pessoa.
        let (mut a, id) = palco(4);
        let _ = a.update(Msg::Soundboard(board::Msg::Open));
        let sons = [
            "aplausos",
            "buzina",
            "grilo",
            "nome comprido demais pra caber num botão",
            "risada",
            "sino",
            "tambor",
            "uau",
        ]
        .iter()
        .zip(1..)
        .map(|(nome, i)| som(i, nome))
        .collect();
        let _ = a.update(Msg::Soundboard(board::Msg::Listed(id, Ok(sons))));
        let _ = tocou(&mut a, "Ana", som(2, "buzina"));
        print(&a, "palco-soundboard");
        print_at(
            &a,
            "palco-soundboard-janela-minima",
            Size::new(860.0, 560.0),
        );
        let _ = a.update(Msg::Soundboard(board::Msg::Listed(id, Ok(Vec::new()))));
        print(&a, "palco-soundboard-vazio");
        let erro = Err("Offline".to_owned());
        let _ = a.update(Msg::Soundboard(board::Msg::Listed(id, erro)));
        print(&a, "palco-soundboard-erro");
        let _ = a.update(Msg::CloseVolume);
        print(&a, "palco-soundboard-aviso");

        // Chat da call: vazio, com conversa e com mensagem comprida, e a barra com não lida.
        let _ = a.update(Msg::CloseVolume);
        let fala = |id: &str, from: &str, at: i64, text: &str| crate::talk::Line {
            id: id.into(),
            identity: format!("{from}__1"),
            from: from.into(),
            at,
            text: text.into(),
            mine: false,
        };
        let dia = 1_700_000_000_000;
        let _ = a.update(Msg::CallEvent(
            id,
            call::Event::Chat(fala("m0", "Ana", dia, "Alguém viu o link da reunião?")),
        ));
        print(&a, "palco-chat-nao-lida");
        let _ = a.update(Msg::Talk(talk::Msg::Open));
        print(&a, "palco-chat-uma");
        for (i, (quem, texto)) in [
            ("Ana", "Tá no canal geral, fixado lá em cima."),
            (
                "Zé da Silva",
                "Achei, valeu! https://exemplo.com/reuniao/2026/12/07/planejamento-trimestral",
            ),
            ("Zé da Silva", "Já abro a transmissão da tela."),
        ]
        .into_iter()
        .enumerate()
        {
            let linha = fala(
                &format!("m{}", i + 1),
                quem,
                dia + 60_000 * (i as i64 + 1),
                texto,
            );
            let _ = a.update(Msg::CallEvent(id, call::Event::Chat(linha)));
        }
        let _ = a.update(Msg::Talk(talk::Msg::Draft("Beleza, entrando".into())));
        print(&a, "palco-chat-conversa");
        let _ = a.update(Msg::CloseVolume);
        let _ = a.update(Msg::OpenVolume("Ana".into()));
        a.config.volumes.insert("Ana".into(), 40);
        a.config.volumes.insert(Config::soundboard_key("Ana"), 0);
        print(&a, "palco-volume-soundboard");

        // Avisos da web: selo de quem não me ouve, gravação e conexão instável (no meu tile).
        let (mut a, id) = palco(4);
        let mut lista = call_of(&mut a).live.clone().unwrap();
        lista[1].not_hearing_me = true;
        let _ = a.update(Msg::CallEvent(id, call::Event::Participants(lista)));
        let _ = a.update(Msg::CallEvent(id, call::Event::Recording(true)));
        let _ = a.update(Msg::CallEvent(id, call::Event::Unstable(true)));
        print(&a, "palco-avisos");

        // Chamar pessoas: com duas marcadas, no limite de 10, enviando, enviado e com erro.
        let (mut a, id) = palco(4);
        let todos = [
            "Opedro",
            "Ana",
            "Bruno",
            "Carla",
            "Duda",
            "Edu",
            "Fabi",
            "Gabi",
            "Hugo",
            "Iara",
            "Jota",
            "Zé da Silva com nome bem comprido demais",
        ];
        main_of(&mut a).members = todos
            .iter()
            .zip(1..)
            .map(|(username, id)| Member {
                id,
                username: (*username).into(),
                avatar_url: None,
            })
            .collect();
        let _ = a.update(Msg::People(people::Msg::Open));
        for quem in [2, 4] {
            let _ = a.update(Msg::People(people::Msg::Pick(quem)));
        }
        print(&a, "chamar-marcados");
        print_at(&a, "chamar-janela-minima", Size::new(860.0, 560.0));
        // Desmarca as duas e marca as 10 últimas: a Ana, de fora, fica travada.
        for quem in [2, 4].into_iter().chain(3..13) {
            let _ = a.update(Msg::People(people::Msg::Pick(quem)));
        }
        print(&a, "chamar-limite");
        let _ = a.update(Msg::People(people::Msg::Send));
        print(&a, "chamar-enviando");
        let _ = a.update(Msg::People(people::Msg::Sent(id, Ok((10, 7)))));
        print(&a, "chamar-enviado");
        let _ = a.update(Msg::People(people::Msg::Finish(id)));
        assert!(call_of(&mut a).people.is_none(), "o aviso fecha o painel");
        let _ = a.update(Msg::People(people::Msg::Open));
        let _ = a.update(Msg::People(people::Msg::Pick(2)));
        let _ = a.update(Msg::People(people::Msg::Send));
        let espera = Err(Error::TooManyAttempts(1500));
        let _ = a.update(Msg::People(people::Msg::Sent(id, espera)));
        print(&a, "chamar-limite-de-chamados");

        // Menu de um membro, com call e chat abertos: chamar, mencionar, enviando e erro.
        let (mut a, id) = palco(4);
        let _ = id;
        main_of(&mut a).members = [
            "Ana",
            "Bruno com nome bem comprido demais pra caber",
            "Opedro",
            "Zé da Silva",
            "carlos",
            "Dani",
        ]
        .iter()
        .zip(1..)
        .map(|(username, id)| Member {
            id,
            username: (*username).into(),
            avatar_url: None,
        })
        .collect();
        main_of(&mut a).presence = Presence::from([(
            "Jogando".to_owned(),
            vec![pessoa("Zé da Silva", false, false, false)],
        )]);
        let _ = a.update(Msg::Chat(1, chat::Msg::Open));
        let _ = a.update(Msg::Member(members::Msg::Open("Dani".into())));
        print(&a, "membros-menu");
        let _ = a.update(Msg::Member(members::Msg::Call(6)));
        print(&a, "membros-menu-chamando");
        let espera = Err(Error::TooManyAttempts(1500));
        let _ = a.update(Msg::Member(members::Msg::Sent("Dani".into(), espera)));
        print(&a, "membros-menu-erro");

        // Transmissão: painel de qualidade, seletor do sistema, no ar e falha.
        let (mut a, id) = palco(4);
        a.config.share_quality = Quality::Media;
        let _ = a.update(Msg::ShareButton);
        print(&a, "tela-painel");
        print_at(&a, "tela-painel-janela-minima", Size::new(860.0, 560.0));
        // Com fonte lembrada: a do portal (Linux) e uma janela de título longo (Windows).
        for (title, nome) in [
            ("A mesma janela", "tela-painel-de-novo"),
            (
                "Concord - chamada de voz self-hosted, sem anúncio - Google Chrome",
                "tela-painel-de-novo-longo",
            ),
        ] {
            a.config.share_last = Some(crate::share::Source {
                window: true,
                title: title.into(),
                token: Some("t".into()),
                ..Default::default()
            });
            print(&a, nome);
        }
        a.config.share_last = None;
        // Clique de verdade: a camada do painel não pode tampar a barra de baixo.
        let settings = Settings {
            fonts: theme::FONTS.map(Into::into).to_vec(),
            default_font: theme::BODY,
            ..Settings::default()
        };
        // Seletor do Windows, que no Linux não abre: nome comprido corta na miniatura.
        let janela = |id, title: &str| {
            let source = crate::share::Source {
                window: true,
                id,
                title: title.into(),
                ..Default::default()
            };
            (source, None)
        };
        call_of(&mut a).set_share_tab(true);
        call_of(&mut a).set_share_sources(
            vec![
                janela(
                    1,
                    "Concord - chamada de voz self-hosted, sem anúncio - Google Chrome",
                ),
                janela(2, "Spotify"),
                janela(3, "WWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWW"),
                janela(4, "Planilha de gastos de novembro.xlsx - Excel"),
            ],
            None,
        );
        if let Screen::Main(m) = &a.screen {
            let seletor = stage::picker(m.call.as_ref().unwrap(), &a.config);
            let mut ui = Simulator::with_size(settings.clone(), Size::new(660.0, 480.0), seletor);
            let foto = ui.snapshot(&a.theme()).unwrap();
            assert!(foto.matches_image("snapshots/tela-seletor.png").unwrap());
        }
        call_of(&mut a).set_share_tab(false);
        let mut ui = Simulator::with_size(settings, Size::new(1200.0, 760.0), a.view());
        ui.click("Transmitir").unwrap();
        ui.click("Sair").unwrap();
        let cliques: Vec<Msg> = ui.into_messages().collect();
        assert!(
            // Com o painel aberto, clicar na barra só fecha o painel: o Sair não chega.
            matches!(cliques[..], [Msg::ShareStart, Msg::CloseVolume]),
            "{cliques:?}"
        );
        let _ = a.update(Msg::ShareStart);
        share(&mut a, ShareState::Choosing);
        print(&a, "tela-escolhendo");
        let lista = nomes[..4]
            .iter()
            .enumerate()
            .map(|(i, nome)| {
                let mut l = voice::test_live(nome, false);
                l.is_local = i == 0;
                l.screen_share = i == 0;
                l
            })
            .collect();
        let _ = a.update(Msg::CallEvent(id, call::Event::Participants(lista)));
        share(&mut a, ShareState::Live);
        print(&a, "tela-transmitindo");
        call_of(&mut a).own = Some(alocada(480, 270));
        print(&a, "tela-propria");
        let _ = a.update(Msg::Focus(false));
        print(&a, "tela-propria-pausada");
        let _ = a.update(Msg::Focus(true));
        audio(&mut a, Choice::All, &["Google Chrome", "Spotify"], false);
        let _ = a.update(Msg::ShareMenu);
        print(&a, "tela-menu-audio-ligado");
        audio(&mut a, Choice::Silent, &[], false);
        print(&a, "tela-menu-audio-mudo");
        let (mut a, _) = palco(4);
        share(&mut a, ShareState::Failed);
        print(&a, "tela-falha");

        // Assistindo a transmissão da Carla: Tela cheia e mudo no canto, junto do Parar.
        let (mut a, id) = palco(4);
        let mut lista = call_of(&mut a).live.clone().unwrap();
        lista
            .iter_mut()
            .find(|l| l.name == "Carla")
            .unwrap()
            .screen_share = true;
        let _ = a.update(Msg::CallEvent(id, call::Event::Participants(lista)));
        let _ = a.update(Msg::Watch(Some("Carla__1".into())));
        call_of(&mut a).screen = Some(alocada(640, 360));
        print(&a, "tela-assistindo");
        a.config.volumes.insert(Config::screen_key("Carla"), 0);
        print(&a, "tela-assistindo-mudo");
        // Carla mutada pra mim: o botão fixo na sidebar fica à esquerda do LIVE.
        let _ = a.update(Msg::MutePerson("Carla".into()));
        print(&a, "sidebar-mudo-live");

        // Modo foco: faixa vermelha com quem segue audível, e a marca no cartão da pessoa.
        let (mut a, _) = palco(4);
        let _ = a.update(Msg::FocoOuve("Ana".into()));
        let _ = a.update(Msg::ToggleFoco);
        print(&a, "palco-modo-foco");
        let _ = a.update(Msg::OpenVolume("Bruno com nome bem comprido demais".into()));
        print(&a, "palco-modo-foco-volume");
        let _ = a.update(Msg::CloseVolume);
        let _ = a.update(Msg::FocoOuve("Ana".into()));
        print_at(&a, "palco-modo-foco-ninguem", Size::new(860.0, 560.0));

        // Modo teatro e tela cheia, e o cartaz quando a transmissão acaba.
        let (mut a, id) = palco(4);
        let mut lista = call_of(&mut a).live.clone().unwrap();
        lista
            .iter_mut()
            .find(|l| l.name == "Carla")
            .unwrap()
            .screen_share = true;
        let _ = a.update(Msg::CallEvent(id, call::Event::Participants(lista.clone())));
        let _ = a.update(Msg::Watch(Some("Carla__1".into())));
        call_of(&mut a).screen = Some(alocada(640, 360));
        let _ = a.update(Msg::ToggleTheater);
        print(&a, "teatro");
        let _ = a.update(Msg::ToggleFoco);
        let _ = a.update(Msg::ToggleFullscreen);
        print(&a, "teatro-tela-cheia-foco");
        let _ = a.update(Msg::ToggleFoco);
        let _ = a.update(Msg::Escape);
        let _ = a.update(Msg::Escape);
        lista
            .iter_mut()
            .find(|l| l.name == "Carla")
            .unwrap()
            .screen_share = false;
        let _ = a.update(Msg::CallEvent(id, call::Event::Participants(lista.clone())));
        print(&a, "tela-encerrada");
        let _ = a.update(Msg::CloseEnded);
        call_of(&mut a).ended = Some(voice::Ended {
            identity: "Carla__1".into(),
            name: "Carla".into(),
            frame: None,
        });
        print_at(&a, "tela-encerrada-sem-quadro", Size::new(860.0, 560.0));

        let mut a = voice_app();
        let _ = a.update(Msg::JoinChannel("call".into()));
        print(&a, "palco-conectando");
        let id = call_id(&mut a);
        let _ = a.update(Msg::CallEvent(id, call::Event::Ended(End::RoomClosed)));
        print(&a, "home-aviso");

        // Home com gente em voz: cartão com "+N" e o "Voltar pra" de um canal vazio; depois o
        // aviso de desistência, com "Tentar de novo" no lugar do "Voltar pra".
        let mut a = voice_app();
        a.config.last_voice = Some("jogando".into());
        let na_call = nomes[..8].iter().map(|n| pessoa(n, false, false, false));
        main_of(&mut a).presence = Presence::from([
            ("call".to_owned(), na_call.collect()),
            ("jogando".to_owned(), vec![]),
        ]);
        print(&a, "home-cartoes");
        let m = main_of(&mut a);
        m.notice = Some("Não foi possível reconectar à call.".into());
        m.notice_retry = Some("call".into());
        print(&a, "home-tentar-de-novo");

        // Sidebar com call e chat aberto: bloco "Em call", pílula de `@` e mudo por pessoa.
        let (mut a, id) = palco(4);
        call_of(&mut a).since -= Duration::from_secs(3600 + 7 * 60 + 9);
        let _ = a.update(Msg::MutePerson("Carla".into()));
        let m = main_of(&mut a);
        m.channels
            .push(canal(4, "memes e piadas", ChannelKind::Text));
        m.mentions.insert(4, 3);
        let _ = a.update(Msg::Chat(1, chat::Msg::Open));
        print(&a, "sidebar-call-chat");
        a.config.sidebar_width = SIDEBAR_MIN;
        main_of(&mut a).mentions.insert(4, 120);
        let _ = a.update(Msg::CallEvent(id, call::Event::Reconnecting { attempt: 1 }));
        print(&a, "sidebar-call-reconectando-estreita");
        // Mouse na linha da Ana: aparece o botão de mudo.
        a.config.sidebar_width = 288.0;
        let settings = iced::Settings {
            fonts: theme::FONTS.map(Into::into).to_vec(),
            default_font: theme::BODY,
            ..iced::Settings::default()
        };
        let mut ui = Simulator::with_size(settings, Size::new(1200.0, 760.0), a.view());
        let ponto = iced::Point::new(150.0, 281.0);
        ui.point_at(ponto);
        let _ = ui.simulate([Event::Mouse(mouse::Event::CursorMoved { position: ponto })]);
        let print = ui.snapshot(&a.theme()).unwrap();
        assert!(
            print
                .matches_image("snapshots/sidebar-hover-mudo.png")
                .unwrap()
        );
        admin_tests::prints();
    }

    mod admin_tests;
}
