//! Thread de áudio: dona do APM, das filas e dos streams do cpal, que não são `Send`.
use std::{
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use tokio::sync::mpsc::Sender;

use crate::health::{self, Beat};

use super::{
    AudioPrefs, FRAME, Meter, MicGain, NoiseLevel, Sensitivity, VoiceFx,
    device::{self, Opened, Seen},
    mic::MicChain,
    mixer::{Mixer, Monitor, VoiceQueue},
};

const TICK: Duration = Duration::from_millis(2);
const RETRY: Duration = Duration::from_secs(2);
/// De quanto em quanto o servidor é consultado pra ver se o stream está no lugar certo.
const LOOK: Duration = Duration::from_secs(1);
/// Teto da espera pelo som de saída com o motor solto: os sons têm menos de 3 s. Saída
/// travada não pode segurar a thread pra sempre.
const LINGER: Duration = Duration::from_secs(3);
/// De quanto em quanto o que chegou de cada pessoa e as falhas do callback vão pro log.
const REPORT: Duration = Duration::from_secs(10);

pub enum Command {
    Mute(bool),
    Deafen(bool),
    Master(u8),
    Person(String, u8),
    /// Modo foco: as pessoas que seguem audíveis, ou `None` com o foco desligado.
    Focus(Option<Vec<String>>),
    Noise(NoiseLevel),
    Sensitivity(Sensitivity),
    Gain(MicGain),
    /// Modificador de voz; `None` desliga.
    VoiceFx(Option<VoiceFx>),
    Input(Option<String>),
    Output(Option<String>),
    Effect(&'static [u8]),
    /// Toca surdo também: ver [`Mixer::cue`].
    Cue(&'static [u8]),
    /// Som da soundboard e o ganho: ver [`Mixer::sound`].
    Sound(Arc<[i16]>, f32),
    StopSounds,
    /// Retorno do mic na saída, com o atraso extra em blocos de 10 ms; `None` desliga.
    Monitor(Option<usize>),
    Voice {
        key: String,
        name: String,
        queue: Arc<VoiceQueue>,
    },
}

/// Um lado do motor: o que está aberto, o que foi pedido e quando tentar de novo.
struct Side<T> {
    stream: Option<T>,
    wanted: Option<String>,
    next_try: Instant,
    /// Desde quando está sem stream por queda ou falha ao abrir.
    down: Option<Instant>,
}

impl<T> Side<T> {
    fn new(wanted: Option<String>) -> Self {
        Side {
            stream: None,
            wanted,
            next_try: Instant::now(),
            down: None,
        }
    }

    fn switch(&mut self, wanted: Option<String>) {
        *self = Side::new(wanted);
    }

    /// Perdido reabre no salvo, que o `open` troca pelo padrão enquanto ele não existir.
    /// Devolve quanto tempo ficou sem stream quando volta depois de uma queda ou falha.
    fn keep_open(
        &mut self,
        now: Instant,
        is_lost: impl FnOnce(&T) -> bool,
        open: impl FnOnce(Option<&str>) -> Result<T, String>,
    ) -> Option<Duration> {
        if self.stream.as_ref().is_some_and(is_lost) {
            // `next_try` fica como está: stream que nasce morto não vira reabertura em laço.
            self.stream = None;
            self.down.get_or_insert(now);
        }
        if self.stream.is_none() && now >= self.next_try {
            self.next_try = now + RETRY;
            self.stream = open(self.wanted.as_deref()).ok();
            if self.stream.is_none() {
                self.down.get_or_insert(now);
            } else if let Some(since) = self.down.take() {
                return Some(now - since);
            }
        }
        None
    }

    /// Fecha o stream se ele não está onde devia: padrão novo, ou o salvo que ligou ou
    /// desligou. O servidor empurra o stream pro padrão quando o fone cai, sem erro, e
    /// não traz de volta quando ele volta. Devolve o stream fechado; o
    /// [`Side::keep_open`] reabre na hora.
    fn follow(
        &mut self,
        now: Instant,
        seen: &Seen,
        id: impl FnOnce(&T) -> Option<&str>,
    ) -> Option<T> {
        let target = seen.target(self.wanted.as_deref())?;
        if self.stream.as_ref().and_then(id)? == target {
            return None;
        }
        self.next_try = now;
        self.stream.take()
    }
}

/// Consulta o servidor fora da thread de áudio, que só tem 30 ms de folga e não pode
/// travar junto com ele. Acaba quando a thread de áudio acaba.
fn watch(seen: mpsc::Sender<(Seen, Seen)>) {
    let mut host = None;
    loop {
        thread::sleep(LOOK);
        if host.is_none() {
            host = device::host().ok();
        }
        let Some(now) = host.as_ref().and_then(device::look) else {
            // Conexão caída: a próxima volta abre outra.
            host = None;
            continue;
        };
        if seen.send(now).is_err() {
            return;
        }
    }
}

/// Avisa no log quando a thread acaba, inclusive em pânico, e tira ela da vigia.
struct Stopped;

impl Drop for Stopped {
    fn drop(&mut self) {
        let how = if thread::panicking() {
            " em pânico"
        } else {
            ""
        };
        log!("áudio: motor parou{how}");
        health::idle(Beat::Audio);
        health::set("faixas_voz", 0);
        health::set("fila_voz_ms", 0);
    }
}

/// Falhas de um lado do callback desde o último relatório, se ele está aberto.
fn glitches<R>(what: &str, side: &Side<Opened<R>>) -> String {
    let Some(stream) = &side.stream else {
        return format!("{what} fechada");
    };
    let (missed, gap) = stream.glitches.take();
    let verb = if what == "saída" {
        "sem som"
    } else {
        "perdeu"
    };
    format!("{what} {verb} {missed} ms, maior intervalo {gap} ms")
}

/// A mesma falha repetida a cada [`RETRY`] entra no log uma vez só.
fn opened<R>(
    what: &str,
    last_error: &mut Option<String>,
    result: Result<Opened<R>, String>,
) -> Result<Opened<R>, String> {
    match &result {
        Ok(s) => {
            *last_error = None;
            log!(
                "áudio: {what} aberta em {} ({})",
                s.name,
                s.id.as_deref().unwrap_or("?")
            );
        }
        Err(e) if last_error.as_ref() != Some(e) => {
            log!("áudio: {what} não abriu: {e}");
            *last_error = Some(e.clone());
        }
        Err(_) => {}
    }
    result
}

fn lost<R>(what: &str, stream: &Opened<R>) -> bool {
    let lost = stream.is_lost();
    if lost {
        log!("áudio: {what} perdida em {}, reabrindo", stream.name);
    }
    lost
}

pub fn run(
    prefs: AudioPrefs,
    meter: Meter,
    commands: mpsc::Receiver<Command>,
    frames: Sender<Vec<i16>>,
    ready: mpsc::Sender<Result<(), String>>,
) {
    let mut mixer = Mixer::new(prefs.master, prefs.volumes);
    let mut chain = MicChain::new(prefs.noise, prefs.sensitivity, prefs.mic_gain, meter);
    chain.set_voice_fx(prefs.voice_fx);
    let mut input = Side::new(prefs.input);
    let mut output = Side::new(prefs.output);
    let mut mix = [0f32; FRAME];
    let mut pcm = [0i16; FRAME];
    // Motor solto com som de saída tocando: só a saída segue, até o som acabar ou o prazo.
    let mut closing: Option<Instant> = None;
    let (seen_tx, seen) = mpsc::channel();
    // Sem a thread, o motor só não acompanha a troca de dispositivo do sistema.
    let _ = thread::Builder::new()
        .name("concord-disp".into())
        .spawn(move || watch(seen_tx));
    let mut report = Instant::now() + REPORT;
    log!("áudio: motor começou");
    let _stopped = Stopped;

    let mut errors: [Option<String>; 2] = Default::default();
    let back = |what: &str, down: Option<Duration>| {
        if let Some(d) = down {
            log!(
                "áudio: {what} voltou depois de {:.1} s fora",
                d.as_secs_f32()
            );
        }
    };
    let mut keep_open = |output: &mut Side<_>, input: &mut Side<_>| {
        let now = Instant::now();
        let down = output.keep_open(
            now,
            |s| lost("saída", s),
            |n| opened("saída", &mut errors[0], device::open_output(n)),
        );
        back("saída", down);
        let down = input.keep_open(
            now,
            |s| lost("entrada", s),
            |n| opened("entrada", &mut errors[1], device::open_input(n)),
        );
        back("entrada", down);
    };
    keep_open(&mut output, &mut input);
    // Um lado só já dá call: quem está sem mic ainda ouve, e o mic entra quando aparecer.
    if output.stream.is_none() && input.stream.is_none() {
        let _ = ready.send(Err("nenhum dispositivo de áudio abriu".into()));
        return;
    }
    let _ = ready.send(Ok(()));
    // Maior tempo gasto misturando e tratando o mic numa volta, desde o último relatório:
    // passou de 10 ms, o áudio picota.
    let mut busy = Duration::ZERO;

    loop {
        health::beat(Beat::Audio);
        let mut next = match commands.recv_timeout(TICK) {
            Ok(command) => Some(command),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let deadline = *closing.get_or_insert_with(|| Instant::now() + LINGER);
                let stuck = output.stream.as_ref().is_none_or(Opened::is_lost)
                    || Instant::now() >= deadline;
                if !mixer.playing() || stuck {
                    return;
                }
                input.stream = None;
                thread::sleep(TICK);
                None
            }
        };
        while let Some(command) = next {
            match command {
                Command::Mute(muted) => {
                    if chain.muted != muted {
                        log!("áudio: mic {}", if muted { "mudo" } else { "aberto" });
                    }
                    chain.muted = muted;
                }
                Command::Deafen(deafened) => {
                    if mixer.deafened != deafened {
                        log!("áudio: {}", if deafened { "surdo" } else { "ouvindo" });
                    }
                    mixer.deafened = deafened;
                }
                Command::Master(slider) => mixer.master = slider,
                Command::Person(name, slider) => mixer.set_person(name, slider),
                Command::Focus(names) => mixer.focus = names.map(|n| n.into_iter().collect()),
                Command::Noise(level) => chain.set_noise(level),
                Command::Sensitivity(sensitivity) => chain.gate.set_sensitivity(sensitivity),
                Command::Gain(gain) => chain.set_gain(gain),
                Command::VoiceFx(fx) => chain.set_voice_fx(fx),
                Command::Input(name) => {
                    log!(
                        "áudio: entrada escolhida: {}",
                        name.as_deref().unwrap_or("padrão")
                    );
                    input.switch(name);
                }
                Command::Output(name) => {
                    log!(
                        "áudio: saída escolhida: {}",
                        name.as_deref().unwrap_or("padrão")
                    );
                    output.switch(name);
                }
                Command::Effect(pcm) => mixer.play(pcm),
                Command::Cue(pcm) => mixer.cue(pcm),
                Command::Sound(pcm, gain) => mixer.sound(pcm, gain),
                Command::StopSounds => mixer.stop_sounds(),
                Command::Monitor(blocks) => {
                    match blocks {
                        Some(b) => log!("áudio: retorno do mic ligado, {} ms a mais", b * 10),
                        None if mixer.monitor.is_some() => log!("áudio: retorno do mic desligado"),
                        None => {}
                    }
                    mixer.monitor = blocks.map(Monitor::new);
                }
                Command::Voice { key, name, queue } => mixer.add(key, name, queue),
            }
            next = commands.try_recv().ok();
        }
        if closing.is_none() {
            if let Some((outputs, inputs)) = seen.try_iter().last() {
                let now = Instant::now();
                if let Some(old) = output.follow(now, &outputs, |s| s.id.as_deref()) {
                    log!("áudio: saída fora do lugar em {}, reabrindo", old.name);
                }
                if let Some(old) = input.follow(now, &inputs, |s| s.id.as_deref()) {
                    log!("áudio: entrada fora do lugar em {}, reabrindo", old.name);
                }
            }
            keep_open(&mut output, &mut input);
        }
        if Instant::now() >= report {
            report += REPORT;
            let (heard, tracks, queued) = mixer.report();
            health::set("faixas_voz", tracks as i64);
            health::set("fila_voz_ms", queued as i64);
            log!(
                "áudio: em {} s: {} | {}; {}; processamento máx {:.1} ms",
                REPORT.as_secs(),
                if heard.is_empty() { "ninguém" } else { &heard },
                glitches("saída", &output),
                glitches("entrada", &input),
                busy.as_secs_f32() * 1000.0
            );
            busy = Duration::ZERO;
        }

        let started = Instant::now();
        // Reverse antes do forward: o APM precisa ver o som antes do eco dele.
        if let Some(stream) = &mut output.stream {
            while stream.ring.slots() >= FRAME {
                let mut reference = mixer.mix(&mut mix);
                for s in mix {
                    let _ = stream.ring.push(s);
                }
                chain.reverse(&mut reference);
            }
        }
        if let Some(stream) = &mut input.stream {
            while stream.ring.slots() >= FRAME {
                for p in &mut pcm {
                    *p = (stream.ring.pop().unwrap_or(0.0) * 32767.0) as i16;
                }
                capture(&mut chain, &mut mixer, &mut pcm, &frames);
            }
        }
        busy = busy.max(started.elapsed());
    }
}

/// Bloco do mic tratado: vai pra sala e, com o retorno ligado, volta igual na saída local.
/// Mudo não entrega bloco, então o retorno também cala.
fn capture(
    chain: &mut MicChain,
    mixer: &mut Mixer,
    pcm: &mut [i16; FRAME],
    room: &Sender<Vec<i16>>,
) {
    if let Some(block) = chain.process(pcm) {
        if let Some(monitor) = &mut mixer.monitor {
            monitor.push(&block);
        }
        // Sala parada perde bloco em vez de acumular atraso.
        let _ = room.try_send(block);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[test]
    fn stream_perdido_reabre_no_salvo() {
        let mut side = Side::new(Some("fone".to_string()));
        let now = Instant::now();
        let asked = RefCell::new(vec![]);
        let open = |name: Option<&str>| {
            asked.borrow_mut().push(name.map(String::from));
            Ok(())
        };
        side.keep_open(now, |_| false, open);
        side.keep_open(now + RETRY / 2, |_| true, open);
        assert_eq!(asked.borrow().len(), 1, "respeita o intervalo");
        side.keep_open(now + RETRY, |_| false, open);
        // Esquecer o salvo deixava a call no padrão mesmo depois de o fone voltar.
        let fone = Some("fone".to_string());
        assert_eq!(*asked.borrow(), [fone.clone(), fone]);
    }

    fn seen(default: &str, devices: &[(&str, &str)]) -> Seen {
        Seen {
            default: Some(default.into()),
            devices: devices
                .iter()
                .map(|(n, i)| (n.to_string(), i.to_string()))
                .collect(),
        }
    }

    /// Lado aberto em `id`, como o `open` teria deixado.
    fn aberto(wanted: Option<&str>, id: &str) -> Side<String> {
        let mut side = Side::new(wanted.map(String::from));
        side.stream = Some(id.to_string());
        side
    }

    fn follow(side: &mut Side<String>, now: Instant, seen: &Seen) -> Option<String> {
        side.follow(now, seen, |s| Some(s.as_str()))
    }

    #[test]
    fn fone_salvo_que_volta_reabre_nele() {
        let now = Instant::now();
        // Entrou com o fone desligado: o `open` caiu no padrão.
        let mut side = aberto(Some("Fone"), "hdmi");
        assert_eq!(
            follow(&mut side, now, &seen("hdmi", &[("HDMI", "hdmi")])),
            None
        );
        let ligou = seen("hdmi", &[("HDMI", "hdmi"), ("Fone", "bluez")]);
        assert_eq!(follow(&mut side, now, &ligou).as_deref(), Some("hdmi"));
        let asked = RefCell::new(None);
        side.keep_open(
            now,
            |_| false,
            |n| {
                *asked.borrow_mut() = n.map(String::from);
                Ok("bluez".to_string())
            },
        );
        assert_eq!(
            asked.borrow().as_deref(),
            Some("Fone"),
            "reabre já, no salvo"
        );
        assert_eq!(follow(&mut side, now, &ligou), None, "e fica");
    }

    #[test]
    fn fone_salvo_que_cai_sai_dele_e_padrao_que_muda_vai_junto() {
        let now = Instant::now();
        let mut fone = aberto(Some("Fone"), "bluez");
        let caiu = seen("hdmi", &[("HDMI", "hdmi")]);
        assert_eq!(follow(&mut fone, now, &caiu).as_deref(), Some("bluez"));
        let mut padrao = aberto(None, "hdmi");
        assert_eq!(follow(&mut padrao, now, &caiu), None);
        let mudou = seen("bluez", &[("HDMI", "hdmi"), ("Fone", "bluez")]);
        assert_eq!(follow(&mut padrao, now, &mudou).as_deref(), Some("hdmi"));
        let mut salvo = aberto(Some("Fone"), "bluez");
        assert_eq!(
            follow(&mut salvo, now, &mudou),
            None,
            "salvo ignora o padrão"
        );
    }

    #[test]
    fn sem_id_nao_reabre() {
        let now = Instant::now();
        let mut side = aberto(None, "hdmi");
        assert_eq!(side.follow(now, &seen("bluez", &[]), |_| None), None);
        assert_eq!(follow(&mut side, now, &Seen::default()), None);
        assert!(side.stream.is_some());
    }

    #[test]
    fn falha_ao_abrir_espera_o_intervalo() {
        let mut side = Side::<()>::new(None);
        let now = Instant::now();
        let tries = RefCell::new(0);
        let fail = |_: Option<&str>| {
            *tries.borrow_mut() += 1;
            Err("sumiu".to_string())
        };
        side.keep_open(now, |_| false, fail);
        side.keep_open(now + RETRY / 2, |_| false, fail);
        assert_eq!(*tries.borrow(), 1);
        side.keep_open(now + RETRY, |_| false, fail);
        assert_eq!(*tries.borrow(), 2);
    }

    #[test]
    fn volta_depois_de_queda_diz_quanto_ficou_fora() {
        let mut side = Side::new(None);
        let t0 = Instant::now();
        assert_eq!(
            side.keep_open(t0, |_| false, |_| Ok(())),
            None,
            "abriu de primeira"
        );
        let fail = |_: Option<&str>| Err::<(), _>("sumiu".to_string());
        assert_eq!(side.keep_open(t0, |_| true, fail), None, "caiu e não abriu");
        let t1 = t0 + RETRY * 3;
        assert_eq!(side.keep_open(t0 + RETRY, |_| false, fail), None);
        assert_eq!(
            side.keep_open(t1, |_| false, |_| Ok(())),
            Some(RETRY * 3),
            "conta desde a queda"
        );
        let mut troca = aberto(None, "hdmi");
        let mudou = seen("bluez", &[("Fone", "bluez")]);
        follow(&mut troca, t1, &mudou);
        assert_eq!(
            troca.keep_open(t1, |_| false, |_| Ok("bluez".to_string())),
            None,
            "troca pelo follow não é queda"
        );
    }

    /// "Ouvir minha voz" na call: o bloco que vai pra sala toca no fone no bloco seguinte, mudo
    /// e surdo calam, e o retorno fica fora da referência do eco, onde o APM tomaria a voz da
    /// própria pessoa por eco e abafaria o que vai pra sala.
    #[test]
    fn retorno_toca_o_que_vai_pra_sala_e_fica_fora_da_referencia() {
        use super::super::{RATE, gain};
        let mut chain = MicChain::new(
            NoiseLevel::Rnnoise,
            Sensitivity::Manual(-80.0),
            MicGain::Auto,
            Meter::new(),
        );
        chain.muted = false;
        let mut mixer = Mixer::new(71, Default::default());
        mixer.monitor = Some(Monitor::new(0));
        // Alguém falando na call: a voz dela é o eco possível.
        let ana = Arc::new(VoiceQueue::default());
        mixer.add("a".into(), "ana".into(), ana.clone());
        let ana_out = 2000.0 / 32768.0 * (gain(71) * gain(71));
        let so_ana = [(ana_out * 32767.0) as i16; FRAME];
        let (room, mut sala) = tokio::sync::mpsc::channel(4);
        let tom = |t: usize| -> [i16; FRAME] {
            std::array::from_fn(|i| {
                let x = (t * FRAME + i) as f32 / RATE as f32;
                ((x * 220.0 * std::f32::consts::TAU).sin() * 6000.0) as i16
            })
        };
        let mut out = [0f32; FRAME];
        let mut rodada = |t: usize, chain: &mut MicChain, mixer: &mut Mixer| {
            capture(chain, mixer, &mut tom(t), &room);
            ana.push(&[2000; FRAME]);
            let reference = mixer.mix(&mut out);
            (sala.try_recv().ok(), reference, out)
        };

        let mut ouvido = 0.0f32;
        for t in 0..100 {
            let (sent, reference, out) = rodada(t, &mut chain, &mut mixer);
            let sent = sent.expect("bloco pra sala");
            assert_eq!(
                reference, so_ana,
                "bloco {t}: o retorno entrou na referência"
            );
            for (o, s) in out.iter().zip(&sent) {
                // A saída corta em 1, como o mixer.
                let esperado = (ana_out + *s as f32 / 32768.0 * gain(71)).clamp(-1.0, 1.0);
                assert!((o - esperado).abs() < 1e-6, "bloco {t}: {o} {esperado}");
                ouvido = ouvido.max((o - ana_out).abs());
            }
        }
        assert!(ouvido > 0.1, "o tom passou do gate e tocou: {ouvido}");

        chain.muted = true;
        let (sent, reference, out) = rodada(100, &mut chain, &mut mixer);
        assert_eq!((sent, reference), (None, so_ana), "mudo não manda nada");
        assert_eq!(out, [ana_out; FRAME], "mudo não toca");

        chain.muted = false;
        mixer.deafened = true;
        let (sent, _, out) = rodada(101, &mut chain, &mut mixer);
        assert!(sent.is_some(), "surdo segue falando");
        assert_eq!(out, [0.0; FRAME], "surdo não toca");
        mixer.deafened = false;
        let (sent, _, out) = rodada(102, &mut chain, &mut mixer);
        let primeiro =
            (ana_out + sent.expect("bloco")[0] as f32 / 32768.0 * gain(71)).clamp(-1.0, 1.0);
        assert!(
            (out[0] - primeiro).abs() < 1e-6,
            "volta no agora, sem o bloco do surdo"
        );
    }

    #[test]
    fn stream_aberto_nao_reabre() {
        let mut side = Side::new(None);
        let now = Instant::now();
        side.keep_open(now, |_| false, |_| Ok(()));
        side.keep_open(
            now + RETRY,
            |_| false,
            |_| Err("não devia abrir".to_string()),
        );
        assert!(side.stream.is_some());
    }
}
