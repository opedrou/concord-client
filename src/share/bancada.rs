//! Bancada com sala real e fonte sintética, sem portal. Roda por `src/share/bancada.sh`.
use std::{
    collections::HashMap,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};

use livekit::{Room, RoomEvent, RoomOptions, SimulateScenario, webrtc::stats::RtcStats};
use tokio::{
    sync::mpsc::Receiver,
    time::{sleep, timeout},
};

use super::*;
use crate::api::{Client, Secret};
use crate::audio::{AudioPrefs, Engine, MicGain, NoiseLevel, Sensitivity};
use crate::call::{Call, End, Event, stats};

/// Sufixo fixo da identity da bancada.
const INSTALL: &str = "bancada-tela";
/// Tempo do "seletor": a fonte fica sem quadro nenhum, como no portal.
const SELETOR: Duration = Duration::from_secs(2);
const ESPERA: Duration = Duration::from_secs(20);

static ABERTAS: AtomicUsize = AtomicUsize::new(0);
static VIVAS: AtomicUsize = AtomicUsize::new(0);

fn var(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("faltou {name}"))
}

fn segundos() -> u64 {
    var("SEGUNDOS").parse().expect("SEGUNDOS")
}

/// Tela colorida em blocos. Rolar é só mudar o início do slice, então a fonte não gasta
/// CPU: o que a medida pega é conversão, redução e encoder.
fn padrao(w: usize, h: usize) -> Vec<u8> {
    let mut image = vec![0u8; w * h * 4];
    for (i, px) in image.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = ((i % w) as u32, (i / w) as u32);
        let cell = (x / 32).wrapping_mul(2654435761) ^ (y / 32).wrapping_mul(2246822519);
        let tint = (cell >> 8) as u8;
        let line = if y % 16 < 2 { 40 } else { 0 };
        let green = (tint / 3).wrapping_add((x / 8) as u8);
        px.copy_from_slice(&[tint / 2 + line, green, (cell >> 16) as u8, 255]);
    }
    image
}

fn sintetica(fps: u32, stop: &AtomicBool, mut feed: Feed) {
    // A segunda abertura é a da troca: outra tela, de outro tamanho.
    let troca = ABERTAS.fetch_add(1, Ordering::SeqCst) > 0;
    VIVAS.fetch_add(1, Ordering::SeqCst);
    const FOLGA: usize = 2048;
    let (var, padrao_tela) = if troca {
        ("FONTE2", "1280x1024")
    } else {
        ("FONTE", "2560x1440")
    };
    let tela = std::env::var(var).unwrap_or_else(|_| padrao_tela.into());
    let (w, h) = tela.split_once('x').expect("FONTE");
    let (w, h): (usize, usize) = (w.parse().unwrap(), h.parse().unwrap());
    let mut image = padrao(w + FOLGA, h + 1);
    let stride = (w + FOLGA) * 4;
    // `PARADA=1`: tela parada (slide, código). `TROCA=N`: volta a rolar aos N s.
    // `CURSOR=1`: um quadrado de 24x24 andando por cima, como o mouse.
    let parada = std::env::var_os("PARADA").is_some();
    let volta = std::env::var("TROCA")
        .ok()
        .and_then(|v| v.parse().ok())
        .map(Duration::from_secs);
    let cursor = std::env::var_os("CURSOR").is_some();
    let inicio = Instant::now();
    while inicio.elapsed() < SELETOR && !stop.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(10));
    }
    let mut n = 0;
    let mut embaixo = Vec::with_capacity(24 * 24 * 4);
    pace(fps, || {
        let rola = !parada || volta.is_some_and(|t| inicio.elapsed() >= t);
        let start = if rola { (n * 8) % FOLGA * 4 } else { 0 };
        // Pinta o cursor, entrega e devolve o que estava embaixo: a fonte segue sem cópia.
        let canto = start + h / 2 * stride + n * 4 % (w - 24) * 4;
        embaixo.clear();
        if cursor {
            for y in 0..24 {
                let linha = &mut image[canto + y * stride..][..24 * 4];
                embaixo.extend_from_slice(linha);
                linha.fill(255);
            }
        }
        feed.frame(&image[start..], stride as u32, w as u32, h as u32);
        for (y, salvo) in embaixo.chunks(24 * 4).enumerate() {
            image[canto + y * stride..][..24 * 4].copy_from_slice(salvo);
        }
        n += 1;
        !stop.load(Ordering::SeqCst)
    });
    VIVAS.fetch_sub(1, Ordering::SeqCst);
}

async fn cliente() -> Client {
    let base = var("CONCORD_URL");
    let senha = Secret(var("CONCORD_PASS"));
    let cookie = Client::new(&base, None)
        .login(&var("CONCORD_USER"), &senha)
        .await
        .expect("login");
    Client::new(&base, Some(cookie))
}

async fn entrar(client: &Client) -> Room {
    entrar_como(client, INSTALL).await
}

/// [`entrar`] com outra identity, pra não derrubar a de outra bancada na mesma sala.
async fn entrar_como(client: &Client, install: &str) -> Room {
    let details = client
        .connection_details(&var("CONCORD_ROOM"), install)
        .await
        .expect("token");
    let mut options = RoomOptions::default();
    options.auto_subscribe = false;
    let (room, mut events) =
        Room::connect(&details.server_url, &details.participant_token, options)
            .await
            .expect("sala");
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            if let RoomEvent::LocalTrackRepublished { .. } = event {
                println!("REPUBLICADA pelo SDK");
            }
        }
    });
    room
}

/// Ator ligado a uma sala que o teste controla.
struct Banca {
    cmd: UnboundedSender<Cmd>,
    estados: UnboundedReceiver<State>,
    room: watch::Sender<Option<LocalParticipant>>,
}

impl Banca {
    fn new(me: LocalParticipant) -> Self {
        let (cmd, cmds) = mpsc::unbounded_channel();
        let (states, estados) = mpsc::unbounded_channel();
        let (room, room_rx) = watch::channel(Some(me));
        tokio::spawn(run(
            cmds,
            room_rx,
            sintetica,
            Preview::default(),
            move |s| {
                let _ = states.send(s);
            },
            |v| println!("AUDIO {v:?}"),
            |_| {},
        ));
        Self { cmd, estados, room }
    }

    async fn estado(&mut self) -> State {
        timeout(ESPERA, self.estados.recv())
            .await
            .expect("estado não veio")
            .expect("ator acabou")
    }

    async fn ao_vivo(&mut self, me: &LocalParticipant, quality: Quality) {
        self.cmd.send(Cmd::Start(quality, false, None)).unwrap();
        assert_eq!(self.estado().await, State::Choosing);
        sleep(SELETOR / 2).await;
        assert!(tela(me).is_none(), "publicou antes do primeiro quadro");
        assert_eq!(self.estado().await, State::Live);
        assert!(tela(me).is_some());
    }

    async fn parar(&mut self, me: &LocalParticipant) {
        self.cmd.send(Cmd::Stop).unwrap();
        assert_eq!(self.estado().await, State::Off);
        assert!(tela(me).is_none(), "ficou publicada");
        assert!(som(me).is_none(), "o áudio ficou publicado");
        solta().await;
    }
}

fn tela(me: &LocalParticipant) -> Option<livekit::publication::LocalTrackPublication> {
    me.track_publications()
        .into_values()
        .find(|p| p.source() == TrackSource::Screenshare)
}

fn som(me: &LocalParticipant) -> Option<livekit::publication::LocalTrackPublication> {
    me.track_publications()
        .into_values()
        .find(|p| p.name() == app_audio::TRACK)
}

/// O áudio sai depois do vídeo no ar.
#[cfg(target_os = "linux")]
async fn som_no_ar(me: &LocalParticipant) {
    let inicio = Instant::now();
    while som(me).is_none() {
        assert!(inicio.elapsed() < ESPERA, "o áudio não foi publicado");
        sleep(Duration::from_millis(50)).await;
    }
    let p = som(me).unwrap();
    assert_eq!(p.source(), TrackSource::Unknown);
}

/// Codec e bytes do áudio que o WebRTC está mandando.
#[cfg(target_os = "linux")]
async fn som_enviado(me: &LocalParticipant) -> String {
    let stats = som(me).unwrap().track().unwrap().get_stats().await.unwrap();
    let mut linha = String::from("SOM ENVIADO");
    for s in stats {
        match s {
            RtcStats::Codec(c) => {
                linha += &format!(
                    " codec={} canais={} fmtp={:?}",
                    c.codec.mime_type, c.codec.channels, c.codec.sdp_fmtp_line
                )
            }
            RtcStats::OutboundRtp(o) => {
                linha += &format!(
                    " bytes={} alvo={:.0} kbps",
                    o.sent.bytes_sent,
                    o.outbound.target_bitrate / 1e3
                )
            }
            _ => {}
        }
    }
    linha
}

/// A thread de captura saiu.
async fn solta() {
    let inicio = Instant::now();
    while VIVAS.load(Ordering::SeqCst) > 0 {
        assert!(inicio.elapsed() < ESPERA, "a thread de captura não saiu");
        sleep(Duration::from_millis(10)).await;
    }
}

/// Uma linha com o que o encoder está mandando agora.
async fn enviado(me: &LocalParticipant) -> Option<(u32, String)> {
    let stats = tela(me)?.track()?.get_stats().await.ok()?;
    let o = stats.into_iter().find_map(|s| match s {
        RtcStats::OutboundRtp(o) => Some(o.outbound),
        _ => None,
    })?;
    let linha = format!(
        "ENVIADO {}x{} {:.0} fps quadros={} encoder={} hardware={} alvo={:.2} Mbps limite={:?}",
        o.frame_width,
        o.frame_height,
        o.frames_per_second,
        o.frames_encoded,
        o.encoder_implementation,
        o.power_efficient_encoder,
        o.target_bitrate / 1e6,
        o.quality_limitation_reason,
    );
    Some((o.frames_encoded, linha))
}

/// Falha se o encoder não andar: faixa publicada e parada engana no `tela()`.
async fn andando(me: &LocalParticipant) {
    let inicio = Instant::now();
    loop {
        sleep(Duration::from_secs(1)).await;
        if let Some((antes, _)) = enviado(me).await {
            sleep(Duration::from_secs(2)).await;
            let (depois, linha) = enviado(me).await.expect("sumiu a faixa");
            println!("{linha}");
            if depois > antes {
                return;
            }
        }
        assert!(inicio.elapsed() < ESPERA, "o encoder não andou");
    }
}

/// `DEGRAU=25:800,40:2000`: aos 25 s do `PUBLICADO` o teto da tela vai a 800 kb/s, aos 40 s a
/// 2000. Degrau de taxa sem `tc`: o alvo do encoder cai como cairia pelo BWE.
fn degraus() -> Vec<(u64, u64)> {
    let Ok(lista) = std::env::var("DEGRAU") else {
        return vec![];
    };
    lista
        .split(',')
        .map(|d| {
            let (s, kbps) = d.split_once(':').expect("DEGRAU=segundos:kbps,...");
            (s.parse().expect("segundos"), kbps.parse().expect("kbps"))
        })
        .collect()
}

/// Muda o `max_bitrate` do sender de vídeo, o único publicado na `bancada_tela_qualidade`.
fn teto(room: &Room, kbps: u64) {
    use livekit::webrtc::media_stream_track::MediaStreamTrack;
    for sender in room.publisher_senders() {
        if !matches!(sender.track(), Some(MediaStreamTrack::Video(_))) {
            continue;
        }
        let mut params = sender.parameters();
        for e in &mut params.encodings {
            e.max_bitrate = Some(kbps * 1000);
        }
        sender.set_parameters(params).expect("set_parameters");
        let hora = chrono::Local::now().format("%H:%M:%S%.3f");
        println!("DEGRAU {kbps} kb/s às {hora}");
    }
}

/// Publica pelo tempo de `SEGUNDOS`, pra medir de fora. `bancada.sh` espera o `PUBLICADO`.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn bancada_tela_qualidade() {
    let chave = format!("\"{}\"", var("QUALIDADE"));
    let quality: Quality = serde_json::from_str(&chave).expect("QUALIDADE");
    let client = cliente().await;
    let room = entrar(&client).await;
    let me = room.local_participant();
    let mut banca = Banca::new(me.clone());
    banca.ao_vivo(&me, quality).await;
    println!("PUBLICADO {}", var("QUALIDADE"));
    let inicio = Instant::now();
    let fim = inicio + Duration::from_secs(segundos());
    let passo = crate::log::every(Duration::from_secs(5));
    let last = stats::Last::default();
    let mut degraus = degraus().into_iter().peekable();
    while Instant::now() < fim {
        sleep(passo).await;
        while let Some((_, kbps)) = degraus.next_if(|&(s, _)| inicio.elapsed().as_secs() >= s) {
            teto(&room, kbps);
        }
        if let Some((_, linha)) = enviado(&me).await {
            println!("{linha}");
        }
        // A linha do log da call: taxa, alvo, perda e RTT da janela, keyframes, PLI, pacer.
        if let Some(track) = tela(&me).and_then(|p| p.track()) {
            let faixa = stats::Labeled {
                label: "tela (eu)".into(),
                track: stats::Track::Local(track),
                drawn: None,
            };
            stats::log(vec![faixa], last.clone()).await;
        }
    }
    banca.parar(&me).await;
    let _ = room.close().await;
    println!("FIM");
}

/// Sala nova na call: mesma fonte, nenhuma captura nova, e o Chrome volta a receber.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn bancada_tela_sala_nova() {
    let client = cliente().await;
    let room = entrar(&client).await;
    let me = room.local_participant();
    let mut banca = Banca::new(me.clone());
    banca.ao_vivo(&me, Quality::Media).await;
    andando(&me).await;
    println!("PUBLICADO sala 1");
    sleep(Duration::from_secs(segundos())).await;

    // Mesma sequência do `lifecycle`: a sala some antes de a próxima conectar.
    banca.room.send_replace(None);
    let _ = room.close().await;
    drop((room, me));
    sleep(Duration::from_secs(3)).await;
    let room = entrar(&client).await;
    let me = room.local_participant();
    banca.room.send_replace(Some(me.clone()));
    assert_eq!(banca.estado().await, State::Live);
    assert_eq!(ABERTAS.load(Ordering::SeqCst), 1, "abriu o seletor de novo");
    andando(&me).await;
    println!("PUBLICADO sala 2");
    sleep(Duration::from_secs(segundos())).await;

    banca.parar(&me).await;
    let _ = room.close().await;
    println!("FIM");
}

/// Retomada do SDK, na mesma sala: a faixa segue, e parar acha a publicação mesmo que o
/// SDK tenha trocado o sid.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn bancada_tela_retomada() {
    let client = cliente().await;
    let room = entrar(&client).await;
    let me = room.local_participant();
    let mut banca = Banca::new(me.clone());
    banca.ao_vivo(&me, Quality::Media).await;
    andando(&me).await;

    for scenario in [
        SimulateScenario::SignalReconnect,
        SimulateScenario::FullReconnect,
    ] {
        let antes = tela(&me).expect("publicada").sid();
        println!("CENARIO {scenario:?}");
        room.simulate_scenario(scenario).await.expect("cenário");
        sleep(Duration::from_secs(12)).await;
        let depois = tela(&me).expect("a faixa sumiu").sid();
        println!("SID {} -> {}", antes, depois);
        andando(&me).await;
        assert_eq!(banca.estados.try_recv().ok(), None, "estado mudou sozinho");
    }

    assert_eq!(ABERTAS.load(Ordering::SeqCst), 1, "abriu o seletor de novo");
    banca.parar(&me).await;
    let _ = room.close().await;
    println!("FIM");
}

/// Troca de tela no ar com o Chrome assistindo: a faixa é a mesma do começo ao fim, o
/// tamanho muda e os quadros não param. Com o `npm run dev` do site e as variáveis do
/// `bancada.sh`: `cargo test bancada_tela_troca -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn bancada_tela_troca() {
    let client = cliente().await;
    let room = entrar(&client).await;
    let me = room.local_participant();
    let mut banca = Banca::new(me.clone());
    banca.ao_vivo(&me, Quality::Media).await;
    andando(&me).await;
    let antes = tela(&me).expect("publicada").sid();

    let web = tokio::task::spawn_blocking(|| {
        Command::new("node")
            .arg("src/share/assiste-troca.mjs")
            .output()
            .expect("node")
    });
    // O Chrome entra, clica em Assistir e já está medindo quando a troca sai.
    sleep(Duration::from_secs(15)).await;
    banca.cmd.send(Cmd::Swap(None)).unwrap();
    println!("TROCOU");
    sleep(SELETOR + Duration::from_secs(2)).await;
    assert_eq!(ABERTAS.load(Ordering::SeqCst), 2);
    assert_eq!(VIVAS.load(Ordering::SeqCst), 1, "a captura antiga não saiu");
    assert_eq!(tela(&me).expect("despublicou").sid(), antes, "republicou");
    andando(&me).await;

    let web = web.await.unwrap();
    let saida = String::from_utf8_lossy(&web.stdout);
    println!("{saida}{}", String::from_utf8_lossy(&web.stderr));
    let linha = |nome: &str| {
        saida
            .lines()
            .find_map(|l| l.strip_prefix(nome))
            .unwrap_or_else(|| panic!("faltou {nome}"))
            .trim()
            .to_owned()
    };
    assert_eq!(
        linha("FAIXAS").matches(',').count(),
        0,
        "o Chrome viu outra faixa"
    );
    assert_eq!(linha("SEM_VIDEO"), "0", "o vídeo sumiu no meio");
    assert!(
        linha("TAMANHOS").contains("900x720"),
        "o Chrome não viu a tela nova"
    );
    assert!(banca.estados.try_recv().is_err(), "a troca mexeu no estado");

    banca.parar(&me).await;
    let _ = room.close().await;
    println!("FIM");
}

async fn evento(rx: &mut UnboundedReceiver<Event>) -> Event {
    timeout(ESPERA, rx.recv())
        .await
        .expect("evento não veio")
        .expect("a call acabou sem Ended")
}

/// Caminho inteiro por `Call`, com motor de áudio de verdade e o mic aberto falando TTS (a
/// voz de quem transmite disputa o upload com a tela). `QUALIDADE` escolhe a qualidade
/// (Econômica sem ela) e `PASSO_MS` o intervalo das linhas de stats e de saúde. Fora do
/// `audio/bancada.sh` o motor abriria o mic da máquina.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn bancada_tela_call() {
    assert!(
        std::env::var_os("BANCADA_RAIZ").is_some(),
        "rode por src/audio/bancada.sh, num PipeWire próprio"
    );
    let qualidade = std::env::var("QUALIDADE").unwrap_or_else(|_| "economica".into());
    let quality: Quality = serde_json::from_str(&format!("\"{qualidade}\"")).expect("QUALIDADE");
    let _rig = crate::audio::bancada::Rig::new();
    let falando = Arc::new(AtomicBool::new(false));
    crate::audio::bancada::fala_em_laco(falando.clone());
    // A linha de saúde traz a fila de voz e a memória.
    crate::health::start();
    let prefs = crate::audio::bancada::prefs(NoiseLevel::Off);
    let (engine, mic): (Engine, Receiver<Vec<i16>>) = Engine::start(prefs).expect("motor");
    engine.set_mic_muted(false);
    let client = cliente().await;
    let (call, mut events) = Call::join_with(
        client,
        var("CONCORD_ROOM"),
        INSTALL.to_owned(),
        engine,
        mic,
        false,
        sintetica,
    );

    loop {
        if evento(&mut events).await == Event::Connected {
            break;
        }
    }
    call.start_share(quality, false, None);
    let local_no_ar = |e: &Event| match e {
        Event::Participants(list) => list.iter().any(|p| p.is_local && p.screen_share),
        _ => false,
    };
    let mut estados = vec![];
    while estados.last() != Some(&State::Live) {
        let e = evento(&mut events).await;
        assert!(!local_no_ar(&e) || !estados.is_empty(), "LIVE sem quadro");
        if let Event::Share(state) = e {
            estados.push(state);
        }
    }
    assert_eq!(estados, [State::Choosing, State::Live]);
    println!("PUBLICADO pela call");
    sleep(Duration::from_secs(segundos())).await;

    call.leave();
    let mut viu_off = false;
    loop {
        match evento(&mut events).await {
            Event::Share(State::Off) => viu_off = true,
            Event::Ended(end) => {
                assert_eq!(end, End::Left);
                break;
            }
            _ => {}
        }
    }
    assert!(viu_off, "sair não parou a transmissão");
    falando.store(true, Ordering::SeqCst);
    solta().await;
    println!("FIM");
}

/// Tela com áudio até o Chrome, com apps falsos num PipeWire isolado: o jogo tem que chegar
/// nos dois lados certos, e a aba "Concord", este processo e o mic, nunca. Rode por
/// `src/audio/bancada.sh bancada_tela_audio`, com as variáveis do `share/bancada.sh` e `OUT`.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn bancada_tela_audio() {
    super::app_audio::bancada::isolado();
    let _sons = super::app_audio::bancada::Sons::start();
    let client = cliente().await;
    let room = entrar(&client).await;
    let me = room.local_participant();
    let mut banca = Banca::new(me.clone());
    banca
        .cmd
        .send(Cmd::Start(Quality::Media, true, None))
        .unwrap();
    assert_eq!(banca.estado().await, State::Choosing);
    assert_eq!(banca.estado().await, State::Live);
    som_no_ar(&me).await;
    println!("PUBLICADO com áudio");

    let web = tokio::task::spawn_blocking(|| {
        Command::new("node")
            .arg("src/share/ouve-tela.mjs")
            .output()
            .expect("node")
    });
    sleep(Duration::from_secs(10)).await;
    let enviado = som_enviado(&me).await;
    println!("{enviado}");
    let web = web.await.unwrap();
    let saida = String::from_utf8_lossy(&web.stdout);
    println!("{saida}{}", String::from_utf8_lossy(&web.stderr));
    // Sem `stereo=1` na resposta do SFU o encoder sai mono, com a fonte em 2 canais.
    assert!(enviado.contains("stereo=1"), "o áudio saiu mono");
    let depois = saida
        .lines()
        .find(|l| l.starts_with("DEPOIS"))
        .expect("DEPOIS");
    assert!(depois.contains("440="), "o Chrome não recebeu o áudio");

    // Sala nova: o áudio volta junto do vídeo, sem abrir o seletor de novo.
    banca.room.send_replace(None);
    let _ = room.close().await;
    drop((room, me));
    sleep(Duration::from_secs(3)).await;
    let room = entrar(&client).await;
    let me = room.local_participant();
    banca.room.send_replace(Some(me.clone()));
    assert_eq!(banca.estado().await, State::Live);
    som_no_ar(&me).await;
    sleep(Duration::from_secs(3)).await;
    let enviado = som_enviado(&me).await;
    println!("SALA NOVA {enviado}");
    assert!(
        enviado.contains("stereo=1"),
        "o áudio saiu mono na sala nova"
    );
    assert_eq!(ABERTAS.load(Ordering::SeqCst), 1, "abriu o seletor de novo");

    banca.parar(&me).await;
    let _ = room.close().await;
    println!("FIM");
}

/// Chrome falando a fala TTS na sala, e a call do cliente tem que ouvir em toda volta:
/// entrar e sair com o som de saída tocando, prévia e assistir a tela de outro, e queda
/// pelo SDK. Rode por `src/audio/bancada.sh bancada_ouve`, com as variáveis do
/// `share/bancada.sh` e `OUT`.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn bancada_ouve() {
    use crate::audio::{
        Effect,
        bancada::{Killed, level},
    };
    assert!(
        std::env::var_os("BANCADA_RAIZ").is_some(),
        "rode por src/audio/bancada.sh, num PipeWire próprio"
    );
    for args in [
        "load-module module-null-sink sink_name=bancada_ouve",
        "set-default-sink bancada_ouve",
    ] {
        let _ = Command::new("pactl").args(args.split(' ')).output();
    }
    let _chrome = Killed(
        Command::new("node")
            .arg(format!(
                "{}/ouvinte.mjs",
                option_env!("CONCORD_BANCADA").unwrap_or_default()
            ))
            .env(
                "FAKE_WAV",
                format!(
                    "{}/Portuguese_stable.wav",
                    option_env!("CONCORD_VOZES").unwrap_or_default()
                ),
            )
            .env("WAIT_MS", "900000")
            .spawn()
            .expect("node"),
    );
    let client = cliente().await;
    // Outra pessoa transmitindo: dá a prévia ao entrar e alguém pra assistir.
    let room = entrar(&client).await;
    let me = room.local_participant();
    let mut banca = Banca::new(me.clone());
    banca.ao_vivo(&me, Quality::Economica).await;
    let tela = me.identity().to_string();

    let mut mudas: Vec<String> = vec![];
    let mut ouvir = async |what: String| {
        // Duas janelas: a fala tem pausa entre as frases.
        let rms = tokio::task::spawn_blocking(|| {
            level("bancada_ouve.monitor").max(level("bancada_ouve.monitor"))
        })
        .await
        .unwrap();
        println!("OUVE {what}: rms={rms:.4}");
        if rms < 0.01 {
            mudas.push(what);
        }
    };
    let prefs = AudioPrefs {
        input: None,
        output: None,
        noise: NoiseLevel::Off,
        sensitivity: Sensitivity::Auto,
        mic_gain: MicGain::Auto,
        master: 71,
        volumes: HashMap::new(),
        voice_fx: None,
    };
    for volta in 0..6 {
        let (engine, mic) = Engine::start(prefs.clone()).expect("motor");
        let (call, mut events) = Call::join_with(
            client.clone(),
            var("CONCORD_ROOM"),
            "bancada-ouve".to_owned(),
            engine.clone(),
            mic,
            true,
            sintetica,
        );
        // Conectado e com o Chrome de mic aberto na lista.
        let mut conectou = false;
        loop {
            match evento(&mut events).await {
                Event::Connected => conectou = true,
                Event::Participants(list)
                    if conectou
                        && list
                            .iter()
                            .any(|p| !p.is_local && p.identity != tela && !p.muted) =>
                {
                    break;
                }
                _ => {}
            }
        }
        sleep(Duration::from_secs(2)).await;
        ouvir(format!("volta {volta}")).await;
        if volta == 1 {
            for vez in 0..3 {
                call.watch(Some(tela.clone()));
                sleep(Duration::from_secs(3)).await;
                ouvir(format!("assistindo {vez}")).await;
                call.watch(None);
                sleep(Duration::from_secs(2)).await;
                ouvir(format!("parou de assistir {vez}")).await;
            }
        }
        if volta == 2 {
            for scenario in [
                SimulateScenario::SignalReconnect,
                SimulateScenario::FullReconnect,
                SimulateScenario::ServerLeave,
                SimulateScenario::NodeFailure,
                SimulateScenario::Migration,
            ] {
                call.simulate(scenario);
                let (mut caiu, inicio) = (false, Instant::now());
                while inicio.elapsed() < Duration::from_secs(40) {
                    match timeout(Duration::from_secs(1), events.recv()).await {
                        Ok(Some(Event::Reconnecting { .. })) => caiu = true,
                        Ok(Some(Event::Connected)) if caiu => break,
                        Ok(Some(Event::Ended(end))) => panic!("{scenario:?} acabou: {end:?}"),
                        _ => {}
                    }
                }
                println!("CENARIO {scenario:?}: caiu={caiu}");
                sleep(Duration::from_secs(4)).await;
                ouvir(format!("{scenario:?}")).await;
            }
        }
        // Como o botão de sair: o som, e o motor cai com ele tocando.
        engine.play(Effect::Leave);
        call.leave();
        drop((engine, call));
        while !matches!(evento(&mut events).await, Event::Ended(_)) {}
    }
    banca.parar(&me).await;
    let _ = room.close().await;
    assert!(mudas.is_empty(), "sem voz em: {mudas:?}");
}

/// Roda `assiste-conta.mjs` e devolve os rótulos de espectadores que o site mostrou.
async fn rotulos_do_site() -> String {
    let web = tokio::task::spawn_blocking(|| {
        Command::new("node")
            .arg("src/share/assiste-conta.mjs")
            .output()
            .expect("node")
    })
    .await
    .unwrap();
    let saida = String::from_utf8_lossy(&web.stdout).into_owned();
    println!("{saida}{}", String::from_utf8_lossy(&web.stderr));
    saida
        .lines()
        .find_map(|l| l.strip_prefix("ROTULOS "))
        .expect("ROTULOS")
        .to_owned()
}

/// Ponta a ponta do `concord.watching`: uma sala crua transmite, a call do cliente assiste, e
/// o site tem que mostrar o espectador no tile. Rode por `src/audio/bancada.sh
/// bancada_assistindo`, com as variáveis do `share/bancada.sh` e `OUT`.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn bancada_assistindo() {
    assert!(
        std::env::var_os("BANCADA_RAIZ").is_some(),
        "rode por src/audio/bancada.sh, num PipeWire próprio"
    );
    let client = cliente().await;
    let room = entrar(&client).await;
    let me = room.local_participant();
    let mut banca = Banca::new(me.clone());
    banca.ao_vivo(&me, Quality::Economica).await;
    let sid = tela(&me).expect("publicada").sid().to_string();
    let transmissor = me.identity().to_string();

    let prefs = AudioPrefs {
        input: None,
        output: None,
        noise: NoiseLevel::Off,
        sensitivity: Sensitivity::Auto,
        mic_gain: MicGain::Auto,
        master: 71,
        volumes: HashMap::new(),
        voice_fx: None,
    };
    let (engine, mic): (Engine, Receiver<Vec<i16>>) = Engine::start(prefs).expect("motor");
    let (call, mut events) = Call::join_with(
        client.clone(),
        var("CONCORD_ROOM"),
        "bancada-olha".to_owned(),
        engine,
        mic,
        true,
        sintetica,
    );
    let espectador = loop {
        if let Event::Participants(list) = evento(&mut events).await
            && let Some(l) = list.iter().find(|p| p.is_local)
            && list
                .iter()
                .any(|p| p.identity == transmissor && p.screen_share)
        {
            break l.identity.clone();
        }
    };

    call.watch(Some(transmissor.clone()));
    // O mapa que a UI recebe: o espectador local na transmissão.
    loop {
        if let Event::Viewers(v) = evento(&mut events).await
            && v.get(&transmissor) == Some(&vec![espectador.clone()])
        {
            break;
        }
    }
    println!("CLIENTE_VE {espectador} assistindo {transmissor}");
    // O que a sala crua lê do atributo publicado: o sid da tela, sem mais nada.
    let atributo = loop {
        let lido = room
            .remote_participants()
            .values()
            .find(|p| p.identity().as_str() == espectador)
            .and_then(|p| p.attributes().get("concord.watching").cloned());
        if let Some(v) = lido.filter(|v| !v.is_empty()) {
            break v;
        }
        sleep(Duration::from_millis(200)).await;
    };
    println!("ATRIBUTO {atributo}");
    assert_eq!(atributo, sid);
    // E o que o site leu dele.
    let rotulos = rotulos_do_site().await;
    println!("SITE_ASSISTINDO {rotulos}");
    assert!(
        rotulos.contains("está assistindo"),
        "o site não mostrou: {rotulos}"
    );

    call.watch(None);
    loop {
        if let Event::Viewers(v) = evento(&mut events).await
            && v.is_empty()
        {
            break;
        }
    }
    let rotulos = rotulos_do_site().await;
    println!("SITE_PAROU {rotulos}");
    assert_eq!(rotulos, "[]", "o site seguiu mostrando depois de parar");

    call.leave();
    banca.parar(&me).await;
    let _ = room.close().await;
    println!("FIM");
}

/// Quadros de câmera de `quem` que chegam em `tempo`, e o tamanho do último.
async fn quadros_de_camera(call: &Call, quem: &str, tempo: Duration) -> (u32, Option<(u32, u32)>) {
    let (mut n, mut tamanho, inicio) = (0, None, Instant::now());
    while inicio.elapsed() < tempo {
        if let Some(p) = call.cameras().take(quem) {
            n += 1;
            tamanho = Some((p.width, p.height));
        }
        sleep(Duration::from_millis(5)).await;
    }
    (n, tamanho)
}

/// Espera a câmera de `quem` na lista como `ligada`, ou a pessoa fora da sala com `None`.
async fn camera_fica(events: &mut UnboundedReceiver<Event>, quem: &str, ligada: Option<bool>) {
    loop {
        if let Event::Participants(list) = evento(events).await {
            let agora = list.iter().find(|p| p.identity == quem).map(|p| p.camera);
            if agora == ligada {
                return;
            }
        }
    }
}

/// Câmera do Chrome até o cliente: assina ao ligar, quadros chegando, nada com ela muda,
/// volta, e nada depois que a pessoa sai. Rode por `src/audio/bancada.sh bancada_camera`,
/// com as variáveis do `share/bancada.sh` e `OUT`.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn bancada_camera() {
    use crate::audio::bancada::Killed;
    assert!(
        std::env::var_os("BANCADA_RAIZ").is_some(),
        "rode por src/audio/bancada.sh, num PipeWire próprio"
    );
    let _ = Command::new("pactl")
        .args(["load-module", "module-null-sink", "sink_name=bancada"])
        .output();
    let prefs = AudioPrefs {
        input: None,
        output: None,
        noise: NoiseLevel::Off,
        sensitivity: Sensitivity::Auto,
        mic_gain: MicGain::Auto,
        master: 71,
        volumes: HashMap::new(),
        voice_fx: None,
    };
    let client = cliente().await;
    // Outra pessoa transmitindo: a prévia e o Assistir seguem com a câmera assinada.
    let room = entrar_como(&client, "bancada-camera-tela").await;
    let me = room.local_participant();
    let mut banca = Banca::new(me.clone());
    banca.ao_vivo(&me, Quality::Economica).await;
    let tela = me.identity().to_string();

    let (engine, mic) = Engine::start(prefs).expect("motor");
    let (call, mut events) = Call::join_with(
        client,
        var("CONCORD_ROOM"),
        "bancada-camera".to_owned(),
        engine,
        mic,
        true,
        sintetica,
    );
    let (mut conectou, mut previa) = (false, None);
    while !conectou || previa.is_none() {
        match evento(&mut events).await {
            Event::Connected => conectou = true,
            Event::Preview(quem, p) if quem == tela => previa = Some((p.width, p.height)),
            _ => {}
        }
    }
    println!("PREVIA da tela: {previa:?}");
    let mut chrome = Killed(
        Command::new("node")
            .arg("src/share/camera.mjs")
            .spawn()
            .expect("node"),
    );
    let quem = loop {
        if let Event::Participants(list) = evento(&mut events).await
            && let Some(p) = list.iter().find(|p| !p.is_local && p.camera)
        {
            break p.identity.clone();
        }
    };
    let segundos = 8;
    let (ligada, tamanho) = quadros_de_camera(&call, &quem, Duration::from_secs(segundos)).await;
    println!(
        "CAMERA LIGADA: {ligada} quadros em {segundos} s ({:.1}/s), {tamanho:?}",
        ligada as f32 / segundos as f32
    );

    call.watch(Some(tela.clone()));
    let (mut telas, mut cameras, inicio) = (0, 0, Instant::now());
    while inicio.elapsed() < Duration::from_secs(3) {
        telas += u32::from(call.screen().take().is_some());
        cameras += u32::from(call.cameras().take(&quem).is_some());
        sleep(Duration::from_millis(5)).await;
    }
    call.watch(None);
    println!("ASSISTINDO: {telas} quadros da tela e {cameras} da câmera em 3 s");

    camera_fica(&mut events, &quem, Some(false)).await;
    // O que já estava a caminho ainda chega, e fica de fora da conta.
    sleep(Duration::from_secs(1)).await;
    call.cameras().take(&quem);
    let (muda, _) = quadros_de_camera(&call, &quem, Duration::from_secs(4)).await;
    println!("CAMERA MUTADA: {muda} quadros em 4 s");

    camera_fica(&mut events, &quem, Some(true)).await;
    let (voltou, tamanho) = quadros_de_camera(&call, &quem, Duration::from_secs(4)).await;
    println!("CAMERA VOLTOU: {voltou} quadros em 4 s, {tamanho:?}");

    camera_fica(&mut events, &quem, None).await;
    // Sem esvaziar: o que sobrou some quando a tarefa da câmera cai, logo depois.
    sleep(Duration::from_secs(1)).await;
    let (saiu, _) = quadros_de_camera(&call, &quem, Duration::from_secs(2)).await;
    println!("CAMERA SAIU: {saiu} quadros em 2 s");
    // Matar o node no meio deixaria o Chrome dele vivo, preso ao perfil.
    let _ = chrome.0.wait();

    call.leave();
    while !matches!(evento(&mut events).await, Event::Ended(_)) {}
    banca.parar(&me).await;
    let _ = room.close().await;
    assert!(ligada >= segundos as u32 * 10, "câmera ligada: {ligada}");
    assert!(telas >= 10, "tela assistida: {telas}");
    assert!(cameras >= 30, "câmera enquanto assiste: {cameras}");
    assert_eq!(muda, 0, "câmera muda ainda manda quadro");
    assert!(voltou >= 20, "câmera de volta: {voltou}");
    assert_eq!(saiu, 0, "quadro depois de sair");
}

/// Espera `quem` na lista com `not_hearing_me` igual a `esperado`, ou desiste em `tempo`.
async fn nao_ouve(
    events: &mut UnboundedReceiver<Event>,
    quem: &str,
    esperado: bool,
    tempo: Duration,
) -> bool {
    timeout(tempo, async {
        loop {
            if let Event::Participants(list) = evento(events).await
                && list
                    .iter()
                    .any(|p| p.identity == quem && p.not_hearing_me == esperado)
            {
                return;
            }
        }
    })
    .await
    .is_ok()
}

/// Selo de "não está te ouvindo": o Chrome muta o cliente pelo card de volume, o atributo
/// `concord.muted` chega e `not_hearing_me` acende; desmutar apaga. Rode por
/// `src/audio/bancada.sh bancada_avisos`, com as variáveis do `share/bancada.sh` e `OUT`.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn bancada_avisos() {
    use crate::audio::bancada::Killed;
    assert!(
        std::env::var_os("BANCADA_RAIZ").is_some(),
        "rode por src/audio/bancada.sh, num PipeWire próprio"
    );
    let _ = Command::new("pactl")
        .args(["load-module", "module-null-sink", "sink_name=bancada"])
        .output();
    let prefs = AudioPrefs {
        input: None,
        output: None,
        noise: NoiseLevel::Off,
        sensitivity: Sensitivity::Auto,
        mic_gain: MicGain::Auto,
        master: 71,
        volumes: HashMap::new(),
        voice_fx: None,
    };
    let (engine, mic) = Engine::start(prefs).expect("motor");
    let (call, mut events) = Call::join_with(
        cliente().await,
        var("CONCORD_ROOM"),
        "bancada-avisos".to_owned(),
        engine,
        mic,
        true,
        sintetica,
    );
    while !matches!(evento(&mut events).await, Event::Connected) {}
    let mut chrome = Killed(
        Command::new("node")
            .arg("src/share/avisos.mjs")
            .spawn()
            .expect("node"),
    );
    // O Chrome entra e ninguém o silenciou: o selo ainda não existe.
    let quem = loop {
        if let Event::Participants(list) = evento(&mut events).await
            && let Some(p) = list.iter().find(|p| !p.is_local)
        {
            assert!(!p.not_hearing_me, "selo antes de mutar");
            break p.identity.clone();
        }
    };
    let ligou = nao_ouve(&mut events, &quem, true, Duration::from_secs(40)).await;
    println!("SELO LIGOU: {ligou}");
    let apagou = nao_ouve(&mut events, &quem, false, Duration::from_secs(40)).await;
    println!("SELO APAGOU: {apagou}");
    let _ = chrome.0.wait();
    call.leave();
    while !matches!(evento(&mut events).await, Event::Ended(_)) {}
    assert!(ligou, "o Chrome mutou e o selo não acendeu");
    assert!(apagou, "o Chrome desmutou e o selo não apagou");
}

fn rss_mb() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
        .unwrap_or(0)
        / 1024
}

/// CPU do processo até agora, em segundos (utime + stime, a 100 Hz).
fn cpu_s() -> f64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let campos: Vec<&str> = stat
        .rsplit(')')
        .next()
        .unwrap_or("")
        .split_whitespace()
        .collect();
    let tique = |i: usize| {
        campos
            .get(i)
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(0.0)
    };
    (tique(11) + tique(12)) / 100.0
}

/// RAM de quem assiste: a call assiste a tela do `bancada_tela_qualidade` e uma thread faz o
/// papel da interface, pegando o quadro a 60 Hz e segurando o último, como a `Allocation`.
/// Rode por `src/audio/bancada.sh bancada_assiste_ram`, com o publicador já no ar.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn bancada_assiste_ram() {
    assert!(
        std::env::var_os("BANCADA_RAIZ").is_some(),
        "rode por src/audio/bancada.sh"
    );
    let prefs = AudioPrefs {
        input: None,
        output: None,
        noise: NoiseLevel::Off,
        sensitivity: Sensitivity::Auto,
        mic_gain: MicGain::Auto,
        master: 71,
        volumes: HashMap::new(),
        voice_fx: None,
    };
    let (engine, mic): (Engine, Receiver<Vec<i16>>) = Engine::start(prefs).expect("motor");
    let (call, mut events) = Call::join_with(
        cliente().await,
        var("CONCORD_ROOM"),
        "bancada-assiste".to_owned(),
        engine,
        mic,
        true,
        sintetica,
    );
    let alvo = loop {
        if let Event::Participants(list) = evento(&mut events).await
            && let Some(p) = list.iter().find(|p| !p.is_local && p.screen_share)
        {
            break p.identity.clone();
        }
    };
    println!("RSS antes de assistir: {} MB", rss_mb());
    let (cpu0, t0) = (cpu_s(), Instant::now());
    call.watch(Some(alvo));
    let tela = call.screen().clone();
    let fim = Instant::now() + Duration::from_secs(segundos());
    let ui = thread::spawn(move || {
        let (mut quadros, mut ultimo, mut tam) = (0u32, None, (0, 0));
        let mut marca = Instant::now();
        while Instant::now() < fim {
            if let Some(p) = tela.take() {
                quadros += 1;
                tam = (p.width, p.height);
                ultimo = Some(iced::widget::image::Handle::from_rgba(
                    p.width, p.height, p.rgba,
                ));
            }
            if marca.elapsed() >= Duration::from_secs(5) {
                marca = Instant::now();
                println!(
                    "RSS {} MB, {quadros} quadros de {}x{}",
                    rss_mb(),
                    tam.0,
                    tam.1
                );
            }
            thread::sleep(Duration::from_millis(16));
        }
        drop(ultimo);
    });
    while !ui.is_finished() {
        let _ = timeout(Duration::from_millis(500), events.recv()).await;
    }
    let cpu = (cpu_s() - cpu0) / t0.elapsed().as_secs_f64() * 100.0;
    println!("RSS ao parar: {} MB, CPU {cpu:.1}% de um núcleo", rss_mb());
    call.watch(None);
    sleep(Duration::from_secs(5)).await;
    println!("RSS 5 s depois de parar: {} MB", rss_mb());
    call.leave();
    solta().await;
    println!("FIM");
}
