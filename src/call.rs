//! Conexão com a sala do LiveKit: entrar, publicar o mic, ouvir os outros e reconectar.
use std::{
    collections::{HashMap, HashSet},
    fmt,
    future::Future,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use futures_util::StreamExt;
use livekit::{
    DataPacket, DisconnectReason, Room, RoomEvent, RoomOptions,
    data_stream::api::SendTextOptions,
    options::TrackPublishOptions,
    participant::{ConnectionQuality, LocalParticipant, Participant},
    publication::{LocalTrackPublication, RemoteTrackPublication},
    track::{
        LocalAudioTrack, LocalTrack, RemoteTrack, RemoteVideoTrack, TrackSource, VideoQuality,
    },
    webrtc::{
        audio_source::native::NativeAudioSource,
        audio_stream::native::NativeAudioStream,
        prelude::{AudioFrame, AudioSourceOptions, RtcAudioSource, VideoFormatType},
        video_frame::BoxVideoFrame,
        video_stream::native::NativeVideoStream,
    },
};
use tokio::{
    sync::{
        mpsc::{self, UnboundedReceiver, UnboundedSender},
        watch,
    },
    task::JoinHandle,
    time::{Instant, sleep, sleep_until, timeout},
};

use crate::api::{self, Client};
use crate::audio::{Engine, Meter, MicFrames, RATE};
use crate::camera;
use crate::config::Config;
use crate::health::{self, Alive};
use crate::share::{self, Capturer, Choice, Quality};
use crate::soundboard::{self, Wire};
use crate::talk;

pub(crate) mod stats;

/// Máximo de tentativas de reconexão, como na web.
pub const MAX_ATTEMPTS: u32 = 10;

/// Atributo de participante com os nomes que esta pessoa deixou em volume zero.
const MUTED_ATTRIBUTE: &str = "concord.muted";
/// Modo foco da web: `on:` e os nomes que a pessoa ainda ouve, ou vazio com o foco desligado.
const FOCUS_ATTRIBUTE: &str = "concord.focus";
const MUTED_DEBOUNCE: Duration = Duration::from_millis(300);
/// Atributo de participante com os sids das transmissões que esta pessoa assiste: igual
/// ao `concord.watching` da web (sids da tela, ordenados, separados por vírgula).
const WATCHING_ATTRIBUTE: &str = "concord.watching";
/// Sem isso um `close()` travado seguraria o `Ended` pra sempre.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// Quem está na sala agora. O local vem primeiro.
#[derive(Clone, Debug, PartialEq)]
pub struct Live {
    pub identity: String,
    pub name: String,
    pub is_local: bool,
    pub muted: bool,
    pub camera: bool,
    pub screen_share: bool,
    pub speaking: bool,
    /// Esta pessoa não me ouve: me deixou em volume zero ou está em modo foco sem me incluir.
    pub not_hearing_me: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum End {
    /// A pessoa saiu.
    Left,
    /// Esta conta entrou de outro lugar com a mesma instalação.
    Duplicate,
    /// Removida da sala.
    Removed,
    /// Sala fechada no servidor.
    RoomClosed,
    /// Sessão vencida ao pedir token.
    Unauthorized,
    /// Esgotou as tentativas, ou a sala recusou entrar.
    GaveUp,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Connected,
    /// Caiu e está tentando voltar: tentativa `attempt` de [`MAX_ATTEMPTS`]. Zero é a
    /// retomada do próprio SDK, que vem antes das nossas tentativas.
    Reconnecting {
        attempt: u32,
    },
    /// A sala está sendo gravada (`active_recording` do LiveKit). Vem ao entrar e a cada mudança.
    Recording(bool),
    /// A minha conexão está ruim (`Poor` ou `Lost`), como o aviso do site.
    Unstable(bool),
    /// Lista inteira, a cada mudança.
    Participants(Vec<Live>),
    /// Quem assiste a transmissão de cada um: identity de quem transmite -> identities de
    /// quem assiste, o local primeiro. Só entra quem tem espectador.
    Viewers(HashMap<String, Vec<String>>),
    Share(share::State),
    /// O que a transmissão mostrou no primeiro quadro, pra lembrar. `None`: esquecer.
    ShareChosen(Option<share::Source>),
    /// Áudio da transmissão no ar: a escolha e os apps tocando.
    ShareAudio(share::View),
    /// Andamento da própria câmera.
    Camera(camera::State),
    /// Prévia pequena da transmissão de alguém, pela identity: um quadro só.
    Preview(String, Picture),
    /// Alguém tocou um som da soundboard. `by` é o nome, a chave do volume dela.
    Sound {
        by: String,
        sound: api::Sound,
    },
    /// Alguém apertou o "Parar" da soundboard.
    SoundStop,
    /// Mensagem do chat da call, do site ou de outro app.
    Chat(talk::Line),
    /// Último evento da call.
    Ended(End),
}

enum Cmd {
    Mute(bool),
    MutedPeople(Vec<String>),
    /// Valor de `concord.focus`, já codificado.
    Focus(String),
    /// Identity de quem assistir; `None` para de assistir.
    Watch(Option<String>),
    /// Mensagem da soundboard já pronta, pra todos. Sem sala, se perde, como no site.
    Soundboard(Vec<u8>),
    /// Mensagem do chat da call: o id, que a tela também usa, e o texto.
    Chat(String, String),
    Leave,
    /// Queda simulada pelo SDK, pra bancada.
    #[cfg(test)]
    Simulate(livekit::SimulateScenario),
}

/// Quadro de transmissão em RGBA: o assistido, inteiro, ou a prévia, pequena.
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Bytes,
}

/// Largura da prévia. Esticada no tile, ela mesma fica borrada.
const PREVIEW_WIDTH: u32 = 96;

/// Buffers de quadro que voltam quando a interface solta a imagem, pro próximo quadro
/// reusar. Um `Vec` novo por quadro (8 MB em 1080p), alocado numa thread e solto noutra,
/// ficava preso nas arenas do glibc: a RAM subia enquanto assistia e não voltava.
#[derive(Clone, Default)]
struct Pool(Arc<Shelf>);

/// Os buffers parados. Ao cair, tira do contador de saúde o que eles ocupavam.
#[derive(Default)]
struct Shelf(Mutex<Vec<Vec<u8>>>);

impl Drop for Shelf {
    fn drop(&mut self) {
        let shelf = self.0.get_mut().unwrap_or_else(|e| e.into_inner());
        let bytes: usize = shelf.iter().map(Vec::capacity).sum();
        health::add(FRAME_BYTES, -(bytes as i64));
    }
}

/// Contador de saúde com a memória de todos os buffers de quadro, em uso ou parados.
const FRAME_BYTES: &str = "quadros_bytes";

/// Dono do buffer dentro do `Bytes`: ao cair o último, devolve o buffer pro [`Pool`].
struct Pooled(Vec<u8>, Pool);

impl AsRef<[u8]> for Pooled {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for Pooled {
    fn drop(&mut self) {
        let buffer = std::mem::take(&mut self.0);
        self.1.0.0.lock().unwrap().push(buffer);
    }
}

impl Picture {
    /// Quadro já em RGBA, da câmera própria.
    pub(crate) fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Self {
        Self {
            width,
            height,
            rgba: Bytes::from(rgba),
        }
    }

    /// Quadro do WebRTC em RGBA, num buffer do `pool`. ABGR do libyuv é R, G, B, A na
    /// memória: o RGBA do iced.
    fn of(frame: &BoxVideoFrame, pool: &Pool) -> Self {
        let (width, height) = (frame.buffer.width(), frame.buffer.height());
        let mut rgba = pool.0.0.lock().unwrap().pop().unwrap_or_default();
        let before = rgba.capacity();
        rgba.resize((width * height * 4) as usize, 0);
        health::add(FRAME_BYTES, rgba.capacity() as i64 - before as i64);
        let stride = width * 4;
        frame.buffer.to_argb(
            VideoFormatType::ABGR,
            &mut rgba,
            stride,
            width as i32,
            height as i32,
        );
        Self {
            width,
            height,
            rgba: Bytes::from_owner(Pooled(rgba, pool.clone())),
        }
    }

    /// Reduzida pra [`PREVIEW_WIDTH`], na mesma proporção.
    fn preview(&self) -> Self {
        let width = PREVIEW_WIDTH.min(self.width).max(1);
        let height = (self.height * width / self.width.max(1)).max(1);
        let full = image::RgbaImage::from_raw(self.width, self.height, self.rgba.to_vec())
            .unwrap_or_default();
        Self {
            width,
            height,
            rgba: image::imageops::thumbnail(&full, width, height)
                .into_raw()
                .into(),
        }
    }
}

/// Último quadro da transmissão assistida. A interface pega no relógio dela: quadro que
/// ela não chegou a desenhar é trocado pelo novo, sem fila.
#[derive(Clone, Default)]
pub struct Screen(Arc<(Mutex<Option<Picture>>, AtomicU64)>);

impl Screen {
    pub fn take(&self) -> Option<Picture> {
        let picture = self.0.0.lock().unwrap().take();
        if picture.is_some() {
            self.0.1.fetch_add(1, Ordering::Relaxed);
        }
        picture
    }

    fn put(&self, picture: Picture) {
        *self.0.0.lock().unwrap() = Some(picture);
    }

    fn clear(&self) {
        self.0.0.lock().unwrap().take();
    }

    /// Quadros que a interface já pegou pra desenhar, desde o começo.
    fn taken(&self) -> u64 {
        self.0.1.load(Ordering::Relaxed)
    }
}

/// Último quadro da câmera de cada pessoa, pela identity. Como na [`Screen`], quadro que a
/// interface não pegou é trocado pelo novo.
#[derive(Clone, Default)]
pub struct Cameras(Arc<Mutex<HashMap<String, Picture>>>);

impl Cameras {
    pub fn take(&self, identity: &str) -> Option<Picture> {
        self.0.lock().unwrap().remove(identity)
    }

    fn put(&self, identity: &str, picture: Picture) {
        self.0.lock().unwrap().insert(identity.to_owned(), picture);
    }
}

/// Camada pedida da câmera dos outros. Do site vem VP9 em 720p: a média é 640x360, o
/// tamanho de um tile numa janela comum.
// ponytail: camada fixa. Sozinho em janela grande fica meio borrado, e com 9 tiles vem mais
// que o tile mostra. Pra seguir o tile, `update_video_dimensions` com o tamanho dele.
const CAMERA_QUALITY: VideoQuality = VideoQuality::Medium;

#[derive(Clone)]
pub struct Call {
    cmd: UnboundedSender<Cmd>,
    share: UnboundedSender<share::Cmd>,
    camera: UnboundedSender<camera::Cmd>,
    camera_preview: camera::Preview,
    engine: Engine,
    screen: Screen,
    cameras: Cameras,
    preview: share::Preview,
}

impl fmt::Debug for Call {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Call").finish_non_exhaustive()
    }
}

impl Call {
    /// Conecta em segundo plano. `install_id` é o sufixo fixo da identity. `mic` são
    /// os blocos que o [`Engine::start`] devolveu; a call os consome até acabar.
    pub fn join(
        client: Client,
        slug: String,
        install_id: String,
        engine: Engine,
        mic: MicFrames,
        mic_muted: bool,
    ) -> (Call, UnboundedReceiver<Event>) {
        Self::join_with(
            client,
            slug,
            install_id,
            engine,
            mic,
            mic_muted,
            share::desktop,
        )
    }

    /// [`Call::join`] com a captura trocável, pra bancada publicar sem abrir o portal.
    pub(crate) fn join_with(
        client: Client,
        slug: String,
        install_id: String,
        engine: Engine,
        mic: MicFrames,
        mic_muted: bool,
        capture: Capturer,
    ) -> (Call, UnboundedReceiver<Event>) {
        // Fecha o mic antes de qualquer coisa: entrar nunca abre o mic sozinho.
        if mic_muted {
            engine.set_mic_muted(true);
        }
        let (tx, events) = mpsc::unbounded_channel();
        let (cmd, rx) = mpsc::unbounded_channel();
        let (share, share_rx) = mpsc::unbounded_channel();
        let (camera, camera_rx) = mpsc::unbounded_channel();
        let (room, room_rx) = watch::channel(None);
        let (states, audio, chosen, filming) = (tx.clone(), tx.clone(), tx.clone(), tx.clone());
        let camera_preview = camera::Preview::default();
        let filming_room = room_rx.clone();
        let preview = share::Preview::default();
        let sharing = share::run(
            share_rx,
            room_rx,
            capture,
            preview.clone(),
            move |state| {
                let _ = states.send(Event::Share(state));
            },
            move |view| {
                let _ = audio.send(Event::ShareAudio(view));
            },
            move |source| {
                let _ = chosen.send(Event::ShareChosen(source));
            },
        );
        let filming = camera::run(
            camera_rx,
            filming_room,
            camera::device,
            camera_preview.clone(),
            move |state| {
                let _ = filming.send(Event::Camera(state));
            },
        );
        let sharing = async move {
            tokio::join!(sharing, filming);
        };
        let task = Task {
            client,
            slug,
            install_id,
            tx,
            room,
        };
        let (speech_tx, speech_rx) = mpsc::unbounded_channel();
        let (peek_tx, peek_rx) = mpsc::unbounded_channel();
        let screen = Screen::default();
        let cameras = Cameras::default();
        let ctl = Ctl {
            rx,
            engine: engine.clone(),
            muted: mic_muted,
            people: Vec::new(),
            focus: String::new(),
            watching: None,
            screen: screen.clone(),
            cameras: cameras.clone(),
            peek_tx,
            peek_rx,
            speech_tx,
            speech_rx,
        };
        tokio::spawn(task.run(ctl, mic, AbortOnDrop(tokio::spawn(sharing))));
        let call = Call {
            cmd,
            share,
            camera,
            camera_preview,
            engine,
            screen,
            cameras,
            preview,
        };
        (call, events)
    }

    /// Assiste a transmissão de `identity`, com o áudio dela, ou para com `None`. Os
    /// quadros chegam em [`Call::screen`].
    pub fn watch(&self, identity: Option<String>) {
        let _ = self.cmd.send(Cmd::Watch(identity));
    }

    pub fn screen(&self) -> &Screen {
        &self.screen
    }

    /// Câmera de quem está com ela ligada, assinada ao entrar.
    pub fn cameras(&self) -> &Cameras {
        &self.cameras
    }

    /// Prévia da própria transmissão, pro tile local.
    pub fn preview(&self) -> &share::Preview {
        &self.preview
    }

    pub fn set_mic_muted(&self, muted: bool) {
        // Mutar vale na hora, sem esperar a tarefa; desmutar passa pela tarefa, que
        // abre a faixa antes do motor.
        if muted {
            self.engine.set_mic_muted(true);
        }
        let _ = self.cmd.send(Cmd::Mute(muted));
    }

    /// Toca um som pra todos. Quem manda toca o próprio som: a mensagem não volta.
    pub fn play_sound(&self, sound: &api::Sound) {
        let _ = self.cmd.send(Cmd::Soundboard(Wire::play(sound)));
    }

    /// Manda uma mensagem pro chat da call, como o chat do site. Quem manda põe a própria
    /// linha na tela: a mensagem não volta.
    pub fn send_chat(&self, id: String, text: String) {
        let _ = self.cmd.send(Cmd::Chat(id, text));
    }

    /// Corta os sons da soundboard na máquina de todo mundo.
    pub fn stop_sounds(&self) {
        let _ = self.cmd.send(Cmd::Soundboard(Wire::stop()));
    }

    /// Nomes com voz em zero: vai pro atributo `concord.muted`.
    pub fn set_muted_people(&self, names: Vec<String>) {
        let _ = self.cmd.send(Cmd::MutedPeople(names));
    }

    /// Modo foco: anuncia `concord.focus` (`on:` e os nomes que seguem audíveis, ou vazio
    /// com o foco desligado), no mesmo formato do site.
    pub fn set_focus(&self, on: bool, allowed: &[String]) {
        let _ = self.cmd.send(Cmd::Focus(encode_focus(on, allowed)));
    }

    /// Abre a captura; o andamento vem em [`Event::Share`] e o do áudio, se `audio`, em
    /// [`Event::ShareAudio`].
    pub fn start_share(&self, quality: Quality, audio: bool, target: Option<share::Source>) {
        let _ = self.share.send(share::Cmd::Start(quality, audio, target));
    }

    /// Troca o que sai sem parar a transmissão: `target` no Windows; no Linux, `None` abre
    /// o portal. Cancelar mantém o que já saía.
    pub fn swap_share(&self, target: Option<share::Source>) {
        let _ = self.share.send(share::Cmd::Swap(target));
    }

    pub fn choose_share_audio(&self, choice: Choice) {
        let _ = self.share.send(share::Cmd::Audio(choice));
    }

    /// Liga a própria câmera; o andamento vem em [`Event::Camera`]. Já ligada, só troca o fundo
    /// (e a câmera, se `device` for outra).
    pub fn start_camera(&self, device: Option<String>, background: camera::Background) {
        let _ = self.camera.send(camera::Cmd::Start(device, background));
    }

    pub fn stop_camera(&self) {
        let _ = self.camera.send(camera::Cmd::Stop);
    }

    /// Troca o fundo da câmera ligada, sem reabrir.
    pub fn set_camera_background(&self, background: camera::Background) {
        let _ = self.camera.send(camera::Cmd::Background(background));
    }

    /// Quadro mais novo da própria câmera, pro tile local.
    pub fn camera_preview(&self) -> &camera::Preview {
        &self.camera_preview
    }

    pub fn stop_share(&self) {
        let _ = self.share.send(share::Cmd::Stop);
    }

    /// Sai de forma limpa, com `room.close()`. Termina em `Ended(End::Left)`.
    pub fn leave(&self) {
        self.stop_share();
        self.stop_camera();
        let _ = self.cmd.send(Cmd::Leave);
    }

    #[cfg(test)]
    pub(crate) fn simulate(&self, scenario: livekit::SimulateScenario) {
        let _ = self.cmd.send(Cmd::Simulate(scenario));
    }
}

// --- Regras puras ------------------------------------------------------------

/// Motivo de desconexão definitivo vira o fim da call. Desconhecido é transitório,
/// como na web (`isDefinitiveDisconnect`).
fn definitive(reason: DisconnectReason) -> Option<End> {
    match reason {
        DisconnectReason::ClientInitiated => Some(End::Left),
        DisconnectReason::DuplicateIdentity => Some(End::Duplicate),
        DisconnectReason::ParticipantRemoved => Some(End::Removed),
        DisconnectReason::RoomDeleted | DisconnectReason::RoomClosed => Some(End::RoomClosed),
        _ => None,
    }
}

/// `8 min 40 s`, `12.3 s`: duração pro log.
fn human(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        format!("{:.1} s", d.as_secs_f32())
    } else if secs < 3600 {
        format!("{} min {} s", secs / 60, secs % 60)
    } else {
        format!("{} h {} min", secs / 3600, secs / 60 % 60)
    }
}

/// Espera antes da tentativa `attempt` (a primeira é 1): `min(2000·2^n, 30000)` ms.
fn backoff(attempt: u32) -> Duration {
    let n = attempt.saturating_sub(1).min(10);
    Duration::from_millis((2000u64 << n).min(30_000))
}

/// Quem tocou um som, como o volume dela é guardado: o nome, ou a identity sem o sufixo da
/// instalação. Sem nenhum dos dois, "alguém", como no site.
fn sender(identity: &str, name: &str) -> String {
    let who = if name.is_empty() {
        identity.split("__").next().unwrap_or_default()
    } else {
        name
    };
    if who.is_empty() { "alguém" } else { who }.to_owned()
}

/// Nomes ordenados e sem repetição, separados por vírgula: igual a `encodeMuted` da web.
fn encode_muted(names: &[String]) -> String {
    let mut v: Vec<&str> = names.iter().map(String::as_str).collect();
    v.sort_unstable();
    v.dedup();
    v.join(",")
}

/// `encodeFocus` da web: vazio com o foco desligado; ligado, `on:` e os nomes, mesmo sem
/// ninguém (foco ligado sem ninguém é um estado real).
fn encode_focus(on: bool, allowed: &[String]) -> String {
    if on {
        format!("on:{}", encode_muted(allowed))
    } else {
        String::new()
    }
}

/// Sids ordenados e sem repetição, separados por vírgula: o valor de `concord.watching`.
fn encode_watching(sids: &[String]) -> String {
    encode_muted(sids)
}

/// Lê um `concord.watching`: vazio e pedaços vazios não contam, como na web.
fn parse_watching(value: &str) -> impl Iterator<Item = &str> {
    value.split(',').filter(|s| !s.is_empty())
}

/// Quem assiste a transmissão de cada pessoa. `shares` é cada transmissor com os sids da
/// tela dele; `watchers` é cada pessoa com o `concord.watching` dela, na ordem em que
/// aparecem os avatares. Quem anuncia o sid de uma tela conta como espectador dela.
fn viewers_by_sharer(
    shares: &[(String, Vec<String>)],
    watchers: &[(String, String)],
) -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for (sharer, sids) in shares {
        for (who, attr) in watchers {
            let list = out.entry(sharer.clone()).or_default();
            if !list.contains(who) && parse_watching(attr).any(|s| sids.iter().any(|x| x == s)) {
                list.push(who.clone());
            }
        }
        if out.get(sharer).is_some_and(Vec::is_empty) {
            out.remove(sharer);
        }
    }
    out
}

/// Monta uma pessoa a partir das publicações. Sem mic publicado conta como mudo, a
/// mesma regra do servidor em `/api/channels/presence`.
fn live(
    identity: String,
    name: String,
    is_local: bool,
    pubs: impl IntoIterator<Item = (TrackSource, bool)>,
    speaking: bool,
) -> Live {
    let (mut mic_open, mut camera, mut screen_share) = (false, false, false);
    for (source, muted) in pubs {
        match source {
            TrackSource::Microphone => mic_open |= !muted,
            TrackSource::Camera => camera |= !muted,
            TrackSource::Screenshare => screen_share = true,
            _ => {}
        }
    }
    Live {
        name: if name.is_empty() {
            identity.clone()
        } else {
            name
        },
        identity,
        is_local,
        muted: !mic_open,
        camera,
        screen_share,
        speaking: speaking && mic_open,
        not_hearing_me: false,
    }
}

/// Lê `concord.muted`: vazio e pedaços vazios não contam, como `parseMuted` da web.
fn parse_names(value: &str) -> impl Iterator<Item = &str> {
    value.split(',').filter(|s| !s.is_empty())
}

/// A pessoa com estes atributos não me ouve? Mesma regra do `useAudibility` da web: me
/// silenciou (`concord.muted`) ou está em foco (`concord.focus` = `on:` + nomes) sem eu na
/// lista. Foco sem o prefixo `on:` é desligado. Ensurdecer não é anunciado pela web.
fn not_hearing(attrs: &HashMap<String, String>, me: &str) -> bool {
    let muted = attrs
        .get(MUTED_ATTRIBUTE)
        .is_some_and(|v| parse_names(v).any(|n| n == me));
    let excluded = attrs
        .get(FOCUS_ATTRIBUTE)
        .and_then(|v| v.strip_prefix("on:"))
        .is_some_and(|v| !parse_names(v).any(|n| n == me));
    muted || excluded
}

/// O aviso de conexão do site acende em `Poor` e `Lost`, não nas oscilações Good/Excellent.
fn unstable(quality: ConnectionQuality) -> bool {
    matches!(quality, ConnectionQuality::Poor | ConnectionQuality::Lost)
}

/// Local primeiro; os outros em ordem estável, pra lista não pular de lugar.
fn roster(local: Live, mut remotes: Vec<Live>) -> Vec<Live> {
    remotes.sort_by_cached_key(|p| (p.name.to_lowercase(), p.identity.clone()));
    let mut all = vec![local];
    all.extend(remotes);
    all
}

// --- Tarefa da call ----------------------------------------------------------

struct Task {
    client: Client,
    slug: String,
    install_id: String,
    tx: UnboundedSender<Event>,
    /// Sala atual, pra transmissão: ao mudar, ela republica sem abrir o seletor.
    room: watch::Sender<Option<LocalParticipant>>,
}

/// Estado que atravessa as reconexões.
struct Ctl {
    rx: UnboundedReceiver<Cmd>,
    engine: Engine,
    /// Último estado pedido do mic.
    muted: bool,
    people: Vec<String>,
    focus: String,
    /// Quem está sendo assistido: vale entre reconexões.
    watching: Option<String>,
    screen: Screen,
    cameras: Cameras,
    /// Sid da tela cuja prévia já saiu: a assinatura pode ser solta.
    peek_tx: UnboundedSender<String>,
    peek_rx: UnboundedReceiver<String>,
    /// Quem começou ou parou de falar, medido no PCM.
    speech_tx: UnboundedSender<(String, bool)>,
    speech_rx: UnboundedReceiver<(String, bool)>,
}

enum Fail {
    Unauthorized,
    Leave,
    Retry,
}

enum Outcome {
    End(End),
    /// Caiu por motivo transitório.
    Dropped,
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Voice {
    identity: String,
    _task: AbortOnDrop,
}

/// Uma conexão com a sala. Soltar a sessão solta as faixas e as vozes.
/// Limiares de fala em RMS de 0 a 1: o gate de quem fala já zerou o silêncio, então
/// aqui basta saber se tem sinal. A queda segura 150 ms, pra não piscar entre palavras.
const SPEECH_RISE: f32 = 0.01;
const SPEECH_FALL: f32 = 0.005;
const SPEECH_HOLD: usize = RATE as usize * 150 / 1000;

/// Chave da pessoa local em [`Session::speaking`].
const LOCAL: &str = "";

/// Anel de fala das faixas remotas, medido no PCM que chega, como o site faz. O
/// `ActiveSpeakersChanged` dá uma volta pelo servidor, com o intervalo de agregação dele,
/// e chega atrasado. O anel local vem do [`Meter`].
#[derive(Default)]
struct Speech {
    on: bool,
    quiet: usize,
}

impl Speech {
    /// Devolve o estado novo quando ele muda.
    fn update(&mut self, block: &[i16]) -> Option<bool> {
        let energy: f32 = block.iter().map(|s| (*s as f32 / 32768.0).powi(2)).sum();
        let rms = (energy / block.len().max(1) as f32).sqrt();
        if rms >= SPEECH_RISE {
            self.quiet = 0;
            return (!std::mem::replace(&mut self.on, true)).then_some(true);
        }
        if !self.on || rms >= SPEECH_FALL {
            return None;
        }
        self.quiet += block.len();
        if self.quiet < SPEECH_HOLD {
            return None;
        }
        *self = Self::default();
        Some(false)
    }
}

struct Session {
    room: Room,
    events: UnboundedReceiver<RoomEvent>,
    mic: LocalTrackPublication,
    voices: HashMap<String, Voice>,
    last: Vec<Live>,
    /// Último `concord.muted` enviado nesta sala.
    sent_muted: String,
    /// Último `concord.focus` enviado nesta sala.
    sent_focus: String,
    /// Último `concord.watching` enviado nesta sala; também vale como o valor local, que
    /// o servidor só devolve depois.
    sent_watching: String,
    /// Último mapa de espectadores emitido.
    last_viewers: HashMap<String, Vec<String>>,
    /// Desde quando o SDK está retomando a conexão.
    reconnecting: Option<Instant>,
    /// Últimos `Recording` e `Unstable` emitidos, pra só avisar mudança.
    recording: bool,
    unstable: bool,
    speaking: HashSet<String>,
    /// Vídeo e áudio da transmissão assistida, por sid da publicação.
    watched: HashMap<String, AbortOnDrop>,
    /// Telas assinadas só pra tirar a prévia, por sid.
    peeks: HashMap<String, AbortOnDrop>,
    /// Câmeras, por sid: o mesmo par de dono e tarefa da voz.
    cameras: HashMap<String, Voice>,
    /// Contadores da última leitura das estatísticas do WebRTC.
    stats: stats::Last,
}

impl Ctl {
    /// Roda `fut` atendendo os comandos; `None` se pediram pra sair antes de acabar.
    async fn or_leave<T>(&mut self, fut: impl Future<Output = T>) -> Option<T> {
        tokio::pin!(fut);
        loop {
            tokio::select! {
                r = &mut fut => return Some(r),
                cmd = self.rx.recv() => match cmd {
                    None | Some(Cmd::Leave) => return None,
                    Some(Cmd::Mute(m)) => {
                        self.muted = m;
                        self.engine.set_mic_muted(m);
                    }
                    Some(Cmd::MutedPeople(p)) => self.people = p,
                    Some(Cmd::Focus(f)) => self.focus = f,
                    Some(Cmd::Watch(w)) => self.watching = w,
                    Some(Cmd::Soundboard(_) | Cmd::Chat(..)) => {}
                    #[cfg(test)]
                    Some(Cmd::Simulate(_)) => {}
                }
            }
        }
    }
}

/// Contadores de saúde das tarefas que recebem mídia: uma por faixa assinada.
const VIDEO_TASKS: &str = "tarefas_video";
const AUDIO_TASKS: &str = "tarefas_audio";

/// Vídeo da transmissão assistida, quadro a quadro, até a tarefa cair.
fn stream_screen(video: RemoteVideoTrack, screen: Screen) -> AbortOnDrop {
    let mut stream = NativeVideoStream::new(video.rtc_track());
    AbortOnDrop(tokio::spawn(async move {
        let _alive = Alive::new(VIDEO_TASKS);
        let pool = Pool::default();
        while let Some(frame) = stream.next().await {
            screen.put(Picture::of(&frame, &pool));
        }
    }))
}

/// Câmera de alguém, quadro a quadro, até a tarefa cair. Ao cair, leva junto o quadro que
/// sobrou: o `abort` não para um quadro no meio, então limpar por fora ainda deixaria um.
fn stream_camera(video: RemoteVideoTrack, identity: String, cameras: Cameras) -> AbortOnDrop {
    struct Clear(Cameras, String);
    impl Drop for Clear {
        fn drop(&mut self) {
            self.0.take(&self.1);
        }
    }
    let mut stream = NativeVideoStream::new(video.rtc_track());
    AbortOnDrop(tokio::spawn(async move {
        let _alive = Alive::new(VIDEO_TASKS);
        let camera = Clear(cameras, identity);
        let pool = Pool::default();
        while let Some(frame) = stream.next().await {
            camera.0.put(&camera.1, Picture::of(&frame, &pool));
        }
    }))
}

/// Um quadro só, reduzido pra prévia, e avisa pela `done` que a assinatura pode cair.
fn peek(
    video: RemoteVideoTrack,
    identity: String,
    sid: String,
    events: &UnboundedSender<Event>,
    done: &UnboundedSender<String>,
) -> AbortOnDrop {
    let mut stream = NativeVideoStream::new(video.rtc_track());
    let (events, done) = (events.clone(), done.clone());
    AbortOnDrop(tokio::spawn(async move {
        let _alive = Alive::new(VIDEO_TASKS);
        if let Some(frame) = stream.next().await {
            let preview = Picture::of(&frame, &Pool::default()).preview();
            let _ = events.send(Event::Preview(identity, preview));
        }
        let _ = done.send(sid);
    }))
}

/// Faixas que todo mundo assina ao entrar: a voz e a câmera.
fn always_subscribed(source: TrackSource) -> bool {
    matches!(source, TrackSource::Microphone | TrackSource::Camera)
}

/// Faixas que só são assinadas por quem clicou em Assistir: a tela, o áudio de app do
/// desktop, pelo nome, e o áudio da tela do navegador, que chega como `ScreenshareAudio`
/// sem nome.
fn is_watch_track(source: TrackSource, name: &str) -> bool {
    matches!(
        source,
        TrackSource::Screenshare | TrackSource::ScreenshareAudio
    ) || name == share::TRACK
}

/// Fechar o motor antes da faixa, abrir a faixa antes do motor: nenhum bloco sai
/// por uma faixa que ainda não está no estado certo.
fn apply_mute(engine: &Engine, mic: Option<&LocalTrackPublication>, muted: bool) {
    if muted {
        engine.set_mic_muted(true);
        if let Some(m) = mic {
            m.mute();
        }
    } else {
        if let Some(m) = mic {
            m.unmute();
        }
        engine.set_mic_muted(false);
    }
}

/// Dono do `MicFrames`: manda cada bloco pra faixa da sala atual, ou descarta se
/// não há sala.
async fn forward_mic(
    mut mic: MicFrames,
    meter: Meter,
    source: watch::Receiver<Option<NativeAudioSource>>,
    speech: UnboundedSender<(String, bool)>,
) {
    let mut speaking = false;
    while let Some(block) = mic.recv().await {
        // O anel local é o próprio limitador: acende quando o mic está saindo pra sala.
        let open = meter.open();
        if open != speaking {
            speaking = open;
            let _ = speech.send((LOCAL.to_owned(), open));
        }
        let Some(src) = source.borrow().clone() else {
            continue;
        };
        let frame = AudioFrame {
            samples_per_channel: block.len() as u32,
            data: block.into(),
            sample_rate: RATE,
            num_channels: 1,
        };
        let _ = src.capture_frame(&frame).await;
    }
}

async fn wait_until(deadline: Option<Instant>) {
    match deadline {
        Some(d) => sleep_until(d).await,
        None => std::future::pending().await,
    }
}

impl Task {
    fn emit(&self, event: Event) {
        let _ = self.tx.send(event);
    }

    async fn run(self, mut ctl: Ctl, mic: MicFrames, sharing: AbortOnDrop) {
        let (source, source_rx) = watch::channel(None);
        let speech = ctl.speech_tx.clone();
        let meter = ctl.engine.meter();
        let _forward = AbortOnDrop(tokio::spawn(forward_mic(mic, meter, source_rx, speech)));
        let started = Instant::now();
        let end = self.lifecycle(&mut ctl, &source).await;
        log!(
            "sala: fim da call em {} ({end:?}) depois de {}",
            self.slug,
            human(started.elapsed())
        );
        // Faixa e vozes já caíram aqui: `Ended` é sempre o último evento. Soltar a tarefa
        // da tela para a captura também nos fins que não passam por `leave`.
        drop(sharing);
        self.emit(Event::Ended(end));
    }

    async fn lifecycle(
        &self,
        ctl: &mut Ctl,
        source: &watch::Sender<Option<NativeAudioSource>>,
    ) -> End {
        let mut attempt = 0;
        // Desde quando caiu, pra dizer quanto ficou fora ao voltar.
        let mut down: Option<Instant> = None;
        loop {
            match self.connect(ctl, source).await {
                Ok(mut session) => {
                    attempt = 0;
                    match down.take() {
                        Some(t) => log!(
                            "sala: conectou em {} depois de {} fora",
                            self.slug,
                            human(t.elapsed())
                        ),
                        None => log!("sala: conectou em {}", self.slug),
                    }
                    self.emit(Event::Connected);
                    let outcome = self.serve(&mut session, ctl).await;
                    source.send_replace(None);
                    self.room.send_replace(None);
                    drop(session);
                    if let Outcome::End(end) = outcome {
                        return end;
                    }
                }
                Err(Fail::Unauthorized) => return End::Unauthorized,
                Err(Fail::Leave) => return End::Left,
                Err(Fail::Retry) => {}
            }
            down.get_or_insert_with(Instant::now);
            attempt += 1;
            if attempt > MAX_ATTEMPTS {
                return End::GaveUp;
            }
            log!("sala: reconectando, tentativa {attempt}");
            self.emit(Event::Reconnecting { attempt });
            if ctl.or_leave(sleep(backoff(attempt))).await.is_none() {
                return End::Left;
            }
        }
    }

    /// Token novo a cada tentativa: o de 5 min já pode ter vencido.
    async fn connect(
        &self,
        ctl: &mut Ctl,
        source: &watch::Sender<Option<NativeAudioSource>>,
    ) -> Result<Session, Fail> {
        let details = ctl
            .or_leave(self.client.connection_details(&self.slug, &self.install_id))
            .await
            .ok_or(Fail::Leave)?
            .map_err(|e| match e {
                api::Error::Unauthorized => Fail::Unauthorized,
                _ => Fail::Retry,
            })?;
        let mut options = RoomOptions::default();
        options.auto_subscribe = false;
        let (room, events) = ctl
            .or_leave(Room::connect(
                &details.server_url,
                &details.participant_token,
                options,
            ))
            .await
            .ok_or(Fail::Leave)?
            .map_err(|_| Fail::Retry)?;

        // Fila zero: entrega direto. Com fila, o mudo demoraria o tamanho dela pra valer.
        let src = NativeAudioSource::new(AudioSourceOptions::default(), RATE, 1, 0);
        let track =
            LocalAudioTrack::create_audio_track("microphone", RtcAudioSource::Native(src.clone()));
        let options = TrackPublishOptions {
            source: TrackSource::Microphone,
            ..Default::default()
        };
        let mic = match room
            .local_participant()
            .publish_track(LocalTrack::Audio(track), options)
            .await
        {
            Ok(p) => p,
            Err(_) => {
                let _ = room.close().await;
                return Err(Fail::Retry);
            }
        };
        // Publica mudo antes de a faixa receber o primeiro bloco.
        apply_mute(&ctl.engine, Some(&mic), ctl.muted);
        source.send_replace(Some(src));
        self.room.send_replace(Some(room.local_participant()));

        Ok(Session {
            room,
            events,
            mic,
            voices: HashMap::new(),
            last: Vec::new(),
            sent_muted: String::new(),
            sent_focus: String::new(),
            sent_watching: String::new(),
            last_viewers: HashMap::new(),
            reconnecting: None,
            recording: false,
            unstable: false,
            speaking: HashSet::new(),
            watched: HashMap::new(),
            peeks: HashMap::new(),
            cameras: HashMap::new(),
            stats: stats::Last::default(),
        })
    }

    async fn serve(&self, s: &mut Session, ctl: &mut Ctl) -> Outcome {
        s.subscribe_all(ctl.watching.as_deref());
        s.peek_all(ctl.watching.as_deref());
        s.send_muted(&ctl.people);
        s.send_focus(&ctl.focus);
        s.send_watching(ctl.watching.as_deref());
        self.set_recording(s);
        self.refresh(s);
        let mut debounce: Option<Instant> = None;
        let every = crate::log::every(stats::EVERY);
        let mut stats_tick = tokio::time::interval_at(Instant::now() + every, every);
        loop {
            tokio::select! {
                event = s.events.recv() => {
                    // Canal fechado sem `Disconnected`: queda sem motivo, transitória.
                    let Some(event) = event else { return Outcome::Dropped };
                    if let Some(outcome) = self.on_event(s, ctl, event) {
                        return outcome;
                    }
                }
                Some((who, on)) = ctl.speech_rx.recv() => {
                    if on {
                        s.speaking.insert(who);
                    } else {
                        s.speaking.remove(&who);
                    }
                    self.refresh(s);
                }
                cmd = ctl.rx.recv() => match cmd {
                    Some(Cmd::Mute(m)) => {
                        ctl.muted = m;
                        apply_mute(&ctl.engine, Some(&s.mic), m);
                        self.refresh(s);
                    }
                    Some(Cmd::MutedPeople(p)) => {
                        ctl.people = p;
                        debounce = Some(Instant::now() + MUTED_DEBOUNCE);
                    }
                    Some(Cmd::Focus(f)) => {
                        ctl.focus = f;
                        s.send_focus(&ctl.focus);
                    }
                    Some(Cmd::Watch(w)) => {
                        s.watch(ctl, w);
                        s.send_watching(ctl.watching.as_deref());
                        self.refresh(s);
                    }
                    Some(Cmd::Soundboard(payload)) => s.send_sound(payload),
                    Some(Cmd::Chat(id, text)) => s.send_chat(id, text),
                    #[cfg(test)]
                    Some(Cmd::Simulate(scenario)) => {
                        let _ = s.room.simulate_scenario(scenario).await;
                    }
                    None | Some(Cmd::Leave) => return Outcome::End(s.close().await),
                },
                Some(sid) = ctl.peek_rx.recv() => s.end_peek(ctl, &sid),
                // Em outra tarefa: o `get_stats` passa pela thread de sinalização do WebRTC.
                _ = stats_tick.tick() => {
                    tokio::spawn(stats::log(s.stat_tracks(ctl), s.stats.clone()));
                }
                _ = wait_until(debounce) => {
                    debounce = None;
                    s.send_muted(&ctl.people);
                }
                // A interface soltou o receptor: sai limpo, sem ninguém pra avisar.
                _ = self.tx.closed() => return Outcome::End(s.close().await),
            }
        }
    }

    fn on_event(&self, s: &mut Session, ctl: &Ctl, event: RoomEvent) -> Option<Outcome> {
        log_event(&event);
        match &event {
            RoomEvent::Disconnected { reason } => {
                return Some(match definitive(*reason) {
                    Some(end) => Outcome::End(end),
                    None => Outcome::Dropped,
                });
            }
            RoomEvent::TrackPublished { publication, .. }
                if always_subscribed(publication.source()) =>
            {
                publication.set_subscribed(true);
            }
            RoomEvent::TrackPublished {
                publication,
                participant,
            } if is_watch_track(publication.source(), &publication.name())
                && ctl.watching.as_deref() == Some(participant.identity().as_str()) =>
            {
                publication.set_subscribed(true);
            }
            // Tela nova de quem não está sendo assistido: assina só pra tirar a prévia.
            RoomEvent::TrackPublished { publication, .. }
                if publication.source() == TrackSource::Screenshare =>
            {
                publication.set_subscribed(true);
            }
            RoomEvent::TrackSubscribed {
                track: RemoteTrack::Video(video),
                publication,
                participant,
            } if publication.source() == TrackSource::Screenshare => {
                let sid = publication.sid().to_string();
                let identity = participant.identity().to_string();
                if ctl.watching.as_deref() == Some(identity.as_str()) {
                    s.watched
                        .insert(sid, stream_screen(video.clone(), ctl.screen.clone()));
                } else {
                    let task = peek(video.clone(), identity, sid.clone(), &self.tx, &ctl.peek_tx);
                    s.peeks.insert(sid, task);
                }
            }
            RoomEvent::TrackSubscribed {
                track: RemoteTrack::Video(video),
                publication,
                participant,
            } if publication.source() == TrackSource::Camera => {
                // Sem simulcast o SDK só reclama no log: vem a única camada que tem.
                if publication.simulcasted() {
                    publication.set_video_quality(CAMERA_QUALITY);
                }
                let identity = participant.identity().to_string();
                let task = stream_camera(video.clone(), identity.clone(), ctl.cameras.clone());
                s.cameras.insert(
                    publication.sid().to_string(),
                    Voice {
                        identity,
                        _task: task,
                    },
                );
            }
            RoomEvent::TrackSubscribed {
                track: RemoteTrack::Audio(audio),
                publication,
                participant,
            } if is_watch_track(publication.source(), &publication.name())
                && ctl.watching.as_deref() == Some(participant.identity().as_str()) =>
            {
                let sid = publication.sid().to_string();
                s.watched.remove(&sid);
                let name = participant.name();
                let name = if name.is_empty() {
                    participant.identity().to_string()
                } else {
                    name
                };
                // Chave própria: o volume da transmissão não mexe no da voz.
                let mut sink = ctl.engine.add_voice(sid.clone(), Config::screen_key(&name));
                let mut stream = NativeAudioStream::new(audio.rtc_track(), RATE as i32, 1);
                let task = tokio::spawn(async move {
                    let _alive = Alive::new(AUDIO_TASKS);
                    while let Some(frame) = stream.next().await {
                        sink.push(&frame.data);
                    }
                });
                s.watched.insert(sid, AbortOnDrop(task));
            }
            RoomEvent::TrackSubscribed {
                track: RemoteTrack::Audio(audio),
                publication,
                participant,
            } if publication.source() == TrackSource::Microphone => {
                let sid = publication.sid().to_string();
                // Solta a voz antiga antes: a mesma chave não pode sair do mixer
                // depois de a nova entrar.
                s.voices.remove(&sid);
                let identity = participant.identity().to_string();
                let name = participant.name();
                let name = if name.is_empty() {
                    identity.clone()
                } else {
                    name
                };
                s.speaking.remove(&identity);
                let mut sink = ctl.engine.add_voice(sid.clone(), name);
                let mut stream = NativeAudioStream::new(audio.rtc_track(), RATE as i32, 1);
                let speech = ctl.speech_tx.clone();
                let who = identity.clone();
                let task = tokio::spawn(async move {
                    let _alive = Alive::new(AUDIO_TASKS);
                    let mut detector = Speech::default();
                    while let Some(frame) = stream.next().await {
                        if let Some(on) = detector.update(&frame.data) {
                            let _ = speech.send((who.clone(), on));
                        }
                        sink.push(&frame.data);
                    }
                });
                s.voices.insert(
                    sid,
                    Voice {
                        identity,
                        _task: AbortOnDrop(task),
                    },
                );
            }
            // O último quadro de antes de mutar não pisca no tile quando a câmera volta.
            RoomEvent::TrackUnmuted {
                participant,
                publication,
            } if publication.source() == TrackSource::Camera => {
                ctl.cameras.take(participant.identity().as_str());
            }
            RoomEvent::TrackUnsubscribed { publication, .. } => {
                let sid = publication.sid().to_string();
                if let Some(voice) = s.voices.remove(&sid) {
                    s.speaking.remove(&voice.identity);
                }
                s.cameras.remove(&sid);
                s.peeks.remove(&sid);
                if s.watched.remove(&sid).is_some()
                    && publication.source() == TrackSource::Screenshare
                {
                    ctl.screen.clear();
                }
            }
            RoomEvent::ParticipantDisconnected(p) => {
                let identity = p.identity().to_string();
                s.voices.retain(|_, v| v.identity != identity);
                s.cameras.retain(|_, c| c.identity != identity);
                s.speaking.remove(&identity);
                if ctl.watching.as_deref() == Some(identity.as_str()) {
                    s.watched.clear();
                    ctl.screen.clear();
                }
            }
            RoomEvent::DataReceived {
                payload,
                topic: Some(topic),
                participant,
                ..
            } if topic == soundboard::TOPIC => {
                let (identity, name) = participant
                    .as_ref()
                    .map(|p| (p.identity().to_string(), p.name()))
                    .unwrap_or_default();
                match Wire::decode(payload) {
                    Some(Wire::Play(sound)) => {
                        log!("soundboard: {identity} tocou um som");
                        let by = sender(&identity, &name);
                        self.emit(Event::Sound { by, sound });
                    }
                    Some(Wire::Stop) => {
                        log!("soundboard: {identity} parou os sons");
                        self.emit(Event::SoundStop);
                    }
                    None => log!("soundboard: mensagem que não entendi de {identity}"),
                }
            }
            RoomEvent::TextStreamOpened {
                reader,
                topic,
                participant_identity,
            } if topic == talk::TOPIC => {
                let identity = participant_identity.to_string();
                let name = s
                    .room
                    .remote_participants()
                    .get(participant_identity)
                    .map(|p| p.name())
                    .unwrap_or_default();
                if let Some(reader) = reader.take() {
                    let tx = self.tx.clone();
                    tokio::spawn(async move {
                        if let Some(line) =
                            talk::read(reader, &identity, &sender(&identity, &name)).await
                        {
                            let _ = tx.send(Event::Chat(line));
                        }
                    });
                }
            }
            RoomEvent::DataReceived {
                payload,
                topic: Some(topic),
                participant,
                ..
            } if topic == talk::LEGACY_TOPIC => {
                let (identity, name) = participant
                    .as_ref()
                    .map(|p| (p.identity().to_string(), p.name()))
                    .unwrap_or_default();
                if let Some(line) = talk::legacy(payload, &identity, &sender(&identity, &name)) {
                    self.emit(Event::Chat(line));
                }
            }
            RoomEvent::RoomUpdated { .. } => self.set_recording(s),
            RoomEvent::ConnectionQualityChanged {
                quality,
                participant: Participant::Local(_),
            } => {
                let bad = unstable(*quality);
                if bad != s.unstable {
                    s.unstable = bad;
                    self.emit(Event::Unstable(bad));
                }
            }
            RoomEvent::Reconnecting => {
                s.reconnecting = Some(Instant::now());
                self.emit(Event::Reconnecting { attempt: 0 });
            }
            RoomEvent::Reconnected => {
                if let Some(since) = s.reconnecting.take() {
                    log!(
                        "sala: reconectou pelo SDK depois de {}",
                        human(since.elapsed())
                    );
                }
                self.emit(Event::Connected);
                // A retomada pode ter perdido assinaturas e atributos.
                s.subscribe_all(ctl.watching.as_deref());
                s.peek_all(ctl.watching.as_deref());
                s.sent_muted.clear();
                s.send_muted(&ctl.people);
                s.sent_focus.clear();
                s.send_focus(&ctl.focus);
                s.sent_watching.clear();
            }
            RoomEvent::LocalTrackRepublished { publication, .. }
                if publication.source() == TrackSource::Microphone =>
            {
                s.mic = publication.clone();
                apply_mute(&ctl.engine, Some(&s.mic), ctl.muted);
            }
            _ => {}
        }
        if matches!(
            event,
            RoomEvent::ParticipantConnected(_)
                | RoomEvent::ParticipantDisconnected(_)
                | RoomEvent::ParticipantNameChanged { .. }
                | RoomEvent::TrackPublished { .. }
                | RoomEvent::TrackUnpublished { .. }
                | RoomEvent::LocalTrackPublished { .. }
                | RoomEvent::LocalTrackUnpublished { .. }
                | RoomEvent::LocalTrackRepublished { .. }
                | RoomEvent::TrackMuted { .. }
                | RoomEvent::TrackUnmuted { .. }
                | RoomEvent::Reconnecting
                | RoomEvent::Reconnected
        ) {
            s.send_watching(ctl.watching.as_deref());
            self.refresh(s);
        } else if matches!(event, RoomEvent::ParticipantAttributesChanged { .. }) {
            self.refresh(s);
        }
        None
    }

    /// Emite `Recording` se o estado de gravação da sala mudou (ou é o primeiro).
    fn set_recording(&self, s: &mut Session) {
        let on = s.room.active_recording();
        if on != s.recording {
            s.recording = on;
            self.emit(Event::Recording(on));
        }
    }

    fn refresh(&self, s: &mut Session) {
        let list = s.participants();
        let list = if s.reconnecting.is_some() {
            hold_remotes(list, &s.last)
        } else {
            list
        };
        if list != s.last {
            s.last.clone_from(&list);
            self.emit(Event::Participants(list));
        }
        let viewers = s.viewers();
        if viewers != s.last_viewers {
            s.last_viewers.clone_from(&viewers);
            self.emit(Event::Viewers(viewers));
        }
    }
}

/// Quem entrou e saiu, e cada faixa assinada ou solta, pro `concord.log`.
fn log_event(event: &RoomEvent) {
    let track = |p: &RemoteTrackPublication| format!("{:?} \"{}\"", p.source(), p.name());
    match event {
        RoomEvent::Disconnected { reason } => log!("sala: caiu ({reason:?})"),
        RoomEvent::Reconnecting => log!("sala: reconectando pelo SDK"),
        RoomEvent::ParticipantConnected(p) => log!("sala: {} entrou", p.identity()),
        RoomEvent::ParticipantDisconnected(p) => log!("sala: {} saiu", p.identity()),
        // O que não é assinado não aparece no "assinou": sem isto, faixa ignorada some do log.
        RoomEvent::TrackPublished {
            publication,
            participant,
        } => log!(
            "sala: {} publicou {}",
            participant.identity(),
            track(publication)
        ),
        RoomEvent::TrackSubscribed {
            publication,
            participant,
            ..
        } => log!(
            "sala: assinou {} de {}",
            track(publication),
            participant.identity()
        ),
        RoomEvent::TrackUnsubscribed {
            publication,
            participant,
            ..
        } => log!(
            "sala: soltou {} de {}",
            track(publication),
            participant.identity()
        ),
        RoomEvent::TrackSubscriptionFailed {
            participant,
            track_sid,
            error,
        } => log!(
            "sala: assinatura de {track_sid} de {} falhou: {error}",
            participant.identity()
        ),
        _ => {}
    }
}

/// O SDK solta todo mundo ao recomeçar a conexão. Sem isto, a pessoa se veria sozinha
/// na sala enquanto a rede não volta.
fn hold_remotes(list: Vec<Live>, last: &[Live]) -> Vec<Live> {
    let remotes = last.iter().filter(|p| !p.is_local).map(|p| Live {
        speaking: false,
        ..p.clone()
    });
    list.into_iter()
        .filter(|p| p.is_local)
        .chain(remotes)
        .collect()
}

impl Session {
    /// Cada faixa com mídia agora, minha e dos outros, pras estatísticas.
    fn stat_tracks(&self, ctl: &Ctl) -> Vec<stats::Labeled> {
        let mut out = Vec::new();
        for p in self.room.remote_participants().values() {
            let identity = p.identity().to_string();
            let name = p.name();
            let name = if name.is_empty() { &identity } else { &name };
            for publication in p.track_publications().values() {
                let Some(track) = publication.track() else {
                    continue;
                };
                let source = publication.source();
                let watched = ctl.watching.as_deref() == Some(identity.as_str());
                out.push(stats::Labeled {
                    label: format!("{} de {name}", stats::source(source, &publication.name())),
                    track: stats::Track::Remote(track),
                    drawn: (watched && source == TrackSource::Screenshare)
                        .then(|| ctl.screen.taken()),
                });
            }
        }
        for publication in self.room.local_participant().track_publications().values() {
            if let Some(track) = publication.track() {
                let source = stats::source(publication.source(), &publication.name());
                out.push(stats::Labeled {
                    label: format!("{source} (eu)"),
                    track: stats::Track::Local(track),
                    drawn: None,
                });
            }
        }
        out
    }

    /// A voz e a câmera de todo mundo. Tela e `concord-app-audio` só de quem está sendo
    /// assistido.
    fn subscribe_all(&self, watching: Option<&str>) {
        for p in self.room.remote_participants().values() {
            let watched = watching == Some(p.identity().as_str());
            for publication in p.track_publications().values() {
                let watch = is_watch_track(publication.source(), &publication.name());
                if always_subscribed(publication.source()) || (watched && watch) {
                    publication.set_subscribed(true);
                }
            }
        }
    }

    /// Troca quem está sendo assistido: solta as faixas do anterior e assina as do novo.
    fn watch(&mut self, ctl: &mut Ctl, identity: Option<String>) {
        if ctl.watching == identity {
            return;
        }
        if let Some(old) = ctl.watching.take() {
            for p in self.room.remote_participants().values() {
                if p.identity().as_str() != old {
                    continue;
                }
                for publication in p.track_publications().values() {
                    if is_watch_track(publication.source(), &publication.name()) {
                        publication.set_subscribed(false);
                    }
                }
            }
        }
        self.watched.clear();
        ctl.screen.clear();
        ctl.watching = identity;
        self.subscribe_all(ctl.watching.as_deref());
        // A tela já assinada pela prévia não gera outro `TrackSubscribed`: o vídeo
        // começa daqui, e a prévia em andamento deixa de soltar a assinatura.
        let Some(who) = ctl.watching.as_deref() else {
            return;
        };
        for p in self.room.remote_participants().values() {
            if p.identity().as_str() != who {
                continue;
            }
            for (sid, publication) in p.track_publications() {
                if let (TrackSource::Screenshare, Some(RemoteTrack::Video(video))) =
                    (publication.source(), publication.track())
                {
                    self.peeks.remove(&sid.to_string());
                    let task = stream_screen(video, ctl.screen.clone());
                    self.watched.insert(sid.to_string(), task);
                }
            }
        }
    }

    /// Prévia de todas as telas no ar, menos a assistida, que já tem o vídeo.
    fn peek_all(&self, watching: Option<&str>) {
        for p in self.room.remote_participants().values() {
            if watching == Some(p.identity().as_str()) {
                continue;
            }
            for publication in p.track_publications().values() {
                if publication.source() == TrackSource::Screenshare {
                    publication.set_subscribed(true);
                }
            }
        }
    }

    /// A prévia saiu: solta a tela, a não ser que a pessoa tenha passado a ser assistida.
    fn end_peek(&mut self, ctl: &Ctl, sid: &str) {
        self.peeks.remove(sid);
        for p in self.room.remote_participants().values() {
            if ctl.watching.as_deref() == Some(p.identity().as_str()) {
                continue;
            }
            for (id, publication) in p.track_publications() {
                if id.as_str() == sid {
                    publication.set_subscribed(false);
                }
            }
        }
    }

    fn participants(&self) -> Vec<Live> {
        let me = self.room.local_participant();
        let local = live(
            me.identity().to_string(),
            me.name(),
            true,
            me.track_publications()
                .values()
                .map(|p| (p.source(), p.is_muted())),
            self.speaking.contains(LOCAL),
        );
        // A web compara por nome (`name || identity`), e `live` já faz esse fallback.
        let my_name = local.name.clone();
        let remotes = self
            .room
            .remote_participants()
            .values()
            .map(|p| Live {
                not_hearing_me: not_hearing(&p.attributes(), &my_name),
                ..live(
                    p.identity().to_string(),
                    p.name(),
                    false,
                    p.track_publications()
                        .values()
                        .map(|t| (t.source(), t.is_muted())),
                    self.speaking.contains(p.identity().as_str()),
                )
            })
            .collect();
        roster(local, remotes)
    }

    /// Anuncia `concord.muted` só se mudou. Em segundo plano, pra não segurar os eventos.
    fn send_muted(&mut self, people: &[String]) {
        let value = encode_muted(people);
        if value == self.sent_muted {
            return;
        }
        self.sent_muted.clone_from(&value);
        let me = self.room.local_participant();
        tokio::spawn(async move {
            let _ = me
                .set_attributes(HashMap::from([(MUTED_ATTRIBUTE.to_owned(), value)]))
                .await;
        });
    }

    /// Anuncia `concord.focus` só se mudou. Vazio apaga o atributo, que é o foco desligado.
    fn send_focus(&mut self, value: &str) {
        if value == self.sent_focus {
            return;
        }
        self.sent_focus = value.to_owned();
        let value = value.to_owned();
        let me = self.room.local_participant();
        tokio::spawn(async move {
            let _ = me
                .set_attributes(HashMap::from([(FOCUS_ATTRIBUTE.to_owned(), value)]))
                .await;
        });
    }

    /// Mensagem da soundboard pra todos, numa tarefa: o `publish_data` espera a sala voltar
    /// quando ela está reconectando.
    fn send_sound(&self, payload: Vec<u8>) {
        let me = self.room.local_participant();
        tokio::spawn(async move {
            let packet = DataPacket {
                payload,
                topic: Some(soundboard::TOPIC.to_owned()),
                reliable: true,
                ..Default::default()
            };
            if let Err(e) = me.publish_data(packet).await {
                log!("soundboard: mensagem não saiu: {e}");
            }
        });
    }

    /// Mensagem do chat da call pra todos, como o site: um text stream em `lk.chat`. O `id`
    /// é o do stream, o mesmo que a tela deu à própria linha.
    fn send_chat(&self, id: String, text: String) {
        let me = self.room.local_participant();
        tokio::spawn(async move {
            let mut options = SendTextOptions::new_with_topic(talk::TOPIC);
            options.id = Some(id);
            if let Err(e) = me.send_text(&text, options).await {
                log!("chat da call: mensagem não saiu: {e}");
            }
        });
    }

    /// Sids das telas de quem tem `Screenshare` publicado. O áudio do app é `Unknown`.
    fn screen_sids<'a>(pubs: impl IntoIterator<Item = (&'a str, TrackSource)>) -> Vec<String> {
        pubs.into_iter()
            .filter(|(_, source)| *source == TrackSource::Screenshare)
            .map(|(sid, _)| sid.to_owned())
            .collect()
    }

    /// Espectadores de cada transmissão, a partir dos atributos de todos.
    fn viewers(&self) -> HashMap<String, Vec<String>> {
        let me = self.room.local_participant();
        let mut shares = vec![(
            me.identity().to_string(),
            Self::screen_sids(
                me.track_publications()
                    .iter()
                    .map(|(sid, p)| (sid.as_str(), p.source())),
            ),
        )];
        let mut watchers = vec![(me.identity().to_string(), self.sent_watching.clone())];
        let mut remotes: Vec<_> = self.room.remote_participants().values().cloned().collect();
        remotes.sort_by_cached_key(|p| (p.name().to_lowercase(), p.identity().to_string()));
        for p in remotes {
            let identity = p.identity().to_string();
            shares.push((
                identity.clone(),
                Self::screen_sids(
                    p.track_publications()
                        .iter()
                        .map(|(sid, t)| (sid.as_str(), t.source())),
                ),
            ));
            let attr = p
                .attributes()
                .remove(WATCHING_ATTRIBUTE)
                .unwrap_or_default();
            watchers.push((identity, attr));
        }
        viewers_by_sharer(&shares, &watchers)
    }

    /// Anuncia `concord.watching`: os sids da tela de quem está sendo assistido. Só se
    /// mudou. A tela que ainda não chegou fica de fora e entra quando ela for publicada.
    fn send_watching(&mut self, watching: Option<&str>) {
        let sids: Vec<String> = self
            .room
            .remote_participants()
            .values()
            .filter(|p| watching == Some(p.identity().as_str()))
            .flat_map(|p| {
                Self::screen_sids(
                    p.track_publications()
                        .iter()
                        .map(|(sid, t)| (sid.as_str(), t.source())),
                )
            })
            .collect();
        let value = encode_watching(&sids);
        if value == self.sent_watching {
            return;
        }
        self.sent_watching.clone_from(&value);
        let me = self.room.local_participant();
        tokio::spawn(async move {
            let _ = me
                .set_attributes(HashMap::from([(WATCHING_ATTRIBUTE.to_owned(), value)]))
                .await;
        });
    }

    /// Saída limpa: sem isso o nome fica preso na lista do servidor até o timeout.
    async fn close(&self) -> End {
        let _ = timeout(CLOSE_TIMEOUT, self.room.close()).await;
        End::Left
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watching_ordena_dedup_e_ignora_vazio() {
        let v = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(encode_watching(&[]), "");
        assert_eq!(encode_watching(&v(&["TR_b", "TR_a", "TR_b"])), "TR_a,TR_b");
        assert_eq!(parse_watching("").count(), 0);
        assert_eq!(parse_watching(",,").count(), 0);
        assert_eq!(parse_watching("a,,b,").collect::<Vec<_>>(), ["a", "b"]);
    }

    #[test]
    fn espectadores_por_transmissao() {
        let s = |x: &str| x.to_owned();
        let shares = [
            (s("eu"), vec![s("TR_eu")]),
            (s("ana"), vec![s("TR_ana")]),
            (s("bia"), vec![]),
        ];
        let w = |who: &str, attr: &str| (s(who), s(attr));
        let watchers = [
            w("eu", "TR_ana"),
            w("ana", ""),
            w("bia", "TR_ana,TR_eu"),
            w("cai", "TR_ana,TR_ana"),
            w("dan", "lixo,,TR_inexistente"),
        ];
        let v = viewers_by_sharer(&shares, &watchers);
        assert_eq!(
            v["ana"],
            ["eu", "bia", "cai"],
            "ordem dos watchers, sem repetir"
        );
        assert_eq!(v["eu"], ["bia"]);
        assert!(
            !v.contains_key("bia"),
            "sem tela ou sem espectador não entra"
        );
        assert_eq!(v.len(), 2);
    }

    #[test]
    fn so_tela_e_audio_de_app_esperam_o_assistir() {
        assert!(is_watch_track(TrackSource::Screenshare, "screen_share"));
        assert!(is_watch_track(TrackSource::Unknown, share::TRACK));
        // A tela com áudio do navegador: sem isto a transmissão do site chegava muda.
        assert!(is_watch_track(TrackSource::ScreenshareAudio, ""));
        assert!(!is_watch_track(TrackSource::Microphone, "microphone"));
        assert!(!is_watch_track(TrackSource::Unknown, "outra"));
    }

    #[test]
    fn voz_e_camera_assinam_ao_entrar_e_o_resto_espera() {
        assert!(always_subscribed(TrackSource::Microphone));
        assert!(always_subscribed(TrackSource::Camera));
        for source in [
            TrackSource::Screenshare,
            TrackSource::ScreenshareAudio,
            TrackSource::Unknown,
        ] {
            assert!(!always_subscribed(source), "{source:?}");
        }
        // A câmera não é faixa de assistir: parar de assistir não solta ela.
        assert!(!is_watch_track(TrackSource::Camera, "camera"));
    }

    #[test]
    fn camera_guarda_o_ultimo_quadro_de_cada_pessoa() {
        let cameras = Cameras::default();
        let quadro = |w| Picture {
            width: w,
            height: 1,
            rgba: vec![0; w as usize * 4].into(),
        };
        cameras.put("ana__1", quadro(1));
        cameras.put("ana__1", quadro(2));
        cameras.put("bia__1", quadro(3));
        assert_eq!(cameras.take("ana__1").map(|p| p.width), Some(2));
        assert!(cameras.take("ana__1").is_none(), "sem quadro novo, nada");
        assert_eq!(cameras.take("bia__1").map(|p| p.width), Some(3));
    }

    #[test]
    fn quadro_reusa_o_buffer_que_a_interface_soltou() {
        use livekit::webrtc::{prelude::I420Buffer, video_frame::VideoFrame};
        let quadro = || -> BoxVideoFrame {
            VideoFrame {
                rotation: livekit::webrtc::video_frame::VideoRotation::VideoRotation0,
                timestamp_us: 0,
                frame_metadata: None,
                buffer: Box::new(I420Buffer::new(64, 36)),
            }
        };
        let pool = Pool::default();
        let primeiro = Picture::of(&quadro(), &pool);
        let endereco = primeiro.rgba.as_ptr();
        let imagem = iced::widget::image::Handle::from_rgba(64, 36, primeiro.rgba.clone());
        drop(primeiro);
        assert!(
            pool.0.0.lock().unwrap().is_empty(),
            "a imagem ainda segura o buffer"
        );
        drop(imagem);
        let segundo = Picture::of(&quadro(), &pool);
        assert_eq!(segundo.rgba.as_ptr(), endereco, "não reusou o buffer");
        assert_eq!(segundo.rgba.len(), 64 * 36 * 4);
    }

    #[test]
    fn previa_fica_pequena_na_mesma_proporcao() {
        let quadro = Picture {
            width: 1920,
            height: 1080,
            rgba: vec![200; 1920 * 1080 * 4].into(),
        };
        let p = quadro.preview();
        assert_eq!((p.width, p.height), (96, 54));
        assert_eq!(p.rgba.len(), 96 * 54 * 4);
        assert_eq!(p.rgba[0], 200, "cor preservada");
    }

    #[test]
    fn quadro_novo_substitui_o_que_nao_foi_desenhado() {
        let screen = Screen::default();
        let quadro = |w| Picture {
            width: w,
            height: 1,
            rgba: vec![0; w as usize * 4].into(),
        };
        screen.put(quadro(1));
        screen.put(quadro(2));
        assert_eq!(screen.take().map(|p| p.width), Some(2));
        assert!(screen.take().is_none(), "sem quadro novo, nada");
    }

    #[tokio::test]
    async fn anel_local_segue_o_limitador_e_so_emite_quando_muda() {
        let (frames, mic) = mpsc::channel(8);
        let meter = Meter::new();
        let (_source, source_rx) = watch::channel(None);
        let (speech_tx, mut speech) = mpsc::unbounded_channel();
        let task = tokio::spawn(forward_mic(mic, meter.clone(), source_rx, speech_tx));
        for open in [false, true, true, false, false, true] {
            meter.update(-30.0, open);
            frames.send(vec![0; 480]).await.unwrap();
            tokio::task::yield_now().await;
        }
        drop(frames);
        task.await.unwrap();
        let mut got = Vec::new();
        while let Ok((who, on)) = speech.try_recv() {
            assert_eq!(who, LOCAL);
            got.push(on);
        }
        assert_eq!(got, [true, false, true]);
    }

    #[test]
    fn fala_acende_no_primeiro_bloco_e_segura_a_queda() {
        let voz = [800i16; 480];
        let silencio = [0i16; 480];
        let mut s = Speech::default();
        assert_eq!(s.update(&silencio), None);
        assert_eq!(s.update(&voz), Some(true), "10 ms depois de chegar som");
        assert_eq!(s.update(&voz), None);
        for _ in 0..14 {
            assert_eq!(s.update(&silencio), None);
        }
        assert_eq!(s.update(&silencio), Some(false), "150 ms de silêncio");
        assert_eq!(s.update(&voz), Some(true));
    }

    #[test]
    fn pausa_curta_entre_palavras_nao_apaga() {
        let voz = [800i16; 480];
        let silencio = [0i16; 480];
        let mut s = Speech::default();
        s.update(&voz);
        for _ in 0..3 {
            for _ in 0..10 {
                assert_eq!(s.update(&silencio), None);
            }
            assert_eq!(s.update(&voz), None);
        }
    }

    #[test]
    fn nivel_entre_os_limiares_mantem_o_estado() {
        let meio = [245i16; 480];
        let voz = [800i16; 480];
        let mut s = Speech::default();
        assert_eq!(s.update(&meio), None, "não acende");
        s.update(&voz);
        for _ in 0..40 {
            assert_eq!(s.update(&meio), None, "não apaga");
        }
    }

    fn vivo(name: &str, is_local: bool, speaking: bool) -> Live {
        Live {
            identity: format!("{name}__1"),
            name: name.into(),
            is_local,
            muted: false,
            camera: false,
            screen_share: false,
            speaking,
            not_hearing_me: false,
        }
    }

    #[test]
    fn reconectando_mantem_quem_estava_na_sala() {
        let antes = [vivo("eu", true, false), vivo("ana", false, true)];
        let agora = vec![vivo("eu", true, false)];
        let lista = hold_remotes(agora, &antes);
        assert_eq!(lista.len(), 2);
        assert!(lista[0].is_local);
        assert_eq!(lista[1].name, "ana");
        assert!(!lista[1].speaking, "ninguém fala sem conexão");
    }

    #[test]
    fn retomada_sem_soltar_ninguem_nao_duplica() {
        let antes = [vivo("eu", true, false), vivo("ana", false, false)];
        let lista = hold_remotes(antes.to_vec(), &antes);
        assert_eq!(lista.len(), 2);
    }

    #[test]
    fn motivos_definitivos() {
        use DisconnectReason::*;
        assert_eq!(definitive(ClientInitiated), Some(End::Left));
        assert_eq!(definitive(DuplicateIdentity), Some(End::Duplicate));
        assert_eq!(definitive(ParticipantRemoved), Some(End::Removed));
        assert_eq!(definitive(RoomDeleted), Some(End::RoomClosed));
        assert_eq!(definitive(RoomClosed), Some(End::RoomClosed));
    }

    #[test]
    fn motivos_transitorios() {
        use DisconnectReason::*;
        for r in [
            UnknownReason,
            ServerShutdown,
            StateMismatch,
            JoinFailure,
            Migration,
            SignalClose,
            ConnectionTimeout,
            MediaFailure,
        ] {
            assert_eq!(definitive(r), None, "{r:?}");
        }
    }

    #[test]
    fn espera_dobra_ate_30s() {
        let ms: Vec<u128> = (1..=MAX_ATTEMPTS + 1)
            .map(|n| backoff(n).as_millis())
            .collect();
        assert_eq!(
            ms,
            [
                2000, 4000, 8000, 16000, 30000, 30000, 30000, 30000, 30000, 30000, 30000
            ]
        );
        // Sem estouro em contagem absurda.
        assert_eq!(backoff(u32::MAX).as_millis(), 30_000);
    }

    #[test]
    fn quem_tocou_o_som_pelo_nome_ou_pela_identity_sem_sufixo() {
        assert_eq!(sender("ana__abc", "ana"), "ana");
        assert_eq!(sender("bia__abc", ""), "bia");
        assert_eq!(sender("zeca", ""), "zeca");
        assert_eq!(sender("", ""), "alguém");
    }

    #[test]
    fn foco_anunciado_no_formato_do_site() {
        let n = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(encode_focus(false, &n(&["ana"])), "", "desligado é vazio");
        assert_eq!(encode_focus(true, &[]), "on:", "ligado sem ninguém");
        assert_eq!(encode_focus(true, &n(&["zeca", "ana"])), "on:ana,zeca");
        // O que o site lê de volta: eu na lista, ouvido; fora dela, excluído.
        let mut attrs = HashMap::new();
        attrs.insert(FOCUS_ATTRIBUTE.to_owned(), encode_focus(true, &n(&["ana"])));
        assert!(!not_hearing(&attrs, "ana"));
        assert!(not_hearing(&attrs, "bia"));
    }

    #[test]
    fn muted_ordenado_sem_repetir() {
        let n = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(encode_muted(&[]), "");
        assert_eq!(
            encode_muted(&n(&["zeca", "ana", "zeca", "bia"])),
            "ana,bia,zeca"
        );
    }

    fn attrs(muted: Option<&str>, focus: Option<&str>) -> HashMap<String, String> {
        let mut a = HashMap::new();
        if let Some(v) = muted {
            a.insert(MUTED_ATTRIBUTE.to_owned(), v.to_owned());
        }
        if let Some(v) = focus {
            a.insert(FOCUS_ATTRIBUTE.to_owned(), v.to_owned());
        }
        a
    }

    #[test]
    fn nao_me_ouve_por_mute() {
        // Sem atributo, vazio, lixo e só os outros: me ouve.
        assert!(!not_hearing(&attrs(None, None), "eu"));
        assert!(!not_hearing(&attrs(Some(""), None), "eu"));
        assert!(!not_hearing(&attrs(Some(",,"), None), "eu"));
        assert!(!not_hearing(&attrs(Some("ana,bia"), None), "eu"));
        // Nome parecido não conta: é igualdade, não substring.
        assert!(!not_hearing(&attrs(Some("eu2,meu"), None), "eu"));
        // Eu na lista, sozinho ou no meio.
        assert!(not_hearing(&attrs(Some("eu"), None), "eu"));
        assert!(not_hearing(&attrs(Some("ana,eu,,bia"), None), "eu"));
    }

    #[test]
    fn nao_me_ouve_por_foco() {
        // Foco desligado (vazio) ou sem o prefixo `on:` não conta.
        assert!(!not_hearing(&attrs(None, Some("")), "eu"));
        assert!(!not_hearing(&attrs(None, Some("lixo")), "eu"));
        assert!(!not_hearing(&attrs(None, Some("ana,bia")), "eu"));
        // Foco ligado com eu na lista: me ouve. Sem eu, ou ninguém marcado: não ouve.
        assert!(!not_hearing(&attrs(None, Some("on:ana,eu")), "eu"));
        assert!(not_hearing(&attrs(None, Some("on:ana,bia")), "eu"));
        assert!(not_hearing(&attrs(None, Some("on:")), "eu"));
        // Foco me incluindo não anula o mute individual.
        assert!(not_hearing(&attrs(Some("eu"), Some("on:eu")), "eu"));
    }

    #[test]
    fn conexao_instavel_so_em_poor_e_lost() {
        assert!(unstable(ConnectionQuality::Poor));
        assert!(unstable(ConnectionQuality::Lost));
        assert!(!unstable(ConnectionQuality::Good));
        assert!(!unstable(ConnectionQuality::Excellent));
    }

    fn pessoa(id: &str, name: &str, pubs: &[(TrackSource, bool)]) -> Live {
        live(id.into(), name.into(), false, pubs.iter().copied(), false)
    }

    #[test]
    fn sem_mic_conta_como_mudo() {
        assert!(pessoa("a__1", "a", &[]).muted);
        assert!(pessoa("a__1", "a", &[(TrackSource::Microphone, true)]).muted);
        assert!(!pessoa("a__1", "a", &[(TrackSource::Microphone, false)]).muted);
    }

    #[test]
    fn camera_tela_e_nome() {
        let p = pessoa(
            "a__1",
            "",
            &[
                (TrackSource::Microphone, false),
                (TrackSource::Camera, true),
                (TrackSource::Screenshare, true),
                (TrackSource::ScreenshareAudio, false),
            ],
        );
        assert_eq!(p.name, "a__1");
        assert!(!p.camera, "câmera muda não conta");
        assert!(p.screen_share, "tela conta mesmo pausada");
        let c = pessoa("a__1", "a", &[(TrackSource::Camera, false)]);
        assert!(c.camera);
    }

    #[test]
    fn local_primeiro_e_ordem_estavel() {
        let local = live("eu__1".into(), "Zé".into(), true, [], false);
        let all = roster(
            local.clone(),
            vec![
                pessoa("b__1", "bia", &[]),
                pessoa("a__2", "Ana", &[]),
                pessoa("a__1", "Ana", &[]),
            ],
        );
        let ids: Vec<_> = all.iter().map(|p| p.identity.as_str()).collect();
        assert_eq!(ids, ["eu__1", "a__1", "a__2", "b__1"]);
        assert!(all[0].is_local);
    }
}
