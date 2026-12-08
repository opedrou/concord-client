//! Câmera própria: captura numa thread, fundo (desfoque ou imagem, `fx`) e publicação como
//! `TrackSource::Camera`, com a mesma resolução, taxa e camadas do site.
#[cfg(test)]
mod bancada;
mod fx;

use std::{
    fmt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use livekit::{
    options::{
        DegradationPreference, TrackPublishOptions, VideoCodec, VideoEncoderBackend, VideoEncoding,
        VideoPreset,
    },
    participant::LocalParticipant,
    track::{LocalTrack, LocalVideoTrack, TrackSource},
    webrtc::{
        native::yuv_helper,
        prelude::{
            I420Buffer, RtcVideoSource, VideoBuffer, VideoFormatType, VideoFrame, VideoResolution,
            VideoRotation,
        },
        video_source::native::NativeVideoSource,
    },
};
use nokhwa::{
    Camera,
    utils::{
        ApiBackend, CameraFormat, FrameFormat, RequestedFormat, RequestedFormatType, Resolution,
    },
};
use serde::{Deserialize, Serialize};
use tokio::{
    runtime::Handle,
    sync::{
        mpsc::{self, UnboundedReceiver},
        watch,
    },
};

pub use fx::Frame;

use crate::call::Picture;

/// Resolução e taxa pedidas à câmera e publicadas: `VideoPresets.h720` do livekit-client, que
/// é o que o site usa (`videoCaptureDefaults`).
const WIDTH: u32 = 1280;
const HEIGHT: u32 = 720;
const FPS: u32 = 30;
/// `h720`: 1,7 Mbps a 30 fps.
const BITRATE: u64 = 1_700_000;

/// Fundo da câmera, como o `CameraSettings` do site: nenhum, desfoque ou uma de duas imagens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Background {
    #[default]
    Nenhum,
    Desfoque,
    Mesa,
    Natureza,
}

impl Background {
    pub const ALL: [Background; 4] = [Self::Nenhum, Self::Desfoque, Self::Mesa, Self::Natureza];

    pub fn label(self) -> &'static str {
        match self {
            Self::Nenhum => "Nenhum",
            Self::Desfoque => "Desfoque",
            Self::Mesa => "Mesa",
            Self::Natureza => "Natureza",
        }
    }
}

impl fmt::Display for Background {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Andamento da câmera, pra interface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Off,
    /// Abrindo a câmera ou esperando o primeiro quadro.
    Starting,
    On,
    /// Não abriu: sem câmera, em uso por outro programa ou sem permissão.
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Cmd {
    /// Liga com a câmera de nome `device` (`None`: a primeira). Já ligada, só troca o fundo,
    /// e a câmera, se for outra.
    Start(Option<String>, Background),
    Stop,
    Background(Background),
}

/// Câmeras que o sistema lista, por nome. Bloqueia: chame fora da thread da interface.
/// Só consulta, não abre a câmera (a luz não acende).
pub fn devices() -> Vec<String> {
    let mut names: Vec<String> = nokhwa::query(ApiBackend::Auto)
        .unwrap_or_default()
        .iter()
        .map(|c| c.human_name())
        .collect();
    names.dedup();
    names
}

/// Quadro mais novo da própria câmera, pro tile local.
#[derive(Clone, Default)]
pub struct Preview(Arc<Mutex<Option<Picture>>>);

impl Preview {
    pub fn take(&self) -> Option<Picture> {
        self.0.lock().unwrap().take()
    }

    fn put(&self, picture: Picture) {
        *self.0.lock().unwrap() = Some(picture);
    }
}

/// Corpo da thread de captura: câmera pelo nome, pedido de parar e saída dos quadros. Sai
/// com `Ok` quando mandam parar e com `Err` (o motivo) quando a câmera falha.
pub type Grabber = fn(Option<&str>, &AtomicBool, &mut dyn FnMut(Frame)) -> Result<(), String>;

/// A câmera de verdade: V4L2 no Linux, Media Foundation no Windows.
pub fn device(
    name: Option<&str>,
    stop: &AtomicBool,
    sink: &mut dyn FnMut(Frame),
) -> Result<(), String> {
    let list = nokhwa::query(ApiBackend::Auto).map_err(|e| e.to_string())?;
    let info = name
        .and_then(|n| list.iter().find(|c| c.human_name() == n))
        .or(list.first())
        .ok_or("nenhuma câmera encontrada")?;
    let wanted = CameraFormat::new(Resolution::new(WIDTH, HEIGHT), FrameFormat::MJPEG, FPS);
    let formats = [FrameFormat::MJPEG, FrameFormat::YUYV, FrameFormat::NV12];
    let request = RequestedFormat::with_formats(RequestedFormatType::Closest(wanted), &formats);
    let mut camera = Camera::new(info.index().clone(), request).map_err(|e| e.to_string())?;
    camera.open_stream().map_err(|e| e.to_string())?;
    let format = camera.camera_format();
    log!(
        "câmera: {} abriu em {}x{} {:?} {} fps",
        info.human_name(),
        format.resolution().width(),
        format.resolution().height(),
        format.format(),
        format.frame_rate()
    );
    let (kind, size) = (format.format(), format.resolution());
    while !stop.load(Ordering::Relaxed) {
        let raw = camera.frame_raw().map_err(|e| e.to_string())?;
        if let Some(frame) = fx::to_rgba(kind, size.width(), size.height(), &raw) {
            sink(frame);
        }
    }
    let _ = camera.stop_stream();
    Ok(())
}

/// Quadros sintéticos pros testes e pra bancada: degradê com um quadrado branco andando, no
/// tamanho de `CAMERA_TAMANHO` (`LARGURAxALTURA`, padrão 1280x720), a 30 fps.
#[cfg(test)]
pub fn synthetic(
    _: Option<&str>,
    stop: &AtomicBool,
    sink: &mut dyn FnMut(Frame),
) -> Result<(), String> {
    let size = std::env::var("CAMERA_TAMANHO").unwrap_or_else(|_| "1280x720".into());
    let (w, h) = size.split_once('x').ok_or("CAMERA_TAMANHO")?;
    let (w, h): (u32, u32) = (
        w.parse().map_err(|_| "largura")?,
        h.parse().map_err(|_| "altura")?,
    );
    let mut base = vec![255u8; (w * h * 4) as usize];
    for (i, px) in base.chunks_exact_mut(4).enumerate() {
        let (x, y) = (i as u32 % w, i as u32 / w);
        px[..3].copy_from_slice(&[(x * 255 / w) as u8, (y * 255 / h) as u8, 90]);
    }
    let tick = Duration::from_secs(1) / FPS;
    let (mut next, mut n) = (Instant::now(), 0u32);
    while !stop.load(Ordering::Relaxed) {
        let mut rgba = base.clone();
        let side = (h / 6).max(2);
        let left = n * 7 % (w - side);
        for y in h / 3..h / 3 + side {
            let at = ((y * w + left) * 4) as usize;
            rgba[at..at + (side * 4) as usize].fill(255);
        }
        sink(Frame {
            width: w,
            height: h,
            rgba,
        });
        n += 1;
        next += tick;
        let now = Instant::now();
        thread::sleep(next.saturating_duration_since(now));
        next = next.max(now);
    }
    Ok(())
}

enum Note {
    /// Primeiro quadro: a fonte de vídeo existe e dá pra publicar.
    Ready(NativeVideoSource),
    Failed,
}

/// Lado par e dentro da caixa, na mesma proporção.
fn fit(width: u32, height: u32) -> (u32, u32) {
    let scale = (f64::from(WIDTH) / f64::from(width))
        .min(f64::from(HEIGHT) / f64::from(height))
        .min(1.0);
    let side = |v: u32| ((f64::from(v) * scale).round() as u32 & !1).max(2);
    (side(width), side(height))
}

/// Uma prévia a cada 100 ms: 10 por segundo, e com o tamanho de um tile.
const PREVIEW_EVERY: Duration = Duration::from_millis(100);
const PREVIEW_WIDTH: u32 = 480;

/// Saída da thread de captura: fundo, redução, fonte de vídeo e prévia.
struct Pump {
    background: Arc<Mutex<Background>>,
    fx: fx::Effects,
    source: Option<NativeVideoSource>,
    notes: mpsc::UnboundedSender<Note>,
    preview: Preview,
    previewed: Option<Instant>,
    /// Já avisou o primeiro quadro.
    started: bool,
}

impl Pump {
    fn frame(&mut self, mut frame: Frame) {
        let background = *self.background.lock().unwrap();
        self.fx.apply(background, &mut frame);
        let (w, h) = fit(frame.width, frame.height);
        let mut full = I420Buffer::new(frame.width, frame.height);
        let (sy, su, sv) = full.strides();
        let (y, u, v) = full.data_mut();
        yuv_helper::abgr_to_i420(
            &frame.rgba,
            frame.width * 4,
            y,
            sy,
            u,
            su,
            v,
            sv,
            frame.width as i32,
            frame.height as i32,
        );
        let mut buffer = if (w, h) == (frame.width, frame.height) {
            full
        } else {
            full.scale(w as i32, h as i32)
        };
        let source = self.source.get_or_insert_with(|| {
            NativeVideoSource::new(
                VideoResolution {
                    width: w,
                    height: h,
                },
                false,
            )
        });
        if !self.started {
            self.started = true;
            let _ = self.notes.send(Note::Ready(source.clone()));
        }
        source.capture_frame(&VideoFrame {
            rotation: VideoRotation::VideoRotation0,
            timestamp_us: 0,
            frame_metadata: None,
            buffer: &buffer,
        });
        if self.previewed.is_none_or(|t| t.elapsed() >= PREVIEW_EVERY) {
            self.previewed = Some(Instant::now());
            let pw = PREVIEW_WIDTH.min(w);
            let ph = (h * pw / w).max(2) & !1;
            let small = buffer.scale(pw as i32, ph as i32);
            let mut rgba = vec![0u8; (pw * ph * 4) as usize];
            let small: &dyn VideoBuffer = &small;
            small.to_argb(
                VideoFormatType::ABGR,
                &mut rgba,
                pw * 4,
                pw as i32,
                ph as i32,
            );
            self.preview.put(Picture::from_rgba(pw, ph, rgba));
        }
    }
}

/// Uma thread de captura. Soltar pede pra ela parar.
struct Capture {
    stop: Arc<AtomicBool>,
    /// Vira `true` quando a thread terminou e a câmera foi solta.
    done: Arc<AtomicBool>,
    notes: UnboundedReceiver<Note>,
    background: Arc<Mutex<Background>>,
    device: Option<String>,
}

impl Capture {
    fn start(
        grabber: Grabber,
        device: Option<String>,
        background: Background,
        preview: &Preview,
    ) -> Option<Self> {
        let (stop, done) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        let (notes_tx, notes) = mpsc::unbounded_channel();
        let background = Arc::new(Mutex::new(background));
        let mut pump = Pump {
            background: background.clone(),
            fx: fx::Effects::default(),
            source: None,
            notes: notes_tx.clone(),
            preview: preview.clone(),
            previewed: None,
            started: false,
        };
        let (flag, finished, name) = (stop.clone(), done.clone(), device.clone());
        let runtime = Handle::current();
        thread::Builder::new()
            .name("concord-camera".into())
            .spawn(move || {
                // A fonte de vídeo abre uma tarefa no tokio.
                let _runtime = runtime.enter();
                let result = grabber(name.as_deref(), &flag, &mut |f| pump.frame(f));
                if let Err(e) = result {
                    log!("câmera: {e}");
                    let _ = notes_tx.send(Note::Failed);
                }
                finished.store(true, Ordering::SeqCst);
            })
            .ok()?;
        Some(Self {
            stop,
            done,
            notes,
            background,
            device,
        })
    }

    /// Pede pra parar e espera a câmera ser solta, pra uma abertura logo depois não achar
    /// ela ocupada.
    async fn close(self) {
        self.stop.store(true, Ordering::Relaxed);
        for _ in 0..30 {
            if self.done.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

struct Running {
    capture: Capture,
    source: Option<NativeVideoSource>,
    published: bool,
}

async fn next_note(running: &mut Option<Running>) -> Option<Note> {
    match running {
        Some(r) => r.capture.notes.recv().await,
        None => std::future::pending().await,
    }
}

/// Mesmo que o site: VP8 com três camadas (216p, 540p e 720p), 1,7 Mbps a 30 fps e queda de
/// resolução antes de fps.
async fn publish(me: &LocalParticipant, source: NativeVideoSource) -> bool {
    let track = LocalVideoTrack::create_video_track("camera", RtcVideoSource::Native(source));
    let options = TrackPublishOptions {
        source: TrackSource::Camera,
        video_codec: VideoCodec::VP8,
        video_encoder: VideoEncoderBackend::Auto,
        simulcast: true,
        simulcast_layers: Some(vec![
            VideoPreset::new(384, 216, 180_000, 20.0),
            VideoPreset::new(960, 540, 800_000, 25.0),
        ]),
        video_encoding: Some(VideoEncoding {
            max_bitrate: BITRATE,
            max_framerate: f64::from(FPS),
        }),
        degradation_preference: Some(DegradationPreference::MaintainFramerate),
        ..Default::default()
    };
    me.publish_track(LocalTrack::Video(track), options)
        .await
        .is_ok()
}

/// Para a captura e despublica. Procura pela lista: a retomada do SDK republica com outro sid.
async fn stop(
    running: &mut Option<Running>,
    room: &watch::Receiver<Option<LocalParticipant>>,
    preview: &Preview,
) {
    if let Some(r) = running.take() {
        r.capture.close().await;
    }
    preview.take();
    let me = room.borrow().clone();
    let Some(me) = me else { return };
    for (sid, publication) in me.track_publications() {
        if publication.source() == TrackSource::Camera {
            let _ = me.unpublish_track(&sid).await;
        }
    }
}

/// Dono da câmera durante a call. `room` é a sala atual, `None` entre uma conexão e outra:
/// a captura começa na hora e a publicação espera a sala. Só [`Cmd::Start`] abre a câmera, e
/// ele só vem de um clique ou atalho da pessoa.
pub async fn run(
    mut cmds: UnboundedReceiver<Cmd>,
    mut room: watch::Receiver<Option<LocalParticipant>>,
    grabber: Grabber,
    preview: Preview,
    notify: impl Fn(State),
) {
    let mut running: Option<Running> = None;
    loop {
        tokio::select! {
            biased;
            note = next_note(&mut running) => match note {
                Some(Note::Ready(source)) => {
                    if let Some(r) = &mut running {
                        r.source = Some(source);
                    }
                }
                Some(Note::Failed) => {
                    stop(&mut running, &room, &preview).await;
                    notify(State::Failed);
                }
                None => {
                    stop(&mut running, &room, &preview).await;
                    notify(State::Off);
                }
            },
            cmd = cmds.recv() => match cmd {
                Some(Cmd::Start(device, background)) => {
                    if let Some(r) = &running {
                        *r.capture.background.lock().unwrap() = background;
                        if r.capture.device == device {
                            continue;
                        }
                        stop(&mut running, &room, &preview).await;
                    }
                    preview.take();
                    running = Capture::start(grabber, device, background, &preview).map(|capture| Running {
                        capture,
                        source: None,
                        published: false,
                    });
                    notify(if running.is_some() { State::Starting } else { State::Failed });
                }
                Some(Cmd::Background(background)) => {
                    if let Some(r) = &running {
                        *r.capture.background.lock().unwrap() = background;
                    }
                }
                Some(Cmd::Stop) => {
                    stop(&mut running, &room, &preview).await;
                    notify(State::Off);
                }
                None => {
                    stop(&mut running, &room, &preview).await;
                    return;
                }
            },
            changed = room.changed() => {
                if changed.is_err() {
                    return;
                }
                if let Some(r) = &mut running {
                    r.published = false;
                }
            }
        }

        // Quem vê não pode dar com tile vazio: só publica depois do primeiro quadro.
        let pending = running
            .as_ref()
            .filter(|r| !r.published)
            .and_then(|r| r.source.clone());
        let Some(source) = pending else { continue };
        let me = room.borrow_and_update().clone();
        let Some(me) = me else { continue };
        if publish(&me, source).await {
            if let Some(r) = &mut running {
                r.published = true;
            }
            notify(State::On);
        } else if !room.has_changed().unwrap_or(false) {
            // Com a sala trocando no meio, não é falha: a próxima volta publica na nova.
            stop(&mut running, &room, &preview).await;
            notify(State::Failed);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn fundo_salva_com_nome_curto_e_o_padrao_e_nenhum() {
        assert_eq!(Background::default(), Background::Nenhum);
        assert_eq!(
            serde_json::to_string(&Background::Desfoque).unwrap(),
            "\"desfoque\""
        );
        let b: Background = serde_json::from_str("\"natureza\"").unwrap();
        assert_eq!(b, Background::Natureza);
    }

    #[test]
    fn tamanho_cabe_na_caixa_e_tem_lados_pares() {
        assert_eq!(fit(1920, 1080), (1280, 720));
        assert_eq!(fit(1280, 720), (1280, 720));
        assert_eq!(fit(640, 480), (640, 480));
        assert_eq!(fit(641, 481), (640, 480));
        assert_eq!(fit(3840, 2160), (1280, 720));
    }

    struct Ator {
        cmds: mpsc::UnboundedSender<Cmd>,
        estados: UnboundedReceiver<State>,
        preview: Preview,
        // Mantém a sala viva: sem ela o `run` sai.
        _room: watch::Sender<Option<LocalParticipant>>,
    }

    fn ator(grabber: Grabber) -> Ator {
        let (cmds, rx) = mpsc::unbounded_channel();
        let (states, estados) = mpsc::unbounded_channel();
        let (room, room_rx) = watch::channel(None);
        let preview = Preview::default();
        tokio::spawn(run(rx, room_rx, grabber, preview.clone(), move |s| {
            let _ = states.send(s);
        }));
        Ator {
            cmds,
            estados,
            preview,
            _room: room,
        }
    }

    async fn proximo(estados: &mut UnboundedReceiver<State>) -> State {
        tokio::time::timeout(Duration::from_secs(5), estados.recv())
            .await
            .expect("estado não veio")
            .expect("ator acabou")
    }

    async fn ate(cond: impl Fn() -> bool) {
        for _ in 0..200 {
            if cond() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("não aconteceu a tempo");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn liga_mostra_a_previa_e_desliga_solta_a_camera() {
        static VIVAS: AtomicUsize = AtomicUsize::new(0);
        fn fonte(
            d: Option<&str>,
            stop: &AtomicBool,
            sink: &mut dyn FnMut(Frame),
        ) -> Result<(), String> {
            VIVAS.fetch_add(1, Ordering::SeqCst);
            let r = synthetic(d, stop, sink);
            VIVAS.fetch_sub(1, Ordering::SeqCst);
            r
        }
        let mut a = ator(fonte);
        a.cmds.send(Cmd::Start(None, Background::Nenhum)).unwrap();
        assert_eq!(proximo(&mut a.estados).await, State::Starting);
        let preview = a.preview.clone();
        let mut quadro = None;
        for _ in 0..200 {
            quadro = preview.take();
            if quadro.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let p = quadro.expect("prévia");
        assert_eq!(
            (p.width, p.height),
            (PREVIEW_WIDTH, 270),
            "16:9 do tamanho do tile"
        );
        assert_eq!(VIVAS.load(Ordering::SeqCst), 1);

        a.cmds.send(Cmd::Stop).unwrap();
        assert_eq!(proximo(&mut a.estados).await, State::Off);
        assert_eq!(VIVAS.load(Ordering::SeqCst), 0, "a câmera ficou aberta");
        assert!(a.preview.take().is_none(), "sobra da prévia");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn camera_que_nao_abre_avisa_falha_e_deixa_tentar_de_novo() {
        fn quebrada(
            _: Option<&str>,
            _: &AtomicBool,
            _: &mut dyn FnMut(Frame),
        ) -> Result<(), String> {
            Err("em uso".into())
        }
        let mut a = ator(quebrada);
        a.cmds.send(Cmd::Start(None, Background::Nenhum)).unwrap();
        assert_eq!(proximo(&mut a.estados).await, State::Starting);
        assert_eq!(proximo(&mut a.estados).await, State::Failed);
        a.cmds.send(Cmd::Start(None, Background::Nenhum)).unwrap();
        assert_eq!(proximo(&mut a.estados).await, State::Starting);
    }

    /// Ligar de novo a mesma câmera só muda o fundo (não abre outra); outra câmera fecha a
    /// primeira antes de abrir a nova.
    #[tokio::test(flavor = "multi_thread")]
    async fn mesma_camera_nao_reabre_e_outra_troca() {
        static ABERTAS: AtomicUsize = AtomicUsize::new(0);
        static VIVAS: AtomicUsize = AtomicUsize::new(0);
        static JUNTAS: AtomicUsize = AtomicUsize::new(0);
        fn fonte(
            d: Option<&str>,
            stop: &AtomicBool,
            sink: &mut dyn FnMut(Frame),
        ) -> Result<(), String> {
            ABERTAS.fetch_add(1, Ordering::SeqCst);
            let n = VIVAS.fetch_add(1, Ordering::SeqCst) + 1;
            JUNTAS.fetch_max(n, Ordering::SeqCst);
            let r = synthetic(d, stop, sink);
            VIVAS.fetch_sub(1, Ordering::SeqCst);
            r
        }
        let mut a = ator(fonte);
        let start = |nome: &str, fundo| Cmd::Start(Some(nome.into()), fundo);
        a.cmds.send(start("a", Background::Nenhum)).unwrap();
        assert_eq!(proximo(&mut a.estados).await, State::Starting);
        a.cmds.send(start("a", Background::Desfoque)).unwrap();
        a.cmds.send(Cmd::Background(Background::Mesa)).unwrap();
        a.cmds.send(start("b", Background::Mesa)).unwrap();
        assert_eq!(proximo(&mut a.estados).await, State::Starting);
        ate(|| ABERTAS.load(Ordering::SeqCst) == 2).await;
        assert_eq!(
            JUNTAS.load(Ordering::SeqCst),
            1,
            "duas câmeras abertas ao mesmo tempo"
        );
        a.cmds.send(Cmd::Stop).unwrap();
        assert_eq!(proximo(&mut a.estados).await, State::Off);
        assert_eq!(VIVAS.load(Ordering::SeqCst), 0);
    }
}
