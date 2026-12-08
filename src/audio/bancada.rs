//! Bancada com o motor real, por `src/audio/bancada.sh`. Topologia do `rig.sh` do spike:
//! saída -> atraso de 50 ms -> "sala" -> mic falso, tudo em sinks nulos.
use std::{
    fs,
    io::Read,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use super::*;

// Pasta da bancada web (puppeteer e wav), por `CONCORD_BANCADA` na compilação.
const WAV_DIR: &str = match option_env!("CONCORD_BANCADA") {
    Some(p) => p,
    None => "",
};
/// Frases em português de TTS, fora do repositório como os wav do spike. `fala.wav` é
/// rajada sintética, não voz: o RNNoise quase nunca passa de 0,9 nela.
const VOZ_DIR: &str = match option_env!("CONCORD_VOZES") {
    Some(p) => p,
    None => "",
};
const VOZES: [&str; 6] = [
    "local_Portuguese",
    "local_PortugueseBusiness",
    "local_PortugueseGrandpaFarm",
    "Portuguese_stable",
    "Portuguese_expressive",
    "podcast_pizza",
];
const FONE: &str = "BancadaFone";
const MIC: &str = "BancadaMic";

fn pactl(args: &[&str]) -> String {
    let out = Command::new("pactl").args(args).output().expect("pactl");
    assert!(
        out.status.success(),
        "pactl {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Módulos carregados. Soltar descarrega, mesmo com o teste em pânico.
pub(crate) struct Rig(Vec<String>);

impl Rig {
    pub(crate) fn new() -> Self {
        let mut rig = Rig(vec![]);
        rig.load(
            "module-null-sink sink_name=bancada_fone channels=2 rate=48000 \
             sink_properties=device.description=BancadaFone",
        );
        rig.load(
            "module-null-sink sink_name=bancada_sala channels=1 channel_map=mono rate=48000 \
             sink_properties=device.description=BancadaSala",
        );
        rig.load("module-loopback source=bancada_fone.monitor sink=bancada_sala latency_msec=50");
        rig.load(
            "module-remap-source master=bancada_sala.monitor source_name=bancada_mic channels=1 \
             channel_map=mono source_properties=device.description=BancadaMic",
        );
        thread::sleep(Duration::from_secs(1));
        // Nome errado cai no padrão do sistema, que fora do `bancada.sh` é a caixa real.
        let found = devices();
        assert!(found.outputs.iter().any(|d| d == FONE), "{found:?}");
        assert!(found.inputs.iter().any(|d| d == MIC), "{found:?}");
        rig
    }

    fn load(&mut self, module: &str) -> String {
        let args: Vec<&str> = ["load-module"]
            .into_iter()
            .chain(module.split_whitespace())
            .collect();
        let id = pactl(&args);
        self.0.push(id.clone());
        id
    }

    fn unload(&mut self, id: &str) {
        pactl(&["unload-module", id]);
        self.0.retain(|m| m != id);
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        for id in self.0.iter().rev() {
            let _ = Command::new("pactl")
                .args(["unload-module", id])
                .stderr(Stdio::null())
                .status();
        }
    }
}

pub(crate) fn prefs(noise: NoiseLevel) -> AudioPrefs {
    AudioPrefs {
        input: Some(MIC.into()),
        output: Some(FONE.into()),
        noise,
        sensitivity: Sensitivity::Auto,
        mic_gain: MicGain::Auto,
        master: 71,
        volumes: HashMap::new(),
        voice_fx: None,
    }
}

fn wav(name: &str) -> Vec<i16> {
    fs::read(format!("{WAV_DIR}/{name}")).expect("wav")[44..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect()
}

/// Empurra PCM em tempo real, como a sala faria, até ser solto.
struct Far(Arc<AtomicBool>);

impl Far {
    fn play(mut sink: VoiceSink, pcm: Vec<i16>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        thread::spawn(move || {
            let start = Instant::now();
            for (i, block) in pcm.as_chunks::<FRAME>().0.iter().cycle().enumerate() {
                if done.load(Ordering::Relaxed) {
                    return;
                }
                sink.push(block);
                let next = start + Duration::from_millis(10) * (i as u32 + 1);
                thread::sleep(next.saturating_duration_since(Instant::now()));
            }
        });
        Far(stop)
    }
}

impl Drop for Far {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct Energy {
    sum: f64,
    tone: f64,
    samples: u64,
}

impl Energy {
    fn add(&mut self, block: &[i16]) {
        self.sum += block.iter().map(|s| (*s as f64).powi(2)).sum::<f64>();
        self.tone += goertzel(block, 1000.0);
        self.samples += block.len() as u64;
    }

    fn rms(&self) -> f64 {
        (self.sum / self.samples.max(1) as f64).sqrt() / 32768.0
    }
}

/// Energia de uma frequência num bloco: separa o tom "perto" do eco.
fn goertzel(x: &[i16], hz: f64) -> f64 {
    let w = std::f64::consts::TAU * hz / RATE as f64;
    let c = 2.0 * w.cos();
    let (mut a, mut b) = (0f64, 0f64);
    for s in x {
        let v = *s as f64 + c * a - b;
        b = a;
        a = v;
    }
    a * a + b * b - c * a * b
}

fn db(a: f64, b: f64) -> f64 {
    10.0 * (a.max(1e-9) / b.max(1e-9)).log10()
}

/// `parec` de uma fonte, em paralelo ao motor: enxerga o sinal antes do APM.
struct Capture {
    child: Child,
    energy: Arc<Mutex<Energy>>,
}

impl Capture {
    fn start(source: &str) -> Self {
        let mut child = Command::new("parec")
            .args(["-d", source, "--format=s16le", "--rate=48000"])
            .args(["--channels=1", "--raw", "--latency-msec=10"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("parec");
        let mut stdout = child.stdout.take().unwrap();
        let energy = Arc::new(Mutex::new(Energy::default()));
        let sum = energy.clone();
        thread::spawn(move || {
            let mut bytes = [0u8; FRAME * 2];
            while stdout.read_exact(&mut bytes).is_ok() {
                let block: Vec<i16> = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| i16::from_le_bytes([b[0], b[1]]))
                    .collect();
                sum.lock().unwrap().add(&block);
            }
        });
        Capture { child, energy }
    }

    fn reset(&self) {
        *self.energy.lock().unwrap() = Energy::default();
    }

    fn rms(&self) -> f64 {
        self.energy.lock().unwrap().rms()
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Frases de TTS uma atrás da outra no mic falso, com 1 s de pausa, até `stop`. A frase que
/// estiver tocando termina sozinha.
pub(crate) fn fala_em_laco(stop: Arc<AtomicBool>) {
    assert!(!VOZ_DIR.is_empty(), "compile com CONCORD_VOZES");
    thread::spawn(move || {
        for nome in VOZES.iter().cycle() {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            let _ = Command::new("paplay")
                .args(["--device=bancada_sala", &format!("{VOZ_DIR}/{nome}.wav")])
                .status();
            thread::sleep(Duration::from_secs(1));
        }
    });
}

pub(crate) struct Killed(pub(crate) Child);

impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn play_near(file: &str) -> Killed {
    Killed(
        Command::new("paplay")
            .args(["--device=bancada_sala", &format!("{WAV_DIR}/{file}")])
            .spawn()
            .expect("paplay"),
    )
}

/// Conta os blocos do mic durante `time`, somando a energia de quem foi passado.
fn drain(mic: &mut MicFrames, time: Duration, mut energy: Option<&mut Energy>) -> (usize, usize) {
    let end = Instant::now() + time;
    let (mut blocks, mut silent) = (0, 0);
    while Instant::now() < end {
        match mic.try_recv() {
            Ok(block) => {
                assert_eq!(block.len(), FRAME);
                blocks += 1;
                silent += block.iter().all(|s| *s == 0) as usize;
                if let Some(e) = &mut energy {
                    e.add(&block);
                }
            }
            Err(_) => thread::sleep(Duration::from_millis(1)),
        }
    }
    (blocks, silent)
}

/// Aquece 10 s pro AEC convergir e mede 10 s.
fn round(name: &str, noise: NoiseLevel, gate: bool, far: bool, near: Option<&str>) {
    mic::BYPASS_GATE.store(!gate, Ordering::Relaxed);
    let (engine, mut mic) = Engine::start(prefs(noise)).expect("start");
    let raw = Capture::start("bancada_mic");
    let _far = far.then(|| {
        let sink = engine.add_voice("far".into(), "ana".into());
        Far::play(sink, wav("fala.wav"))
    });
    let _near = near.map(play_near);
    let (muted_blocks, _) = drain(&mut mic, Duration::from_secs(1), None);
    assert_eq!(muted_blocks, 0, "mudo não entrega bloco");
    engine.set_mic_muted(false);
    drain(&mut mic, Duration::from_secs(9), None);

    raw.reset();
    let (mut out, mut worst) = (Energy::default(), 0f64);
    let (mut blocks, mut silent) = (0, 0);
    for _ in 0..10 {
        let mut second = Energy::default();
        let (b, s) = drain(&mut mic, Duration::from_secs(1), Some(&mut second));
        (blocks, silent) = (blocks + b, silent + s);
        worst = worst.max(second.rms());
        out.sum += second.sum;
        out.tone += second.tone;
        out.samples += second.samples;
    }
    let raw = raw.energy.lock().unwrap();
    println!(
        "BANCADA {name}: blocos/s={} blocos_zerados={:.0}% mic_rms={:.5} saida_rms={:.6} \
         pior_segundo={:.6} queda={:.1} dB tom_1k_queda={:.1} dB",
        blocks / 10,
        silent as f64 * 100.0 / blocks.max(1) as f64,
        raw.rms(),
        out.rms(),
        worst,
        db(
            raw.sum / raw.samples.max(1) as f64,
            out.sum / out.samples.max(1) as f64
        ),
        db(
            raw.tone / raw.samples.max(1) as f64,
            out.tone / out.samples.max(1) as f64
        ),
    );
    assert!(
        (95..=105).contains(&(blocks / 10)),
        "{blocks} blocos em 10 s"
    );
}

#[test]
#[ignore = "precisa de servidor de áudio: src/audio/bancada.sh"]
fn bancada_eco() {
    let _rig = Rig::new();
    use NoiseLevel::*;
    round("eco, só APM sem gate", Off, false, true, None);
    round("eco, APM+NS sem gate", Apm, false, true, None);
    round("eco, APM+RNNoise sem gate", Rnnoise, false, true, None);
    round("eco, Off com gate", Off, true, true, None);
    round("eco, Apm com gate", Apm, true, true, None);
    round(
        "eco, motor padrão (Rnnoise e gate)",
        Rnnoise,
        true,
        true,
        None,
    );
    round(
        "voz perto sem eco, motor padrão",
        Rnnoise,
        true,
        false,
        Some("fala.wav"),
    );
    round(
        "eco + tom perto, Off com gate",
        Off,
        true,
        true,
        Some("perto.wav"),
    );
}

/// O que chega numa fonte em pouco mais de 1 s.
pub(crate) fn level(source: &str) -> f64 {
    let capture = Capture::start(source);
    thread::sleep(Duration::from_millis(1200));
    capture.rms()
}

fn blocks_per_second(mic: &mut MicFrames) -> usize {
    drain(mic, Duration::from_millis(100), None);
    drain(mic, Duration::from_secs(1), None).0
}

/// Threads filhas herdam o nome, então zero quer dizer que os streams também foram.
fn audio_threads() -> usize {
    fs::read_dir("/proc/self/task")
        .unwrap()
        .flatten()
        .filter(|t| {
            fs::read_to_string(t.path().join("comm")).is_ok_and(|c| c.trim() == "concord-audio")
        })
        .count()
}

fn streams() -> String {
    format!(
        "saída [{}] entrada [{}]",
        pactl(&["list", "short", "sink-inputs"]).replace('\n', "; "),
        pactl(&["list", "short", "source-outputs"]).replace('\n', "; "),
    )
}

/// Só no `bancada.sh`: cair no padrão do sistema aqui toca de verdade.
#[test]
#[ignore = "precisa do PipeWire próprio: src/audio/bancada.sh"]
fn bancada_queda() {
    let raiz = std::env::var("BANCADA_RAIZ").expect("rode por src/audio/bancada.sh");
    let wait = Duration::from_secs(3);
    let mut rig = Rig::new();
    let mic_module = rig.0[3].clone();
    let dois = rig.load(
        "module-null-sink sink_name=bancada_dois channels=2 rate=48000 \
         sink_properties=device.description=BancadaDois",
    );
    rig.load(
        "module-null-sink sink_name=bancada_reserva channels=2 rate=48000 \
         sink_properties=device.description=BancadaReserva",
    );
    pactl(&["set-default-sink", "bancada_reserva"]);
    pactl(&["set-default-source", "bancada_reserva.monitor"]);
    let found = devices();
    println!("BANCADA dispositivos: {found:?}");
    assert!(!found.inputs.iter().any(|d| d.starts_with("Monitor")));

    let (engine, mut mic) = Engine::start(prefs(NoiseLevel::Off)).expect("start");
    let sink = engine.add_voice("far".into(), "ana".into());
    let _far = Far::play(sink, wav("fala.wav"));
    engine.set_mic_muted(false);
    let check = |source: &str, mic: &mut MicFrames, what: &str| {
        let (rms, blocks) = (level(source), blocks_per_second(mic));
        println!(
            "BANCADA {what}: {source} rms={rms:.4} blocos/s={blocks} | {}",
            streams()
        );
        assert!(rms > 0.05 && blocks >= 90, "{what}");
    };
    check("bancada_fone.monitor", &mut mic, "início");

    engine.set_deafened(true);
    thread::sleep(Duration::from_millis(200));
    let deaf = level("bancada_fone.monitor");
    println!("BANCADA surdo: rms={deaf}");
    assert_eq!(deaf, 0.0);
    engine.set_deafened(false);

    engine.set_noise(NoiseLevel::Apm);
    engine.set_output(Some("BancadaDois".into()));
    thread::sleep(Duration::from_millis(500));
    check("bancada_dois.monitor", &mut mic, "set_output");
    assert_eq!(level("bancada_fone.monitor"), 0.0, "saída antiga parou");

    engine.set_input(None);
    thread::sleep(Duration::from_millis(500));
    assert!(blocks_per_second(&mut mic) >= 90, "set_input");
    engine.set_input(Some(MIC.into()));
    thread::sleep(Duration::from_millis(500));

    rig.unload(&mic_module);
    println!("BANCADA mic sumiu: {}", streams());
    thread::sleep(wait);
    check("bancada_dois.monitor", &mut mic, "mic sumiu");

    rig.unload(&dois);
    println!("BANCADA saída sumiu: {}", streams());
    thread::sleep(wait);
    check("bancada_reserva.monitor", &mut mic, "saída sumiu");

    // Servidor cai: aqui é o erro do callback que tem que reabrir.
    let pid = fs::read_to_string(format!("{raiz}/pulse/pid")).unwrap();
    assert!(
        Command::new("kill")
            .arg(pid.trim())
            .status()
            .unwrap()
            .success()
    );
    rig.0.clear();
    thread::sleep(Duration::from_secs(1));
    rig.load(
        "module-null-sink sink_name=bancada_nova channels=2 rate=48000 \
         sink_properties=device.description=BancadaNova",
    );
    thread::sleep(wait);
    check("bancada_nova.monitor", &mut mic, "servidor voltou");

    drop(engine);
    thread::sleep(Duration::from_millis(500));
    assert_eq!(audio_threads(), 0, "motor para com o último clone");

    let saved = AudioPrefs {
        input: Some("Sumiu".into()),
        output: Some("Sumiu".into()),
        ..prefs(NoiseLevel::Off)
    };
    let (engine, mut mic) = Engine::start(saved).expect("salvo sumiu cai no padrão");
    let sink = engine.add_voice("far".into(), "ana".into());
    let _far = Far::play(sink, wav("fala.wav"));
    engine.set_mic_muted(false);
    thread::sleep(Duration::from_millis(300));
    check("bancada_nova.monitor", &mut mic, "dispositivo salvo sumiu");
    let clone = engine.clone();
    drop(engine);
    thread::sleep(Duration::from_millis(100));
    assert!(audio_threads() > 0, "um clone mantém o motor");
    drop(clone);
    thread::sleep(Duration::from_millis(500));
    assert_eq!(audio_threads(), 0);
    println!("BANCADA fim: {}", streams());
}

/// Som de saída tocando quando o motor cai, como ao sair da call: a call seguinte ouve, e
/// saída que morre no meio do som não prende a thread.
#[test]
#[ignore = "precisa do PipeWire próprio: src/audio/bancada.sh"]
fn bancada_som_de_saida() {
    let raiz = std::env::var("BANCADA_RAIZ").expect("rode por src/audio/bancada.sh");
    let mut rig = Rig::new();
    for volta in 0..5 {
        let (engine, _mic) = Engine::start(prefs(NoiseLevel::Off)).expect("start");
        let _far = Far::play(
            engine.add_voice("far".into(), "ana".into()),
            wav("fala.wav"),
        );
        let rms = level("bancada_fone.monitor");
        println!(
            "BANCADA volta {volta}: rms={rms:.4} threads={}",
            audio_threads()
        );
        assert!(rms > 0.05, "volta {volta} sem voz");
        engine.play(Effect::Leave);
        drop(engine);
    }
    thread::sleep(Duration::from_secs(3));
    assert_eq!(audio_threads(), 0, "o som acabou e as threads também");

    let (engine, _mic) = Engine::start(prefs(NoiseLevel::Off)).expect("start");
    thread::sleep(Duration::from_millis(300));
    engine.play(Effect::Leave);
    drop(engine);
    let pid = fs::read_to_string(format!("{raiz}/pulse/pid")).unwrap();
    assert!(
        Command::new("kill")
            .arg(pid.trim())
            .status()
            .unwrap()
            .success()
    );
    rig.0.clear();
    thread::sleep(LINGER_TEST);
    println!("BANCADA saída morreu no som: threads={}", audio_threads());
    assert_eq!(audio_threads(), 0, "saída morta segurou a thread");
}

/// Prazo do `LINGER` do motor com folga.
const LINGER_TEST: Duration = Duration::from_secs(4);

/// Som avulso, sem o motor: abre só a saída, nunca o mic, toca o som inteiro e fecha. Salvo
/// que não existe cai no padrão.
#[test]
#[ignore = "precisa do PipeWire próprio: src/audio/bancada.sh"]
fn bancada_som_avulso() {
    std::env::var("BANCADA_RAIZ").expect("rode por src/audio/bancada.sh");
    let _rig = Rig::new();
    pactl(&["set-default-sink", "bancada_fone"]);
    let som = |nome: &str| {
        fs::read_dir("/proc/self/task")
            .unwrap()
            .flatten()
            .filter(|t| fs::read_to_string(t.path().join("comm")).is_ok_and(|c| c.trim() == nome))
            .count()
    };
    // Energia que o som tem de deixar na saída, em `i16` ao quadrado, com o ganho dos efeitos.
    let esperada: f64 = Effect::Notify
        .pcm()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&b| (f64::from(i16::from_le_bytes(b)) * 0.6).powi(2))
        .sum();
    let conta = |o: &str| pactl(&["list", "short", o]).lines().count();
    for saida in [Some(FONE), Some("NaoExiste"), None] {
        let capture = Capture::start("bancada_fone.monitor");
        thread::sleep(Duration::from_millis(300));
        capture.reset();
        // O loopback e o mic falso da bancada já são streams.
        let antes = (conta("sink-inputs"), conta("source-outputs"));
        let t0 = Instant::now();
        play_once(Effect::Notify, saida);
        assert!(t0.elapsed() < Duration::from_millis(50), "bloqueou");
        thread::sleep(Duration::from_millis(400));
        let tocando = (conta("sink-inputs"), conta("source-outputs"));
        let links = Command::new("pw-link").arg("-l").output().expect("pw-link");
        let links = String::from_utf8_lossy(&links.stdout).into_owned();
        while som("concord-som") > 0 && t0.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(10));
        }
        let durou = t0.elapsed();
        thread::sleep(Duration::from_millis(300));
        let chegou = capture.energy.lock().unwrap().sum;
        let razao = 10.0 * (chegou / esperada).log10();
        let depois = (conta("sink-inputs"), conta("source-outputs"));
        println!(
            "BANCADA som avulso {saida:?}: chegou {razao:+.2} dB da energia do som, thread \
             {durou:?}, streams (saída, entrada) antes {antes:?} tocando {tocando:?} depois \
             {depois:?}\n{links}",
        );
        // O nó do cpal só manda pro fone: nenhuma porta de entrada, nenhum mic aberto.
        let nosso: Vec<&str> = links
            .split("\ncpal-pulseaudio-")
            .skip(1)
            .flat_map(|bloco| bloco.lines().take(2))
            .collect();
        assert_eq!(nosso.len(), 4, "{nosso:?}");
        assert!(nosso[0].ends_with(":output_FL") && nosso[1].ends_with("bancada_fone:playback_FL"));
        assert!(nosso[2].ends_with(":output_FR") && nosso[3].ends_with("bancada_fone:playback_FR"));
        assert_eq!(
            tocando,
            (antes.0 + 1, antes.1),
            "uma saída a mais e entrada nenhuma"
        );
        assert_eq!(depois, antes, "fechou");
        assert!(razao.abs() < 1.0, "{saida:?}: {razao:.2} dB");
        assert_eq!(som("concord-som"), 0, "a thread acabou");
    }
}

/// Fone Bluetooth que some e volta, e padrão do sistema que muda: a voz vai junto. Sem
/// isso, o stream ficava no dispositivo pra onde o servidor o empurrou, sem erro nenhum.
#[test]
#[ignore = "precisa do PipeWire próprio: src/audio/bancada.sh"]
fn bancada_bluetooth() {
    std::env::var("BANCADA_RAIZ").expect("rode por src/audio/bancada.sh");
    let wait = Duration::from_secs(3);
    let bt = "module-null-sink sink_name=bancada_bt channels=2 rate=48000 \
              sink_properties=device.description=BancadaBT";
    let mut rig = Rig::new();
    rig.load(
        "module-null-sink sink_name=bancada_reserva channels=2 rate=48000 \
         sink_properties=device.description=BancadaReserva",
    );
    pactl(&["set-default-sink", "bancada_reserva"]);
    let mut falhas = vec![];
    let mut ouve = |sink: &str, what: &str| {
        let rms = level(&format!("{sink}.monitor"));
        println!("BANCADA {what}: {sink} rms={rms:.4} | {}", streams());
        if rms < 0.05 {
            falhas.push(what.to_owned());
        }
    };

    let escolhido = AudioPrefs {
        output: Some("BancadaBT".into()),
        ..prefs(NoiseLevel::Off)
    };
    let (engine, _mic) = Engine::start(escolhido).expect("start");
    let _far = Far::play(
        engine.add_voice("far".into(), "ana".into()),
        wav("fala.wav"),
    );
    ouve("bancada_reserva", "fone desligado ao entrar");
    let modulo = rig.load(bt);
    thread::sleep(wait);
    ouve("bancada_bt", "fone ligou depois");
    rig.unload(&modulo);
    thread::sleep(wait);
    ouve("bancada_reserva", "fone caiu");
    rig.load(bt);
    thread::sleep(wait);
    ouve("bancada_bt", "fone voltou");
    drop((_far, engine));

    // Fone que é também o padrão do sistema, como um fone Bluetooth: cai e volta como padrão.
    pactl(&["set-default-sink", "bancada_bt"]);
    let escolhido = AudioPrefs {
        output: Some("BancadaBT".into()),
        ..prefs(NoiseLevel::Off)
    };
    let (engine, _mic) = Engine::start(escolhido).expect("start");
    let _far = Far::play(
        engine.add_voice("far".into(), "ana".into()),
        wav("fala.wav"),
    );
    ouve("bancada_bt", "fone padrão");
    let modulo = rig.0.last().unwrap().clone();
    rig.unload(&modulo);
    thread::sleep(wait);
    ouve("bancada_reserva", "fone padrão caiu");
    rig.load(bt);
    pactl(&["set-default-sink", "bancada_bt"]);
    thread::sleep(wait);
    ouve("bancada_bt", "fone padrão voltou");
    drop((_far, engine));
    pactl(&["set-default-sink", "bancada_reserva"]);

    let padrao = AudioPrefs {
        output: None,
        ..prefs(NoiseLevel::Off)
    };
    let (engine, _mic) = Engine::start(padrao).expect("start");
    let _far = Far::play(
        engine.add_voice("far".into(), "ana".into()),
        wav("fala.wav"),
    );
    ouve("bancada_reserva", "padrão");
    pactl(&["set-default-sink", "bancada_bt"]);
    thread::sleep(wait);
    ouve("bancada_bt", "padrão mudou");
    assert!(falhas.is_empty(), "sem voz em: {falhas:?}");
}

// --- Calibração do limitador -------------------------------------------------

/// Nível da fala normal, e o gabarito: bloco com fala é o que passa de 20 dB abaixo dela.
const FALA_DB: f32 = -24.0;
const COM_FALA_DB: f32 = FALA_DB - 20.0;
/// Pausa maior que isto começa outra frase.
const PAUSA_BLOCOS: usize = 25;
/// Ruído de fundo que toda sala tem, e o RNNoise trata silêncio digital à parte.
const PISO_DB: f32 = -78.0;
/// Depois do aquecimento do gate, pra medir a fala e não o aquecimento.
const SOBRA: f32 = 3.0;
const MANUAL: Sensitivity = Sensitivity::Manual(MANUAL_DEFAULT_DB);

fn amp(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

fn block_db(block: &[f32]) -> f32 {
    let sum: f32 = block.iter().map(|s| s * s).sum();
    10.0 * (sum / block.len() as f32).max(1e-12).log10()
}

/// Ruído previsível entre rodadas.
struct Dado(u32);

impl Dado {
    /// De -1 a 1.
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as f32 / u32::MAX as f32 * 2.0 - 1.0
    }

    /// Ruído branco com o RMS pedido.
    fn ruido(&mut self, secs: f32, db: f32) -> Vec<f32> {
        let rms = amp(db) * 3f32.sqrt();
        (0..(secs * RATE as f32) as usize)
            .map(|_| self.next() * rms)
            .collect()
    }

    /// Tecla descendo e subindo, seis por segundo em média. `decay_ms` longo é mecânico.
    fn cliques(&mut self, secs: f32, pico_db: f32, decay_ms: f32) -> Vec<f32> {
        let mut pcm = self.ruido(secs, -72.0);
        let (decay, ms) = (decay_ms * 48.0, RATE as f32 / 1000.0);
        let mut at = 300.0;
        while at < (secs - 0.5) * 1000.0 {
            for (extra, pico) in [(0.0, 1.0), (80.0 + self.next().abs() * 40.0, 0.5)] {
                let start = ((at + extra) * ms) as usize;
                for (i, s) in pcm[start..].iter_mut().take(decay as usize * 7).enumerate() {
                    let envelope = (-(i as f32) / decay).exp();
                    *s += self.next() * envelope * pico * amp(pico_db);
                }
            }
            at += 60.0 + self.next().abs() * 2000.0 / 6.0;
        }
        pcm
    }
}

/// As vozes em sequência, com 1 s entre elas, em [`FALA_DB`].
fn voz() -> Vec<f32> {
    voz_de(&VOZES)
}

fn voz_de(nomes: &[&str]) -> Vec<f32> {
    let mut pcm = vec![];
    for nome in nomes {
        let bytes = fs::read(format!("{VOZ_DIR}/{nome}.wav")).expect("wav de voz");
        let base: Vec<f32> = bytes[44..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)
            .take(24_000 * 14)
            .collect();
        // Arquivos em 24 kHz.
        let dobro: Vec<f32> = base
            .windows(2)
            .flat_map(|w| [w[0], (w[0] + w[1]) / 2.0])
            .collect();
        let blocos: Vec<f32> = dobro
            .as_chunks::<FRAME>()
            .0
            .iter()
            .map(|b| block_db(b))
            .collect();
        let topo = blocos.iter().copied().fold(-200.0, f32::max);
        let ativos: Vec<f32> = blocos.into_iter().filter(|d| *d > topo - 30.0).collect();
        let medio = ativos.iter().map(|d| 10f32.powf(d / 10.0)).sum::<f32>() / ativos.len() as f32;
        let ganho = amp(FALA_DB - 10.0 * medio.log10());
        pcm.extend(vec![0.0; RATE as usize]);
        pcm.extend(dobro.iter().map(|s| s * ganho));
    }
    pcm.extend(vec![0.0; RATE as usize]);
    pcm
}

fn soma(a: &[f32], ganho_a: f32, b: &[f32]) -> Vec<f32> {
    a.iter().zip(b).map(|(a, b)| a * ganho_a + b).collect()
}

fn write_wav(path: &str, pcm: &[f32]) {
    let bytes = pcm.len() as u32 * 2;
    let mut wav = Vec::with_capacity(44 + bytes as usize);
    wav.extend(b"RIFF");
    wav.extend((36 + bytes).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(RATE.to_le_bytes());
    wav.extend((RATE * 2).to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend(bytes.to_le_bytes());
    for s in pcm {
        wav.extend(((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    fs::write(path, wav).expect("wav");
}

/// `gabarito` é a fala limpa, se tiver: diz onde cada frase começa e termina.
struct Sinal {
    nome: &'static str,
    pcm: Vec<f32>,
    gabarito: Option<Vec<f32>>,
}

/// Toca o sinal e sobe o motor com a sala já soando, como numa call de verdade.
fn escuta(sinal: &Sinal, prefs: AudioPrefs) -> Vec<mic::Traced> {
    let raiz = std::env::var("BANCADA_RAIZ").expect("rode por src/audio/bancada.sh");
    let path = format!("{raiz}/sinal.wav");
    write_wav(&path, &sinal.pcm);
    let _near = Killed(
        Command::new("paplay")
            .args(["--device=bancada_sala", &path])
            .spawn()
            .expect("paplay"),
    );
    let inicio = Instant::now();
    thread::sleep(Duration::from_millis(500));
    mic::TRACE.lock().unwrap().clear();
    let (engine, mut mic) = Engine::start(prefs).expect("start");
    engine.set_mic_muted(false);
    // Para antes do fim: o som cortando seco engana o RNNoise e não existe na sala.
    let fim = Duration::from_secs_f32(sinal.pcm.len() as f32 / RATE as f32 - 0.5);
    drain(&mut mic, fim.saturating_sub(inicio.elapsed()), None);
    drop(engine);
    std::mem::take(&mut *mic::TRACE.lock().unwrap())
}

/// Envelope em janelas de 5 ms.
fn envelope(pcm: impl Iterator<Item = f32>) -> Vec<f32> {
    pcm.map(f32::abs)
        .collect::<Vec<_>>()
        .as_chunks::<240>()
        .0
        .iter()
        .map(|c| c.iter().sum())
        .collect()
}

/// Em quantas amostras o sinal que entrou no gate está depois do `gabarito`. Compara os
/// envelopes, que resistem ao AGC. O motor sobe 500 ms depois do som: dá negativo.
fn atraso(gabarito: &[f32], trace: &[mic::Traced]) -> isize {
    let a = envelope(gabarito.iter().copied());
    let b = envelope(
        trace
            .iter()
            .flat_map(|t| t.entered)
            .map(|s| s as f32 / 32768.0),
    );
    let casa = |lag: isize| -> f32 {
        a.iter()
            .enumerate()
            .filter_map(|(i, x)| Some(x * b.get(usize::try_from(i as isize + lag).ok()?)?))
            .sum()
    };
    (-200..100)
        .max_by(|x, y| casa(*x).total_cmp(&casa(*y)))
        .unwrap()
        * 240
}

#[derive(Default)]
struct Cortes {
    passou: f32,
    inicio: Vec<usize>,
    fim: Vec<usize>,
}

/// Blocos do gabarito com fala saindo com ganho de pelo menos metade, e quanto cada frase
/// perdeu nas pontas, em ms.
fn cortes(gabarito: &[f32], trace: &[mic::Traced], atraso: isize) -> Cortes {
    let fala: Vec<bool> = gabarito
        .as_chunks::<FRAME>()
        .0
        .iter()
        .map(|b| block_db(b) >= COM_FALA_DB)
        .collect();
    let desvio = (atraso + super::gate::LOOKAHEAD as isize) / FRAME as isize;
    let saiu = |i: usize| {
        usize::try_from(i as isize + desvio)
            .ok()
            .and_then(|k| trace.get(k))
            .is_some_and(|t| t.gain >= 0.5)
    };
    let com_fala: Vec<usize> = (0..fala.len()).filter(|i| fala[*i]).collect();
    let passou = com_fala.iter().filter(|i| saiu(**i)).count();
    let mut frases: Vec<(usize, usize)> = vec![];
    for &i in &com_fala {
        match frases.last_mut() {
            Some((_, fim)) if i - *fim <= PAUSA_BLOCOS => *fim = i,
            _ => frases.push((i, i)),
        }
    }
    let mut medido = Cortes {
        passou: passou as f32 * 100.0 / com_fala.len().max(1) as f32,
        ..Default::default()
    };
    for (a, b) in frases.into_iter().filter(|(a, b)| b - a >= 3) {
        let dentro: Vec<usize> = (a..=b).filter(|i| saiu(*i)).collect();
        let (primeiro, ultimo) = match (dentro.first(), dentro.last()) {
            (Some(p), Some(u)) => (*p, *u),
            _ => (b + 1, b + 1),
        };
        medido.inicio.push((primeiro - a) * 10);
        medido.fim.push((b + 1).saturating_sub(ultimo + 1) * 10);
    }
    medido
}

fn resumo(ms: &mut [usize]) -> String {
    if ms.is_empty() {
        return "-".into();
    }
    ms.sort_unstable();
    let media = ms.iter().sum::<usize>() / ms.len();
    let p90 = ms[ms.len() * 9 / 10];
    format!("{media}/{p90}/{}", ms[ms.len() - 1])
}

/// Quanto o gate atrasa na cadeia real: acha na entrada o bloco que saiu com ganho cheio.
fn atraso_gate_ms(trace: &[mic::Traced]) -> Option<f32> {
    let entrou: Vec<i16> = trace.iter().flat_map(|t| t.entered).collect();
    let k = trace
        .windows(2)
        .position(|w| w[0].gain == 1.0 && w[1].gain == 1.0 && block_db_i16(&w[1].left) > -40.0)?
        + 1;
    let at = entrou.windows(FRAME).position(|w| w == trace[k].left)?;
    Some((k * FRAME - at) as f32 / 48.0)
}

fn block_db_i16(block: &[i16]) -> f32 {
    let pcm: Vec<f32> = block.iter().map(|s| *s as f32 / 32768.0).collect();
    block_db(&pcm)
}

/// Uma linha da tabela. Devolve quantas vezes abriu e a porcentagem de fala que passou.
fn mede(sinal: &Sinal, noise: NoiseLevel, sensitivity: Sensitivity) -> (usize, f32) {
    let trace = escuta(
        sinal,
        AudioPrefs {
            sensitivity,
            ..prefs(noise)
        },
    );
    let minutos = trace.len() as f32 / 6000.0;
    let aberturas = trace
        .windows(2)
        .filter(|w| !w[0].passing && w[1].passing)
        .count();
    let aberto = trace.iter().filter(|t| t.passing).count() as f32 * 100.0 / trace.len() as f32;
    let mut medido = Cortes::default();
    if let Some(gabarito) = &sinal.gabarito {
        medido = cortes(gabarito, &trace, atraso(gabarito, &trace));
    }
    println!(
        "GATE | {:<26} | {noise:?} {sensitivity:?} | fala {:5.1}% | início {} | fim {} | \
         aberturas {aberturas} ({:.1}/min) | aberto {aberto:.0}% | atraso {:?} ms",
        sinal.nome,
        medido.passou,
        resumo(&mut medido.inicio),
        resumo(&mut medido.fim),
        aberturas as f32 / minutos,
        atraso_gate_ms(&trace),
    );
    (aberturas, medido.passou)
}

#[test]
#[ignore = "precisa do PipeWire próprio: src/audio/bancada.sh"]
fn bancada_gate() {
    let _rig = Rig::new();
    let mut dado = Dado(0x1234_5678);
    let silencio = vec![0.0; RATE as usize * SOBRA as usize];
    let fala: Vec<f32> = silencio.iter().copied().chain(voz()).collect();
    let segundos = fala.len() as f32 / RATE as f32;
    let piso = dado.ruido(segundos, PISO_DB);

    let wav_com_sobra = |nome: &str| -> Vec<f32> {
        silencio
            .iter()
            .copied()
            .chain(wav(nome).iter().map(|s| *s as f32 / 32768.0))
            .collect()
    };
    let (sintetica, tom) = (wav_com_sobra("fala.wav"), wav_com_sobra("perto.wav"));
    // Perto até a metade, depois a mesma voz 30 dB mais longe.
    let meio = fala.len() / 2;
    let distante: Vec<f32> = fala[RATE as usize..]
        .iter()
        .enumerate()
        .map(|(i, s)| if i < meio { *s } else { *s * amp(-30.0) })
        .collect();
    let liga: Vec<f32> = dado
        .ruido(8.0, PISO_DB)
        .into_iter()
        .chain(dado.ruido(20.0, -40.0))
        .collect();

    let vozes = [
        ("voz normal (-24)", 0.0, PISO_DB),
        ("voz baixa + ruído (-36/-52)", -12.0, -52.0),
        ("voz + ruído forte (-30/-40)", -6.0, -40.0),
    ];
    let mut sinais: Vec<Sinal> = vozes
        .into_iter()
        .map(|(nome, ganho, ruido_db)| Sinal {
            nome,
            pcm: soma(&fala, amp(ganho), &dado.ruido(segundos, ruido_db)),
            gabarito: Some(fala.clone()),
        })
        .collect();
    sinais.extend([
        Sinal {
            nome: "voz perto, depois longe",
            pcm: soma(&distante, 1.0, &piso),
            gabarito: None,
        },
        Sinal {
            nome: "fala.wav (sintética)",
            pcm: sintetica.clone(),
            gabarito: Some(sintetica),
        },
        Sinal {
            nome: "perto.wav (tom)",
            pcm: tom.clone(),
            gabarito: Some(tom),
        },
    ]);
    for (nome, pcm) in [
        ("ruído branco -60", dado.ruido(40.0, -60.0)),
        ("ruído branco -50", dado.ruido(40.0, -50.0)),
        ("ruído branco -40", dado.ruido(40.0, -40.0)),
        ("ruído liga do nada (-40)", liga),
        ("clique -30", dado.cliques(40.0, -30.0, 2.0)),
        ("clique -20", dado.cliques(40.0, -20.0, 2.0)),
        ("clique -10", dado.cliques(40.0, -10.0, 2.0)),
        ("clique mecânico -12", dado.cliques(40.0, -12.0, 6.0)),
    ] {
        sinais.push(Sinal {
            nome,
            pcm,
            gabarito: None,
        });
    }

    // Rodada completa leva 35 min: `BANCADA_SO=clique` mede só o que tem esse nome.
    let so = std::env::var("BANCADA_SO").unwrap_or_default();
    sinais.retain(|s| s.nome.contains(&so));
    let mut falhou = vec![];
    for sinal in &sinais {
        let (aberturas, passou) = mede(sinal, NoiseLevel::Rnnoise, Sensitivity::Auto);
        mede(sinal, NoiseLevel::Rnnoise, MANUAL);
        let so_ruido = sinal.nome.contains("ruído branco") || sinal.nome.contains("clique");
        if so_ruido && aberturas > 0 {
            falhou.push(sinal.nome);
        }
        if sinal.nome.starts_with("voz normal") && passou < 95.0 {
            falhou.push(sinal.nome);
        }
    }
    // Os outros níveis mudam o que o gate vê: sem RNNoise o ruído chega inteiro nele.
    for noise in [NoiseLevel::Off, NoiseLevel::Apm] {
        for sinal in sinais.iter().filter(|s| {
            s.nome.starts_with("voz normal")
                || s.nome == "ruído branco -50"
                || s.nome == "clique -20"
        }) {
            mede(sinal, noise, Sensitivity::Auto);
            mede(sinal, noise, MANUAL);
        }
    }
    assert!(falhou.is_empty(), "{falhou:?}");
}

/// Eco de voz de verdade: quando o AEC ainda não convergiu, é voz chegando no mic.
#[test]
#[ignore = "precisa do PipeWire próprio: src/audio/bancada.sh"]
fn bancada_gate_eco() {
    let _rig = Rig::new();
    let pcm: Vec<i16> = voz().iter().map(|s| (s * 32767.0) as i16).collect();
    for sensitivity in [Sensitivity::Auto, MANUAL] {
        mic::TRACE.lock().unwrap().clear();
        let (engine, mut mic) = Engine::start(AudioPrefs {
            sensitivity,
            ..prefs(NoiseLevel::Rnnoise)
        })
        .expect("start");
        engine.set_mic_muted(false);
        let raw = Capture::start("bancada_mic");
        let sink = engine.add_voice("far".into(), "ana".into());
        let _far = Far::play(sink, pcm.clone());
        drain(&mut mic, Duration::from_secs(60), None);
        drop(engine);
        let trace = std::mem::take(&mut *mic::TRACE.lock().unwrap());
        let abriu: Vec<usize> = trace
            .windows(2)
            .enumerate()
            .filter(|(_, w)| !w[0].passing && w[1].passing)
            .map(|(i, _)| i / 100)
            .collect();
        let aberto = trace.iter().filter(|t| t.passing).count() as f32 * 100.0 / trace.len() as f32;
        println!(
            "GATE | eco de voz | {sensitivity:?} | mic_rms={:.4} | abriu nos segundos {abriu:?} | \
             aberto {aberto:.1}%",
            raw.rms(),
        );
    }
}

// --- Ganho de entrada --------------------------------------------------------

/// Nível médio dos blocos com fala no gabarito, como entraram no gate, em dBFS.
fn nivel_fala(gabarito: &[f32], trace: &[mic::Traced], atraso: isize) -> f32 {
    let desvio = atraso / FRAME as isize;
    let potencias: Vec<f32> = gabarito
        .as_chunks::<FRAME>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, b)| block_db(*b) >= COM_FALA_DB)
        .filter_map(|(i, _)| trace.get(usize::try_from(i as isize + desvio).ok()?))
        .map(|t| 10f32.powf(block_db_i16(&t.entered) / 10.0))
        .collect();
    10.0 * (potencias.iter().sum::<f32>() / potencias.len().max(1) as f32).log10()
}

/// A fala direto na cadeia, sem servidor de áudio. Sai igual bit a bit entre rodadas: é
/// assim que o automático se compara antes e depois de mexer na cadeia.
fn sem_servidor(pcm: &[f32], prefs: &AudioPrefs) -> (f32, u64) {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut chain =
        mic::MicChain::new(prefs.noise, prefs.sensitivity, prefs.mic_gain, Meter::new());
    chain.muted = false;
    let (mut soma, mut n, mut hash) = (0f64, 0usize, DefaultHasher::new());
    for bloco in pcm.as_chunks::<FRAME>().0 {
        chain.reverse(&mut [0; FRAME]);
        let mut b = bloco.map(|s| (s * 32767.0) as i16);
        let saiu = chain.process(&mut b).expect("sem mudo");
        saiu.hash(&mut hash);
        soma += saiu
            .iter()
            .map(|s| (*s as f64 / 32768.0).powi(2))
            .sum::<f64>();
        n += FRAME;
    }
    mic::TRACE.lock().unwrap().clear();
    ((10.0 * (soma / n as f64).log10()) as f32, hash.finish())
}

/// Ganho de entrada: a razão entre os ganhos manuais, o automático igual ao de antes e o
/// limitador abrindo com voz e fechado no ruído nos extremos.
#[test]
#[ignore = "precisa do PipeWire próprio: src/audio/bancada.sh"]
fn bancada_ganho() {
    let _rig = Rig::new();
    let mut dado = Dado(0x1234_5678);
    let silencio = vec![0.0; RATE as usize * SOBRA as usize];
    let limpa: Vec<f32> = silencio
        .iter()
        .copied()
        .chain(voz_de(&["Portuguese_stable"]))
        .collect();
    let segundos = limpa.len() as f32 / RATE as f32;
    // A fala tem pico 8 dB acima do nível: a -10 ainda não corta na entrada.
    let mut falando = |nome, db: f32| Sinal {
        nome,
        pcm: soma(&limpa, amp(db - FALA_DB), &dado.ruido(segundos, PISO_DB)),
        gabarito: Some(limpa.clone()),
    };
    let fala = falando("fala -24", FALA_DB);
    let alta = falando("fala alta -10", -10.0);
    let baixa = falando("fala baixa -44", -44.0);
    let ruido = Sinal {
        nome: "ruído branco -60",
        pcm: dado.ruido(20.0, -60.0),
        gabarito: None,
    };
    let com = |gain, sensitivity| AudioPrefs {
        sensitivity,
        mic_gain: gain,
        ..prefs(NoiseLevel::Rnnoise)
    };
    let (auto, man) = (Sensitivity::Auto, MANUAL);
    let m = MicGain::Manual;
    let rodadas: Vec<(&Sinal, AudioPrefs)> = vec![
        (&fala, com(MicGain::Auto, auto)),
        (&fala, com(MicGain::Auto, man)),
        (&ruido, com(MicGain::Auto, auto)),
        (&ruido, com(MicGain::Auto, man)),
        (&fala, com(m(0.0), auto)),
        (&fala, com(m(6.0), auto)),
        (&fala, com(m(-6.0), auto)),
        (&baixa, com(m(20.0), auto)),
        (&baixa, com(m(20.0), man)),
        (&fala, com(m(20.0), auto)),
        (&fala, com(m(20.0), man)),
        (&ruido, com(m(20.0), auto)),
        (&ruido, com(m(20.0), man)),
        (&alta, com(m(-20.0), auto)),
        (&alta, com(m(-20.0), man)),
        (&fala, com(m(-20.0), auto)),
        (&fala, com(m(-20.0), man)),
        (&ruido, com(m(-20.0), auto)),
        (&ruido, com(m(-20.0), man)),
    ];
    // Rodada completa leva 5 min: `BANCADA_SO=topologia` fica só no começo.
    let so = std::env::var("BANCADA_SO").unwrap_or_default();
    let rodadas: Vec<_> = rodadas
        .into_iter()
        .filter(|(s, _)| s.nome.contains(&so))
        .collect();

    // O motor grava do mic falso, e a fala toca na sala que vira esse mic.
    let _toca = play_near("fala.wav");
    let (engine, mut mic) = Engine::start(com(m(6.0), auto)).expect("start");
    engine.set_mic_muted(false);
    let mut saiu = Energy::default();
    drain(&mut mic, Duration::from_secs(2), Some(&mut saiu));
    let links = Command::new("pw-link").arg("-l").output().expect("pw-link");
    println!(
        "GANHO | topologia | {} | saída rms {:.4} | {}\n{}",
        streams(),
        saiu.rms(),
        level("bancada_mic"),
        String::from_utf8_lossy(&links.stdout)
    );
    drop((engine, _toca));

    for p in [com(MicGain::Auto, auto), com(MicGain::Auto, man)] {
        let (nivel, hash) = sem_servidor(&fala.pcm, &p);
        println!(
            "GANHO | sem servidor | {:?} {:?} | saída {nivel:6.2} dBFS | hash {hash:016x}",
            p.mic_gain, p.sensitivity
        );
    }
    for (sinal, p) in rodadas {
        // O que cortaria seco sem o limite suave, direto do sinal que entra.
        let ganho = match p.mic_gain {
            MicGain::Manual(db) => amp(db),
            MicGain::Auto => 1.0,
        };
        let seco = sinal
            .pcm
            .iter()
            .filter(|s| (*s * ganho).abs() >= 1.0)
            .count();
        let nome = format!("{:?} {:?}", p.mic_gain, p.sensitivity);
        let trace = escuta(sinal, p);
        let aberturas = trace
            .windows(2)
            .filter(|w| !w[0].passing && w[1].passing)
            .count();
        let saiu: Vec<i16> = trace.iter().flat_map(|t| t.left).collect();
        let pico = saiu.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        let cortadas = saiu.iter().filter(|s| s.unsigned_abs() >= 32767).count();
        let (nivel, passou) = match &sinal.gabarito {
            Some(g) => {
                let a = atraso(g, &trace);
                (nivel_fala(g, &trace, a), cortes(g, &trace, a).passou)
            }
            None => (block_db_i16(&saiu), 0.0),
        };
        println!(
            "GANHO | {:<16} | {nome:<28} | nível {nivel:7.2} dBFS | fala {passou:5.1}% | \
             aberturas {aberturas} | pico {pico} | cortadas {cortadas} (sem limite {seco})",
            sinal.nome,
        );
    }
}

/// Energia (soma dos quadrados) de cada bloco de 10 ms que chega numa fonte, com a hora.
type Blocos = Arc<Mutex<Vec<(Instant, f64)>>>;

fn grava(source: &str) -> (Killed, Blocos) {
    let mut child = Command::new("parec")
        .args(["-d", source, "--format=s16le", "--rate=48000"])
        .args(["--channels=1", "--raw", "--latency-msec=10"])
        .stdout(Stdio::piped())
        .spawn()
        .expect("parec");
    let mut stdout = child.stdout.take().unwrap();
    let blocos = Blocos::default();
    let saida = blocos.clone();
    thread::spawn(move || {
        let mut bytes = [0u8; FRAME * 2];
        while stdout.read_exact(&mut bytes).is_ok() {
            let soma = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&b| f64::from(i16::from_le_bytes(b)).powi(2))
                .sum();
            saida.lock().unwrap().push((Instant::now(), soma));
        }
    });
    (Killed(child), blocos)
}

/// Depois de `t0`: quando o nível passou de -40 dBFS, o maior RMS de bloco e a energia toda.
fn depois(blocos: &Blocos, t0: Instant) -> (Option<Instant>, f64, f64) {
    let rms = |soma: f64| (soma / FRAME as f64).sqrt() / 32768.0;
    let blocos = blocos.lock().unwrap();
    let novos = blocos.iter().filter(|(t, _)| *t >= t0);
    let inicio = novos.clone().find(|(_, s)| rms(*s) > 0.01).map(|(t, _)| *t);
    let pico = novos.clone().map(|(_, s)| rms(*s)).fold(0.0, f64::max);
    (inicio, pico, novos.map(|(_, s)| s).sum())
}

/// PCM cru de uma fonte, enquanto o [`Killed`] viver.
fn grava_pcm(source: &str) -> (Killed, Arc<Mutex<Vec<i16>>>) {
    let mut child = Command::new("parec")
        .args(["-d", source, "--format=s16le", "--rate=48000"])
        .args(["--channels=1", "--raw", "--latency-msec=10"])
        .stdout(Stdio::piped())
        .spawn()
        .expect("parec");
    let mut stdout = child.stdout.take().unwrap();
    let pcm = Arc::new(Mutex::new(Vec::new()));
    let saida = pcm.clone();
    thread::spawn(move || {
        let mut bytes = [0u8; FRAME * 2];
        while stdout.read_exact(&mut bytes).is_ok() {
            let block = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&b| i16::from_le_bytes(b));
            saida.lock().unwrap().extend(block);
        }
    });
    (Killed(child), pcm)
}

/// Qual de 150, 300 e 600 Hz domina, e quantos dB acima das outras duas.
fn tom_dominante(pcm: &[i16]) -> (f64, f64) {
    let energia = [150.0, 300.0, 600.0].map(|hz| (hz, goertzel(pcm, hz)));
    let (hz, top) = energia
        .iter()
        .copied()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap();
    let resto = energia
        .iter()
        .filter(|(h, _)| *h != hz)
        .map(|(_, e)| *e)
        .fold(0.0, f64::max);
    (hz, db(top, resto))
}

/// Modificador de voz: um tom de 300 Hz no mic falso chega na sala a 600 Hz com +12, a
/// 150 Hz com -12 e de volta a 300 Hz desligado. E o "Ouvir minha voz" devolve no fone o
/// mesmo tom modificado.
#[test]
#[ignore = "precisa do PipeWire próprio: src/audio/bancada.sh"]
fn bancada_modificador() {
    let raiz = std::env::var("BANCADA_RAIZ").expect("rode por src/audio/bancada.sh");
    let mut rig = Rig::new();
    // Sem o caminho fone -> sala: o mic ouve só o tom, nunca o próprio retorno.
    let loopback = rig.0[2].clone();
    rig.unload(&loopback);
    let tom = format!("{raiz}/tom300.wav");
    // 1 s de 300 Hz a -20 dBFS de pico.
    let pcm: Vec<f32> = (0..RATE as usize)
        .map(|i| 0.1 * (std::f32::consts::TAU * 300.0 * i as f32 / RATE as f32).sin())
        .collect();
    write_wav(&tom, &pcm);
    let mut p = prefs(NoiseLevel::Off);
    (p.sensitivity, p.mic_gain) = (Sensitivity::Manual(MANUAL_MIN_DB), MicGain::Manual(0.0));
    let tom_de = |pitch| VoiceFx {
        pitch,
        ..VoiceFx::default()
    };
    p.voice_fx = Some(tom_de(12));
    let (engine, mut mic) = Engine::start(p).expect("start");
    // Abre o mic e liga o retorno, como o motor de teste da aba.
    engine.set_monitor(true);
    let (_f, no_fone) = grava_pcm("bancada_fone.monitor");
    thread::sleep(Duration::from_millis(500));
    let mut rodada = |nome: &str| {
        no_fone.lock().unwrap().clear();
        while mic.try_recv().is_ok() {}
        let _toca = Killed(
            Command::new("paplay")
                .args(["--device=bancada_sala", &tom])
                .spawn()
                .expect("paplay"),
        );
        let mut sala = vec![];
        // O tom de 1 s, mais o meio segundo do retorno e folga.
        let fim = Instant::now() + Duration::from_millis(2000);
        while Instant::now() < fim {
            match mic.try_recv() {
                Ok(block) => sala.extend(block),
                Err(_) => thread::sleep(Duration::from_millis(1)),
            }
        }
        let fone = no_fone.lock().unwrap().clone();
        let (na_sala, folga_sala) = tom_dominante(&sala);
        let (no_retorno, folga_fone) = tom_dominante(&fone);
        println!(
            "BANCADA modificador {nome}: sala {na_sala} Hz ({folga_sala:+.1} dB sobre os \
             outros), fone {no_retorno} Hz ({folga_fone:+.1} dB), sala rms {:.4}",
            (sala.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / sala.len().max(1) as f64)
                .sqrt()
                / 32768.0
        );
        assert!(folga_sala > 20.0 && folga_fone > 20.0, "{nome}");
        (na_sala, no_retorno)
    };
    assert_eq!(rodada("+12"), (600.0, 600.0));
    engine.set_voice_fx(Some(tom_de(-12)));
    assert_eq!(rodada("-12"), (150.0, 150.0));
    engine.set_voice_fx(None);
    assert_eq!(rodada("desligado"), (300.0, 300.0));
}

/// "Ouvir minha voz": o mic volta no fone uns 500 ms depois, no nível em que entrou, e só
/// com o retorno ligado. E a confirmação do mic e do fone toca surda, onde o som de entrada
/// some.
#[test]
#[ignore = "precisa do PipeWire próprio: src/audio/bancada.sh"]
fn bancada_retorno() {
    let raiz = std::env::var("BANCADA_RAIZ").expect("rode por src/audio/bancada.sh");
    let mut rig = Rig::new();
    // Sem o caminho fone -> sala: o mic ouve só o tom, nunca o próprio retorno.
    let loopback = rig.0[2].clone();
    rig.unload(&loopback);
    let tom = format!("{raiz}/tom.wav");
    // 300 ms de 1 kHz a -20 dBFS de pico.
    let pcm: Vec<f32> = (0..RATE as usize * 3 / 10)
        .map(|i| 0.1 * (std::f32::consts::TAU * 1000.0 * i as f32 / RATE as f32).sin())
        .collect();
    write_wav(&tom, &pcm);
    let mut p = prefs(NoiseLevel::Off);
    (p.sensitivity, p.mic_gain) = (Sensitivity::Manual(MANUAL_MIN_DB), MicGain::Manual(0.0));
    let (engine, _mic) = Engine::start(p).expect("start");
    let (_m, no_mic) = grava("bancada_mic");
    let (_f, no_fone) = grava("bancada_fone.monitor");
    thread::sleep(Duration::from_millis(500));
    let toca = || {
        let t0 = Instant::now();
        let ok = Command::new("paplay")
            .args(["--device=bancada_sala", &tom])
            .status()
            .expect("paplay");
        assert!(ok.success());
        thread::sleep(Duration::from_millis(1200));
        (depois(&no_mic, t0), depois(&no_fone, t0))
    };

    let (mic, fone) = toca();
    println!(
        "BANCADA retorno desligado: mic pico {:.4}, fone pico {:.5}",
        mic.1, fone.1
    );
    assert!(mic.0.is_some(), "o tom não chegou no mic");
    assert!(fone.1 < 0.001, "sem retorno, nada no fone");

    engine.set_monitor(true);
    thread::sleep(Duration::from_millis(300));
    let (mic, fone) = toca();
    let links = Command::new("pw-link").arg("-l").output().expect("pw-link");
    let links = String::from_utf8_lossy(&links.stdout).into_owned();
    let teste = fone.0.expect("o retorno não chegou no fone") - mic.0.expect("mic");
    let nivel = 20.0 * (fone.1 / mic.1).log10();
    println!(
        "BANCADA retorno ligado: atraso {teste:?}, mic pico {:.4}, fone pico {:.4} \
         ({nivel:+.2} dB)\n{links}",
        mic.1, fone.1
    );
    assert!(
        (Duration::from_millis(450)..Duration::from_millis(800)).contains(&teste),
        "{teste:?}"
    );
    assert!(nivel.abs() < 2.0, "{nivel:.2} dB");

    engine.set_monitor(false);
    thread::sleep(Duration::from_millis(800));
    let (_, fone) = toca();
    println!("BANCADA retorno desligado de novo: fone pico {:.5}", fone.1);
    assert!(fone.1 < 0.001, "desligar tira o retorno");

    // Na call: mic aberto pela call, e o que vai pra sala volta sem o meio segundo.
    engine.set_mic_muted(false);
    engine.set_call_monitor(true);
    thread::sleep(Duration::from_millis(300));
    let (mic, fone) = toca();
    let atraso = fone.0.expect("o retorno da call não chegou no fone") - mic.0.expect("mic");
    let nivel = 20.0 * (fone.1 / mic.1).log10();
    println!(
        "BANCADA retorno da call: atraso {atraso:?}, mic pico {:.4}, fone pico {:.4} \
         ({nivel:+.2} dB)",
        mic.1, fone.1
    );
    // O motor sozinho já leva ~125 ms aqui; o da call não soma os 500 do teste.
    let ganho = teste - atraso;
    assert!(
        (Duration::from_millis(450)..Duration::from_millis(550)).contains(&ganho),
        "{ganho:?} mais cedo que o do teste"
    );
    assert!(nivel.abs() < 2.0, "{nivel:.2} dB");
    engine.set_call_monitor(false);
    thread::sleep(Duration::from_millis(300));
    let (_, fone) = toca();
    println!("BANCADA retorno da call desligado: fone pico {:.5}", fone.1);
    assert!(fone.1 < 0.001, "desligar tira o retorno da call");
    engine.set_mic_muted(true);

    // Surdo: o som de entrada some, a confirmação toca inteira.
    let esperada: f64 = Effect::Off
        .pcm()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&b| (f64::from(i16::from_le_bytes(b)) * 0.6).powi(2))
        .sum();
    engine.set_deafened(true);
    let t0 = Instant::now();
    engine.play(Effect::Join);
    thread::sleep(Duration::from_millis(1500));
    let (_, pico_entrada, _) = depois(&no_fone, t0);
    let t0 = Instant::now();
    engine.play(Effect::Off);
    thread::sleep(Duration::from_millis(600));
    let (_, pico, energia) = depois(&no_fone, t0);
    let razao = 10.0 * (energia / esperada).log10();
    println!(
        "BANCADA surdo: entrada pico {pico_entrada:.5}; confirmação pico {pico:.4}, \
         {razao:+.2} dB da energia do som"
    );
    assert!(pico_entrada < 0.001, "surdo não ouve a entrada");
    assert!(razao.abs() < 1.0, "{razao:.2} dB");
}

/// Próxima linha do Chrome que começa com `prefixo`; as outras só vão pro relatório.
async fn web_diz(
    linhas: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
    prefixo: &str,
) -> String {
    loop {
        let linha = tokio::time::timeout(Duration::from_secs(90), linhas.recv())
            .await
            .unwrap_or_else(|_| panic!("o Chrome não disse {prefixo}"))
            .unwrap_or_else(|| panic!("o Chrome saiu antes de dizer {prefixo}"));
        if linha.starts_with(prefixo) {
            return linha;
        }
    }
}

/// Próximo evento da call que passa em `f`.
async fn evento(
    events: &mut tokio::sync::mpsc::UnboundedReceiver<crate::call::Event>,
    f: impl Fn(&crate::call::Event) -> bool,
) -> crate::call::Event {
    loop {
        let e = tokio::time::timeout(Duration::from_secs(30), events.recv())
            .await
            .expect("evento da call")
            .expect("a call acabou");
        if f(&e) {
            return e;
        }
    }
}

/// Só o nó de saída do cpal toca no fone falso: nada do Chrome, que fica mudo.
fn so_o_cpal_no_fone(links: &str) -> bool {
    let mut dono = "";
    let mut cpal = false;
    for linha in links.lines() {
        if !linha.starts_with(' ') {
            dono = linha;
        } else if linha.contains("bancada_fone:playback") {
            if !dono.starts_with("cpal-pulseaudio-") {
                return false;
            }
            cpal = true;
        }
    }
    cpal
}

/// Soundboard nos dois sentidos, com o site local e o Chrome na sala de teste: o app sobe um
/// som pela API, o Chrome corta e toca, o som sai no fone falso e o "Parar" do Chrome corta;
/// depois o Chrome vê o aviso do som que o app toca e ele sumir no "Parar" do app; no fim o
/// app apaga o som. Uso, com o `npm run dev` do site:
/// `CONCORD_URL=... CONCORD_USER=... CONCORD_PASS=... CONCORD_ROOM=... CONCORD_BANCADA=...
/// src/audio/bancada.sh bancada_soundboard`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "precisa do PipeWire próprio e do site local: src/audio/bancada.sh"]
async fn bancada_soundboard() {
    use crate::api::{Client, Secret};
    use crate::call::{Call, Event};
    use std::io::{BufRead, BufReader, Write};

    let raiz = std::env::var("BANCADA_RAIZ").expect("rode por src/audio/bancada.sh");
    let var = |n: &str| std::env::var(n).unwrap_or_else(|_| panic!("faltou {n}"));
    let out = std::env::var("OUT").unwrap_or_else(|_| raiz.clone());
    let base = var("CONCORD_URL");
    let cookie = Client::new(&base, None)
        .login(&var("CONCORD_USER"), &Secret(var("CONCORD_PASS")))
        .await
        .expect("login");
    let client = Client::new(&base, Some(cookie));

    // Sobra de uma volta que caiu no meio.
    for velho in client.sounds().await.unwrap() {
        if velho.name == "bancada-tom" {
            client.delete_sound(velho.id).await.unwrap();
        }
    }
    // 6 s de lá (880 Hz) a -12 dBFS, subidos pelo app como pela aba Soundboard.
    let arquivo = format!("{raiz}/bancada-tom.ogg");
    let tom = "aevalsrc=0.25*sin(2*PI*880*t)|0.25*sin(2*PI*880*t):s=44100:d=6";
    let gerou = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            tom,
        ])
        .args(["-c:a", "libvorbis", "-q:a", "0", &arquivo])
        .status()
        .expect("ffmpeg");
    assert!(gerou.success());
    let subido = client
        .upload_sound("bancada-tom", fs::read(&arquivo).unwrap())
        .await
        .expect("subir");
    let lista = client.sounds().await.unwrap();
    assert!(
        lista
            .iter()
            .any(|s| s.id == subido.id && s.name == "bancada-tom")
    );
    println!(
        "SOUNDBOARD subiu pelo app: som {} no GET /api/sounds",
        subido.id
    );

    let mut rig = Rig::new();
    // Saída própria pro Chrome (`PULSE_SINK`): no fone falso, só o que o app toca.
    rig.load(
        "module-null-sink sink_name=bancada_web channels=2 rate=48000 \
         sink_properties=device.description=BancadaWeb",
    );
    let (engine, mic) = Engine::start(prefs(NoiseLevel::Off)).expect("start");
    // O mic falso do Chrome bipa, e a voz dele sairia no fone: fica em zero, a soundboard não.
    engine.set_person_volume(&var("CONCORD_USER"), 0);
    let (call, mut events) = Call::join(
        client.clone(),
        var("CONCORD_ROOM"),
        "bancada-som".into(),
        engine.clone(),
        mic,
        true,
    );
    evento(&mut events, |e| matches!(e, Event::Connected)).await;

    let mut web = Command::new("node")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/audio/soundboard.mjs"
        ))
        .env("OUT", &out)
        .env("SOM_ID", subido.id.to_string())
        .env("PULSE_SINK", "bancada_web")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("node");
    let mut ordem = web.stdin.take().unwrap();
    let saida = web.stdout.take().unwrap();
    let (tx, mut linhas) = tokio::sync::mpsc::unbounded_channel();
    thread::spawn(move || {
        for linha in BufReader::new(saida).lines().map_while(Result::ok) {
            println!("{linha}");
            let _ = tx.send(linha);
        }
    });
    let corte = web_diz(&mut linhas, "WEB CORTOU").await;
    assert!(corte.ends_with("200"), "{corte}");
    web_diz(&mut linhas, "WEB NA SALA").await;

    // Site -> app: o evento chega com o corte, o app baixa, decodifica e toca no fone.
    writeln!(ordem, "tocar").unwrap();
    let Event::Sound { by, sound } =
        evento(&mut events, |e| matches!(e, Event::Sound { .. })).await
    else {
        unreachable!()
    };
    assert_eq!(
        (sound.id, sound.trim_start, sound.trim_end),
        (subido.id, 0.5, Some(5.5))
    );
    let bytes = client.sound(&sound.url).await.expect("baixar");
    let pcm =
        crate::soundboard::decode(bytes, sound.trim_start, sound.trim_end).expect("decodificar");
    let segundos = pcm.len() as f64 / RATE as f64;
    let capture = Capture::start("bancada_fone.monitor");
    thread::sleep(Duration::from_millis(300));
    capture.reset();
    engine.sound(pcm.clone(), 1.0);
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let tocando = capture.rms();
    let links = Command::new("pw-link").arg("-l").output().expect("pw-link");
    let links = String::from_utf8_lossy(&links.stdout).into_owned();
    // O nome de quem tocou é o usuário da bancada: confere sem imprimir.
    let quem = by == var("CONCORD_USER");
    println!(
        "SOUNDBOARD site -> app: tocou {} (quem tocou confere: {quem}; {segundos:.2} s depois \
         do corte); fone rms {tocando:.4}\n{links}",
        sound.name
    );
    assert!(quem);
    assert!((4.95..5.05).contains(&segundos), "{segundos} s");
    assert!(tocando > 0.1, "fone rms {tocando}");
    assert!(so_o_cpal_no_fone(&links), "quem toca no fone:\n{links}");

    // "Parar" do Chrome: o som para no meio, antes dos 5 s dele.
    writeln!(ordem, "parar").unwrap();
    evento(&mut events, |e| matches!(e, Event::SoundStop)).await;
    engine.stop_sounds();
    tokio::time::sleep(Duration::from_millis(300)).await;
    capture.reset();
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let parado = capture.rms();
    println!("SOUNDBOARD parar do site: fone rms {parado:.5}");
    assert!(parado < 0.005, "fone rms {parado}");

    // App -> site: o Chrome vê o aviso e ele some no "Parar" do app.
    writeln!(ordem, "ouvir").unwrap();
    call.play_sound(&sound);
    engine.sound(pcm, 1.0);
    web_diz(&mut linhas, "WEB VIU").await;
    call.stop_sounds();
    engine.stop_sounds();
    let sumiu = web_diz(&mut linhas, "WEB AVISO SUMIU EM").await;
    let ms: u64 = sumiu.split_whitespace().nth(4).unwrap().parse().unwrap();
    println!("SOUNDBOARD app -> site: aviso no Chrome, e sumiu {ms} ms depois do parar do app");
    assert!(ms < 2000, "o aviso só sumiu pelo tempo dele: {ms} ms");
    web_diz(&mut linhas, "WEB OK").await;
    // Sem a entrada fechada, o node segue esperando ordem.
    drop(ordem);
    assert!(web.wait().unwrap().success());

    client.delete_sound(subido.id).await.expect("apagar");
    let lista = client.sounds().await.unwrap();
    assert!(!lista.iter().any(|s| s.id == subido.id));
    println!(
        "SOUNDBOARD apagou pelo app: som {} saiu do GET /api/sounds",
        subido.id
    );
    call.leave();
    evento(&mut events, |e| matches!(e, Event::Ended(_))).await;
}

/// Modo foco nos dois sentidos, com o site local e o Chrome na sala de teste (o mic falso dele
/// bipa e usa o mesmo usuário do app). App -> site: com o foco ligado sem ninguém, o fone fica
/// mudo e o Chrome vê o anel `excluded`; marcando o usuário, a voz volta e o anel vira
/// `listening`; desligando, o anel some e o nível é o de antes. Site -> app: o Chrome liga o
/// foco (Ctrl+Shift+F) e o app lê `not_hearing_me`; desligando, volta. Uso:
/// `CONCORD_URL=... CONCORD_USER=... CONCORD_PASS=... CONCORD_ROOM=... CONCORD_BANCADA=...
/// src/audio/bancada.sh bancada_foco`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "precisa do PipeWire próprio e do site local: src/audio/bancada.sh"]
async fn bancada_foco() {
    use crate::api::{Client, Secret};
    use crate::call::{Call, Event};
    use std::io::{BufRead, BufReader, Write};

    let raiz = std::env::var("BANCADA_RAIZ").expect("rode por src/audio/bancada.sh");
    let var = |n: &str| std::env::var(n).unwrap_or_else(|_| panic!("faltou {n}"));
    let out = std::env::var("OUT").unwrap_or_else(|_| raiz.clone());
    let base = var("CONCORD_URL");
    let usuario = var("CONCORD_USER");
    let cookie = Client::new(&base, None)
        .login(&usuario, &Secret(var("CONCORD_PASS")))
        .await
        .expect("login");
    let client = Client::new(&base, Some(cookie));

    let mut rig = Rig::new();
    rig.load(
        "module-null-sink sink_name=bancada_web channels=2 rate=48000 \
         sink_properties=device.description=BancadaWeb",
    );
    let (engine, mic) = Engine::start(prefs(NoiseLevel::Off)).expect("start");
    let (call, mut events) = Call::join(
        client.clone(),
        var("CONCORD_ROOM"),
        "bancada-foco".into(),
        engine.clone(),
        mic,
        true,
    );
    evento(&mut events, |e| matches!(e, Event::Connected)).await;

    let mut web = Command::new("node")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/src/audio/foco.mjs"))
        .env("OUT", &out)
        .env("PULSE_SINK", "bancada_web")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("node");
    let mut ordem = web.stdin.take().unwrap();
    let saida = web.stdout.take().unwrap();
    let (tx, mut linhas) = tokio::sync::mpsc::unbounded_channel();
    thread::spawn(move || {
        for linha in BufReader::new(saida).lines().map_while(Result::ok) {
            println!("{linha}");
            let _ = tx.send(linha);
        }
    });
    web_diz(&mut linhas, "WEB NA SALA").await;
    // Espera o bipe do Chrome chegar no fone antes de medir.
    tokio::time::sleep(Duration::from_secs(4)).await;

    let capture = Capture::start("bancada_fone.monitor");
    let nivel = |s: &'static str| {
        let capture = &capture;
        async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            capture.reset();
            tokio::time::sleep(Duration::from_millis(2500)).await;
            let rms = capture.rms();
            println!("FOCO fone ({s}): rms {rms:.4}");
            rms
        }
    };
    let foco = |on: bool, nomes: &[&str]| {
        let nomes: Vec<String> = nomes.iter().map(|n| (*n).to_owned()).collect();
        engine.set_focus(on.then(|| nomes.clone()));
        call.set_focus(on, &nomes);
    };

    let antes = nivel("sem foco").await;
    assert!(antes > 0.005, "o bipe do Chrome não chegou: {antes}");

    // Foco ligado sem ninguém: fone mudo, e o Chrome vê o anel de excluído.
    foco(true, &[]);
    let calado = nivel("foco, ninguém marcado").await;
    assert!(calado < antes / 20.0, "{calado} contra {antes}");
    writeln!(ordem, "anel").unwrap();
    assert!(
        web_diz(&mut linhas, "WEB ANEL").await.ends_with("excluded"),
        "o site tem de ver o anel de excluído"
    );
    writeln!(ordem, "print").unwrap();
    web_diz(&mut linhas, "WEB PRINT").await;

    // Marcando o usuário (o Chrome tem o mesmo nome): a voz volta, o anel vira "listening".
    foco(true, &[usuario.as_str()]);
    let marcado = nivel("foco, usuário marcado").await;
    assert!(marcado > antes / 2.0, "{marcado} contra {antes}");
    writeln!(ordem, "anel").unwrap();
    assert!(
        web_diz(&mut linhas, "WEB ANEL")
            .await
            .ends_with("listening")
    );

    // Desligar devolve o que era: sem anel, e o nível de antes (os volumes não foram tocados).
    foco(false, &[usuario.as_str()]);
    let depois = nivel("sem foco de novo").await;
    assert!(depois > antes / 2.0, "{depois} contra {antes}");
    writeln!(ordem, "anel").unwrap();
    assert!(web_diz(&mut linhas, "WEB ANEL").await.ends_with("nenhum"));

    // Site -> app: o Chrome liga o foco sem ninguém, e o app lê "não me ouve".
    let nao_me_ouve = |lista: &[crate::call::Live]| {
        lista
            .iter()
            .filter(|p| !p.is_local)
            .any(|p| p.not_hearing_me)
    };
    writeln!(ordem, "foco").unwrap();
    web_diz(&mut linhas, "WEB FOCO").await;
    evento(
        &mut events,
        |e| matches!(e, Event::Participants(l) if nao_me_ouve(l)),
    )
    .await;
    println!("FOCO site -> app: o app leu o foco do Chrome (not_hearing_me)");
    writeln!(ordem, "faixa").unwrap();
    assert!(
        web_diz(&mut linhas, "WEB FAIXA")
            .await
            .contains("MODO FOCO")
    );
    writeln!(ordem, "foco").unwrap();
    web_diz(&mut linhas, "WEB FOCO").await;
    evento(
        &mut events,
        |e| matches!(e, Event::Participants(l) if !nao_me_ouve(l)),
    )
    .await;
    println!("FOCO site -> app: desligado no Chrome, o app leu de volta");

    drop(ordem);
    web_diz(&mut linhas, "WEB OK").await;
    assert!(web.wait().unwrap().success());
    call.leave();
    evento(&mut events, |e| matches!(e, Event::Ended(_))).await;
}

/// Chat da call nos dois sentidos, com o site local e o Chrome na sala de teste: o app manda
/// pelo text stream `lk.chat` e o Chrome mostra a mensagem com o nome de quem mandou; o Chrome
/// escreve e o app recebe uma vez só (o JSON do tópico antigo, que o site manda junto, não
/// repete). Uso, com o `npm run dev` do site:
/// `CONCORD_URL=... CONCORD_USER=... CONCORD_PASS=... CONCORD_ROOM=... CONCORD_BANCADA=...
/// src/audio/bancada.sh bancada_chat_call`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "precisa do PipeWire próprio e do site local: src/audio/bancada.sh"]
async fn bancada_chat_call() {
    use crate::api::{Client, Secret};
    use crate::call::{Call, Event};
    use std::io::{BufRead, BufReader, Write};

    let raiz = std::env::var("BANCADA_RAIZ").expect("rode por src/audio/bancada.sh");
    let var = |n: &str| std::env::var(n).unwrap_or_else(|_| panic!("faltou {n}"));
    let out = std::env::var("OUT").unwrap_or_else(|_| raiz.clone());
    let base = var("CONCORD_URL");
    let cookie = Client::new(&base, None)
        .login(&var("CONCORD_USER"), &Secret(var("CONCORD_PASS")))
        .await
        .expect("login");
    let client = Client::new(&base, Some(cookie));
    let run = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();

    let _rig = Rig::new();
    let (engine, mic) = Engine::start(prefs(NoiseLevel::Off)).expect("start");
    let (call, mut events) = Call::join(
        client.clone(),
        var("CONCORD_ROOM"),
        "bancada-chat".into(),
        engine.clone(),
        mic,
        true,
    );
    evento(&mut events, |e| matches!(e, Event::Connected)).await;

    let mut web = Command::new("node")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/audio/chat-call.mjs"
        ))
        .env("OUT", &out)
        .env("RUN", &run)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("node");
    let mut ordem = web.stdin.take().unwrap();
    let saida = web.stdout.take().unwrap();
    let (tx, mut linhas) = tokio::sync::mpsc::unbounded_channel();
    thread::spawn(move || {
        for linha in BufReader::new(saida).lines().map_while(Result::ok) {
            println!("{linha}");
            let _ = tx.send(linha);
        }
    });
    web_diz(&mut linhas, "WEB NA SALA").await;

    // O stream não fica guardado pra quem chega depois: espera o Chrome estar na sala.
    evento(
        &mut events,
        |e| matches!(e, Event::Participants(l) if l.iter().any(|p| !p.is_local)),
    )
    .await;
    tokio::time::sleep(Duration::from_secs(3)).await;

    // App -> site.
    writeln!(ordem, "ouvir").unwrap();
    call.send_chat(uuid::Uuid::new_v4().to_string(), format!("app-1 {run}"));
    let viu = web_diz(&mut linhas, "WEB VIU").await;
    println!("CHAT app -> site: {viu}");
    assert!(
        viu.contains(&format!("\"nome\":\"{}\"", var("CONCORD_USER"))),
        "{viu}"
    );

    // Site -> app: uma vez só, com nome, hora e id.
    writeln!(ordem, "falar").unwrap();
    let Event::Chat(linha) = evento(
        &mut events,
        |e| matches!(e, Event::Chat(l) if l.text == format!("web-1 {run}")),
    )
    .await
    else {
        unreachable!()
    };
    web_diz(&mut linhas, "WEB ENVIOU").await;
    let agora = chrono::Utc::now().timestamp_millis();
    println!(
        "CHAT site -> app: de {:?}, id {}, {} ms atrás",
        linha.from,
        linha.id,
        agora - linha.at
    );
    assert_eq!(linha.from, var("CONCORD_USER"));
    assert!(
        (0..60_000).contains(&(agora - linha.at)),
        "hora {}",
        linha.at
    );
    assert!(!linha.id.is_empty());
    // O JSON antigo que o site manda junto não pode virar uma segunda mensagem.
    let mais = tokio::time::timeout(Duration::from_secs(3), async {
        evento(
            &mut events,
            |e| matches!(e, Event::Chat(l) if l.text == format!("web-1 {run}")),
        )
        .await
    })
    .await;
    assert!(mais.is_err(), "a mensagem chegou duas vezes");
    println!("CHAT: uma cópia só");

    writeln!(ordem, "fim").unwrap();
    web_diz(&mut linhas, "WEB OK").await;
    drop(ordem);
    assert!(web.wait().unwrap().success());
    call.leave();
    evento(&mut events, |e| matches!(e, Event::Ended(_))).await;
}

#[cfg(test)]
#[path = "bancada_gtcrn.rs"]
mod gtcrn_bench;
