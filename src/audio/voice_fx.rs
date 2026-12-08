//! Modificador de voz: tom, robô, eco, reverb e rádio, nessa ordem. Entra depois do gate,
//! então o gate e o medidor decidem pela voz original, e o eco e o reverb soltam a cauda
//! sozinhos quando o gate fecha: daí em diante eles só recebem zero.
//!
//! Tudo à mão, em `f32` e em blocos de [`FRAME`]. O tom é o único que atrasa a voz (ver
//! [`Shifter`]); os outros somam o efeito ao som que passa na hora.
use std::f32::consts::{PI, TAU};

use serde::{Deserialize, Serialize};

use super::{FRAME, RATE, mic::limit};

/// Os sliders, nas unidades que a interface mostra. O padrão é tudo neutro.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceFx {
    /// Semitons, de -[`PITCH_MAX`] a +[`PITCH_MAX`].
    pub pitch: i16,
    /// Modulação em anel, em %.
    pub robot: u8,
    pub robot_hz: u16,
    /// Passa-faixa de telefone e distorção, em %.
    pub radio: u8,
    /// Volume da primeira repetição, em % de [`ECHO_MAX`]. Cada repetição perde o mesmo tanto.
    pub echo: u8,
    pub echo_ms: u16,
    /// De sala (pouco) a caverna (100%).
    pub reverb: u8,
}

pub const PITCH_MAX: i16 = 12;
pub const ROBOT_HZ: (u16, u16) = (20, 200);
pub const ECHO_MS: (u16, u16) = (50, 1000);
/// Realimentação do eco no 100%: cada repetição cai 3 dB, e a soma não dispara.
const ECHO_MAX: f32 = 0.7;

impl Default for VoiceFx {
    fn default() -> Self {
        VoiceFx {
            pitch: 0,
            robot: 0,
            // O Dalek da BBC: modulação em anel a 30 Hz.
            robot_hz: 30,
            radio: 0,
            echo: 0,
            // Repetições separadas da fala, sem virar slapback (abaixo de ~150 ms).
            echo_ms: 300,
            reverb: 0,
        }
    }
}

impl VoiceFx {
    /// Config editada à mão não sai da faixa dos sliders.
    pub fn clamped(self) -> Self {
        VoiceFx {
            pitch: self.pitch.clamp(-PITCH_MAX, PITCH_MAX),
            robot: self.robot.min(100),
            robot_hz: self.robot_hz.clamp(ROBOT_HZ.0, ROBOT_HZ.1),
            radio: self.radio.min(100),
            echo: self.echo.min(100),
            echo_ms: self.echo_ms.clamp(ECHO_MS.0, ECHO_MS.1),
            reverb: self.reverb.min(100),
        }
    }

    /// Algum efeito mexe no som. Sem nenhum, o bloco passa intocado.
    fn active(&self) -> bool {
        self.pitch != 0 || self.robot > 0 || self.radio > 0 || self.echo > 0 || self.reverb > 0
    }
}

/// Atalhos que só preenchem os sliders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    Plain,
    Squirrel,
    Monster,
    Robot,
    Radio,
    Cave,
}

impl Preset {
    pub const ALL: [Preset; 6] = [
        Preset::Plain,
        Preset::Squirrel,
        Preset::Monster,
        Preset::Robot,
        Preset::Radio,
        Preset::Cave,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Preset::Plain => "Nenhum",
            Preset::Squirrel => "Esquilo",
            Preset::Monster => "Monstro",
            Preset::Robot => "Robô",
            Preset::Radio => "Rádio",
            Preset::Cave => "Caverna",
        }
    }

    pub fn fx(self) -> VoiceFx {
        let plain = VoiceFx::default();
        match self {
            Preset::Plain => plain,
            // Uma oitava: a fita gravada a meia velocidade e tocada no dobro dos Esquilos.
            Preset::Squirrel => VoiceFx { pitch: 12, ..plain },
            // Uma quinta abaixo ainda se entende; a oitava embola a fala. O reverb dá corpo.
            Preset::Monster => VoiceFx {
                pitch: -7,
                reverb: 25,
                ..plain
            },
            Preset::Robot => VoiceFx {
                robot: 100,
                ..plain
            },
            Preset::Radio => VoiceFx {
                radio: 100,
                ..plain
            },
            Preset::Cave => VoiceFx {
                reverb: 100,
                echo: 30,
                echo_ms: 400,
                ..plain
            },
        }
    }

    /// O preset com exatamente estes valores; mexer num slider vira personalizado.
    pub fn of(fx: VoiceFx) -> Option<Preset> {
        Preset::ALL.into_iter().find(|p| p.fx() == fx)
    }
}

/// Abaixo disto vira zero: a cauda que decai em `f32` cai em subnormal, e conta com
/// subnormal custa dezenas de vezes mais na CPU.
fn flush(x: f32) -> f32 {
    if x.abs() < 1e-15 { 0.0 } else { x }
}

/// Biquad do cookbook do RBJ, Butterworth de 2ª ordem.
#[derive(Clone, Copy, Default)]
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    z: [f32; 2],
}

impl Biquad {
    fn new(low: bool, hz: f32) -> Self {
        let w = TAU * hz / RATE as f32;
        let (s, c) = w.sin_cos();
        let alpha = s / (2.0 * std::f32::consts::FRAC_1_SQRT_2);
        let a0 = 1.0 + alpha;
        let b = if low {
            [(1.0 - c) / 2.0, 1.0 - c, (1.0 - c) / 2.0]
        } else {
            [(1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0]
        };
        Biquad {
            b: b.map(|x| x / a0),
            a: [-2.0 * c / a0, (1.0 - alpha) / a0],
            z: [0.0; 2],
        }
    }

    /// Troca a frequência sem perder o estado: o slider mexe com o som passando.
    fn retune(&mut self, low: bool, hz: f32) {
        let z = self.z;
        *self = Biquad::new(low, hz);
        self.z = z;
    }

    fn run(&mut self, x: f32) -> f32 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = flush(self.b[1] * x - self.a[0] * y + self.z[1]);
        self.z[1] = flush(self.b[2] * x - self.a[1] * y);
        y
    }
}

/// Tamanho do grão do tom: três períodos de uma voz grave de 100 Hz.
const GRAIN: usize = 1440;
/// Onde o grão novo procura o encaixe: um período inteiro de até 100 Hz.
const SEARCH: usize = 480;
/// Janela que compara o grão novo com o que está tocando.
const MATCH: usize = 480;
/// Folga da leitura pra trás da escrita: a interpolação lê a amostra seguinte.
const MIN_DELAY: f64 = 2.0;
/// Anel da entrada: maior que o atraso máximo, `MIN_DELAY + GRAIN + SEARCH + MATCH`.
const RING: usize = 4096;

#[derive(Clone, Copy)]
struct Head {
    /// Posição de leitura, em amostras desde o começo do anel.
    pos: f64,
    age: usize,
}

/// Tom por grãos de duas cabeças: cada cabeça lê a entrada no ritmo `ratio` durante um grão
/// de [`GRAIN`], com janela de Hann, e as duas andam meio grão defasadas, então as janelas
/// somam 1. Quando uma cabeça recomeça, ela procura em [`SEARCH`] a posição em que a onda
/// bate com a da outra cabeça, que está no volume cheio. Sem isso as duas cópias se
/// cancelam em parte durante a troca, e o som "ondula" no ritmo dos grãos.
///
/// Atraso médio, de `MIN_DELAY` mais meio período a mais: `(ratio - 1)·GRAIN/2` subindo o
/// tom (15 ms na oitava) e `(1 - ratio)·GRAIN/2` descendo (7,5 ms na oitava).
struct Shifter {
    ring: Vec<f32>,
    /// Amostras escritas desde o começo, mais [`RING`]: posição nunca fica negativa.
    written: usize,
    heads: [Head; 2],
    window: Vec<f32>,
    ratio: f64,
    /// Subindo o tom, a leitura mais rápida dobraria o agudo de cima pra baixo.
    antialias: Option<Biquad>,
}

impl Shifter {
    fn new() -> Self {
        let start = RING as f64 - MIN_DELAY;
        Shifter {
            ring: vec![0.0; RING],
            written: RING,
            heads: [
                Head { pos: start, age: 0 },
                Head {
                    pos: start,
                    age: GRAIN / 2,
                },
            ],
            window: (0..GRAIN)
                .map(|i| (PI * i as f32 / GRAIN as f32).sin().powi(2))
                .collect(),
            ratio: 1.0,
            antialias: None,
        }
    }

    fn set(&mut self, semitones: i16) {
        self.ratio = 2f64.powf(f64::from(semitones) / 12.0);
        if self.ratio > 1.0 {
            let hz = 0.45 * RATE as f32 / self.ratio as f32;
            let filter = self.antialias.get_or_insert_with(Biquad::default);
            filter.retune(true, hz);
        } else {
            self.antialias = None;
        }
    }

    fn at(&self, i: usize) -> f32 {
        self.ring[i % RING]
    }

    fn read(&self, pos: f64) -> f32 {
        let i = pos.floor();
        let frac = (pos - i) as f32;
        let (a, b) = (self.at(i as usize), self.at(i as usize + 1));
        a + (b - a) * frac
    }

    /// Onde a cabeça recomeça: o mais perto da escrita que o grão aguenta, mais o desvio que
    /// encaixa a onda com a da `other`. Compara de 2 em 2 amostras: sobra precisão de sobra
    /// pra voz, a um quarto do custo.
    fn restart(&self, now: f64, other: f64) -> f64 {
        let drift = ((self.ratio - 1.0) * GRAIN as f64).max(0.0);
        let nominal = (now - MIN_DELAY - drift).floor() as usize;
        let reference = other.floor() as usize;
        let (mut best, mut best_score) = (0, 0.0);
        for shift in (0..SEARCH).step_by(2) {
            let candidate = nominal - shift;
            let (mut dot, mut energy) = (0.0, 1e-9);
            for k in (1..=MATCH).step_by(2) {
                let c = self.at(candidate - k);
                dot += c * self.at(reference - k);
                energy += c * c;
            }
            let score = dot / energy.sqrt();
            if score > best_score {
                (best, best_score) = (shift, score);
            }
        }
        (nominal - best) as f64
    }

    fn process(&mut self, block: &mut [f32; FRAME]) {
        for &s in block.iter() {
            let s = self.antialias.as_mut().map_or(s, |f| f.run(s));
            self.ring[self.written % RING] = s;
            self.written += 1;
        }
        let base = self.written - FRAME;
        for (i, out) in block.iter_mut().enumerate() {
            let now = (base + i) as f64;
            let oldest = (self.written - RING + 1) as f64;
            let mut sum = 0.0;
            for h in 0..2 {
                if self.heads[h].age == 0 {
                    self.heads[h].pos = self.restart(now, self.heads[1 - h].pos);
                }
                let head = &mut self.heads[h];
                // O tom mudou no meio do grão: a cabeça não pode passar da escrita.
                head.pos = head.pos.clamp(oldest, now - MIN_DELAY);
                let (pos, age) = (head.pos, head.age);
                head.pos += self.ratio;
                head.age = (age + 1) % GRAIN;
                sum += self.window[age] * self.read(pos);
            }
            *out = sum;
        }
    }
}

/// Eco com realimentação: cada repetição vem `amount` vezes a anterior.
struct Echo {
    line: Vec<f32>,
    at: usize,
    delay: usize,
    amount: f32,
}

impl Echo {
    fn new() -> Self {
        Echo {
            line: vec![0.0; ECHO_MS.1 as usize * RATE as usize / 1000],
            at: 0,
            delay: 1,
            amount: 0.0,
        }
    }

    fn process(&mut self, block: &mut [f32; FRAME]) {
        let len = self.line.len();
        for s in block {
            let back = self.line[(self.at + len - self.delay) % len];
            *s += self.amount * back;
            self.line[self.at] = flush(*s);
            self.at = (self.at + 1) % len;
        }
    }
}

/// Freeverb de um canal: 8 filtros pente com passa-baixa em paralelo e 4 passa-tudo em
/// série, nos tamanhos originais (em 44,1 kHz) passados pra 48 kHz.
struct Reverb {
    combs: Vec<(Vec<f32>, usize, f32)>,
    allpasses: Vec<(Vec<f32>, usize)>,
    feedback: f32,
    damp: f32,
    wet: f32,
}

const COMBS: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const ALLPASSES: [usize; 4] = [556, 441, 341, 225];

impl Reverb {
    fn new() -> Self {
        let size = |n: usize| n * RATE as usize / 44_100;
        Reverb {
            combs: COMBS.map(|n| (vec![0.0; size(n)], 0, 0.0)).into(),
            allpasses: ALLPASSES.map(|n| (vec![0.0; size(n)], 0)).into(),
            feedback: 0.0,
            damp: 0.0,
            wet: 0.0,
        }
    }

    /// 0 a 1. Realimentação de 0,65 a 0,95: cauda de ~0,5 s (sala) a ~4 s (caverna), e a
    /// caverna amortece menos o agudo. Seca sempre inteira, pra fala seguir clara.
    fn set(&mut self, amount: f32) {
        self.feedback = 0.65 + 0.30 * amount;
        self.damp = 0.5 - 0.3 * amount;
        // Entrada e saída do Freeverb: a cauda da caverna fica uns 2 dB abaixo da seca.
        self.wet = 0.015 * 3.0 * amount;
    }

    fn process(&mut self, block: &mut [f32; FRAME]) {
        for s in block {
            let mut tail = 0.0;
            for (line, at, store) in &mut self.combs {
                let out = line[*at];
                *store = flush(out * (1.0 - self.damp) + *store * self.damp);
                line[*at] = *s + *store * self.feedback;
                *at = (*at + 1) % line.len();
                tail += out;
            }
            for (line, at) in &mut self.allpasses {
                let back = line[*at];
                line[*at] = flush(tail + back * 0.5);
                *at = (*at + 1) % line.len();
                tail = back - tail;
            }
            *s += self.wet * tail;
        }
    }
}

/// Telefone: a intensidade fecha a faixa de 20 Hz–20 kHz até 300–3400 Hz e aumenta a
/// distorção. Dois passa-altas e dois passa-baixas em série: 24 dB por oitava fora da faixa.
struct Radio {
    filters: [Biquad; 4],
    drive: f32,
}

impl Radio {
    fn set(&mut self, amount: f32) {
        let low = 20.0 * (300.0f32 / 20.0).powf(amount);
        let high = 20_000.0 * (3_400.0f32 / 20_000.0).powf(amount);
        for (i, f) in self.filters.iter_mut().enumerate() {
            if i < 2 {
                f.retune(false, low);
            } else {
                f.retune(true, high);
            }
        }
        // Até 3: o pico de -6 dBFS achata em -10, a fala comum quase não muda.
        self.drive = 1.0 + 2.0 * amount;
    }

    fn process(&mut self, block: &mut [f32; FRAME]) {
        for s in block {
            let y = self.filters.iter_mut().fold(*s, |x, f| f.run(x));
            *s = (self.drive * y).tanh() / self.drive;
        }
    }
}

/// Estado dos efeitos. Nasce quando o interruptor liga e morre quando desliga.
pub struct VoiceChain {
    fx: VoiceFx,
    shifter: Shifter,
    /// Fase do robô, em radianos, e quanto ela anda por amostra.
    phase: f32,
    step: f32,
    echo: Echo,
    reverb: Reverb,
    radio: Radio,
    /// Algum bloco passou desde o último [`VoiceChain::forget`].
    dirty: bool,
}

impl VoiceChain {
    pub fn new(fx: VoiceFx) -> Self {
        let mut chain = VoiceChain {
            fx: VoiceFx::default(),
            shifter: Shifter::new(),
            phase: 0.0,
            step: 0.0,
            echo: Echo::new(),
            reverb: Reverb::new(),
            radio: Radio {
                filters: [Biquad::default(); 4],
                drive: 1.0,
            },
            dirty: false,
        };
        chain.set(fx);
        chain
    }

    /// Vale no bloco seguinte. Efeito que estava parado volta zerado: senão soltaria o que
    /// sobrou da última vez.
    pub fn set(&mut self, fx: VoiceFx) {
        let fx = fx.clamped();
        let old = self.fx;
        if old.pitch == 0 && fx.pitch != 0 {
            self.shifter = Shifter::new();
        }
        if old.echo == 0 && fx.echo > 0 {
            self.echo = Echo::new();
        }
        if old.reverb == 0 && fx.reverb > 0 {
            self.reverb = Reverb::new();
        }
        if old.radio == 0 && fx.radio > 0 {
            self.radio.filters = [Biquad::default(); 4];
        }
        self.shifter.set(fx.pitch);
        self.step = TAU * f32::from(fx.robot_hz) / RATE as f32;
        self.echo.delay = usize::from(fx.echo_ms) * RATE as usize / 1000;
        self.echo.amount = ECHO_MAX * f32::from(fx.echo) / 100.0;
        self.reverb.set(f32::from(fx.reverb) / 100.0);
        self.radio.set(f32::from(fx.radio) / 100.0);
        self.fx = fx;
    }

    /// Mudo: zera as caudas, pra desmutar não soltar a última frase de antes.
    pub fn forget(&mut self) {
        if std::mem::take(&mut self.dirty) {
            let fx = self.fx;
            self.fx = VoiceFx::default();
            self.set(fx);
        }
    }

    pub fn process(&mut self, block: &mut [i16; FRAME]) {
        let fx = self.fx;
        if !fx.active() {
            return;
        }
        self.dirty = true;
        let mut x = block.map(|s| f32::from(s) / 32768.0);
        if fx.pitch != 0 {
            self.shifter.process(&mut x);
        }
        if fx.robot > 0 {
            let depth = f32::from(fx.robot) / 100.0;
            for s in &mut x {
                *s *= 1.0 - depth + depth * self.phase.sin();
                self.phase = (self.phase + self.step) % TAU;
            }
        }
        if fx.echo > 0 {
            self.echo.process(&mut x);
        }
        if fx.reverb > 0 {
            self.reverb.process(&mut x);
        }
        if fx.radio > 0 {
            self.radio.process(&mut x);
        }
        // O eco e o reverb somam volume: o mesmo limite suave do ganho manual segura o teto.
        *block = x.map(|s| limit(s * 32768.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Seno em blocos, com fase contínua.
    fn sine(hz: f32, amp: f32, seconds: f32) -> Vec<i16> {
        let n = (seconds * RATE as f32) as usize / FRAME * FRAME;
        (0..n)
            .map(|i| (amp * 32768.0 * (TAU * hz * i as f32 / RATE as f32).sin()) as i16)
            .collect()
    }

    fn tom(pitch: i16) -> VoiceFx {
        VoiceFx {
            pitch,
            ..VoiceFx::default()
        }
    }

    fn run(fx: VoiceFx, input: &[i16]) -> Vec<i16> {
        let mut chain = VoiceChain::new(fx);
        let mut out = Vec::with_capacity(input.len());
        for block in input.as_chunks::<FRAME>().0 {
            let mut b = *block;
            chain.process(&mut b);
            out.extend_from_slice(&b);
        }
        out
    }

    /// Energia de uma frequência, normalizada pelo tamanho: 0,5·amp² num seno puro.
    fn goertzel(x: &[i16], hz: f32) -> f64 {
        let w = std::f64::consts::TAU * f64::from(hz) / f64::from(RATE);
        let c = 2.0 * w.cos();
        let (mut a, mut b) = (0f64, 0f64);
        for &s in x {
            let v = f64::from(s) / 32768.0 + c * a - b;
            b = a;
            a = v;
        }
        2.0 * (a * a + b * b - c * a * b) / (x.len() as f64).powi(2)
    }

    /// Frequência com mais energia entre 50 Hz e 2 kHz, de 2 em 2 Hz.
    fn peak(x: &[i16]) -> f32 {
        (25..1000)
            .map(|i| i as f32 * 2.0)
            .max_by(|a, b| goertzel(x, *a).total_cmp(&goertzel(x, *b)))
            .unwrap()
    }

    fn db(x: f64) -> f64 {
        10.0 * x.max(1e-12).log10()
    }

    fn rms(x: &[i16]) -> f64 {
        (x.iter()
            .map(|&s| (f64::from(s) / 32768.0).powi(2))
            .sum::<f64>()
            / x.len() as f64)
            .sqrt()
    }

    #[test]
    fn neutro_passa_bit_a_bit_mesmo_acima_do_joelho_do_limite() {
        let input = sine(220.0, 0.9, 0.5);
        for fx in [
            VoiceFx::default(),
            VoiceFx {
                robot_hz: 80,
                echo_ms: 700,
                ..VoiceFx::default()
            },
        ] {
            assert_eq!(run(fx, &input), input, "{fx:?}");
        }
    }

    #[test]
    fn tom_mais_12_dobra_e_menos_12_divide_a_fundamental() {
        let input = sine(220.0, 0.3, 1.2);
        // Pula o primeiro grão, que começa do anel zerado.
        let tail = |out: Vec<i16>| out[9_600..].to_vec();
        let up = tail(run(tom(12), &input));
        let down = tail(run(tom(-12), &input));
        let fifth = tail(run(tom(7), &input));
        assert!((peak(&up) - 440.0).abs() <= 4.0, "{}", peak(&up));
        assert!((peak(&down) - 110.0).abs() <= 4.0, "{}", peak(&down));
        // 220·2^(7/12) = 329,6 Hz.
        assert!((peak(&fifth) - 329.6).abs() <= 4.0, "{}", peak(&fifth));
        assert!(
            db(goertzel(&up, 440.0) / goertzel(&up, 220.0)) > 30.0,
            "o original some"
        );
    }

    /// O encaixe dos grãos: num seno, as duas cabeças em fase não se cancelam na troca, e
    /// o volume fica parado (0,01 dB). Sem o encaixe, o volume ondula 2,4 dB no +12 e o
    /// pico nem cai na oitava.
    #[test]
    fn tom_nao_ondula_o_volume_na_troca_de_grao() {
        let input = sine(220.0, 0.3, 1.2);
        for pitch in [12, 5, -5, -12] {
            let out = run(tom(pitch), &input);
            // Quatro períodos da saída por janela: janela quebrada mede a fase, não o volume.
            let hz = 220.0 * 2f64.powf(f64::from(pitch) / 12.0);
            let window = (4.0 * f64::from(RATE) / hz).round() as usize;
            let levels: Vec<f64> = out[9_600..]
                .chunks_exact(window)
                .map(|c| 20.0 * rms(c).log10())
                .collect();
            let (lo, hi) = levels
                .iter()
                .fold((f64::MAX, f64::MIN), |(lo, hi), &l| (lo.min(l), hi.max(l)));
            println!("tom {pitch:+}: volume de {lo:.2} a {hi:.2} dBFS");
            assert!(hi - lo < 1.0, "tom {pitch:+}: {lo:.2} a {hi:.2} dBFS");
        }
    }

    #[test]
    fn radio_corta_100_hz_e_8_khz_e_deixa_1_khz() {
        let fx = Preset::Radio.fx();
        let ganho = |hz| {
            let input = sine(hz, 0.05, 0.5);
            let out = run(fx, &input);
            db(goertzel(&out[4_800..], hz) / goertzel(&input[4_800..], hz))
        };
        let (grave, meio, agudo) = (ganho(100.0), ganho(1_000.0), ganho(8_000.0));
        println!("rádio: 100 Hz {grave:.1} dB, 1 kHz {meio:.1} dB, 8 kHz {agudo:.1} dB");
        assert!(grave < -30.0, "{grave}");
        assert!(meio.abs() < 1.0, "{meio}");
        assert!(agudo < -30.0, "{agudo}");
    }

    #[test]
    fn eco_poe_a_copia_no_atraso_e_cada_repeticao_cai() {
        let fx = VoiceFx {
            echo: 50,
            echo_ms: 120,
            ..VoiceFx::default()
        };
        let mut input = vec![0i16; 48_000];
        input[100] = 10_000;
        let out = run(fx, &input);
        let delay = 120 * 48;
        assert_eq!(out[100], 10_000, "a voz passa na hora");
        let first = f32::from(out[100 + delay]) / 10_000.0;
        let second = f32::from(out[100 + 2 * delay]) / 10_000.0;
        assert!((first - 0.35).abs() < 0.01, "{first}");
        assert!((second - 0.35 * 0.35).abs() < 0.01, "{second}");
        let fora: i32 = out
            .iter()
            .enumerate()
            .filter(|(i, _)| *i < 100 || (i - 100) % delay != 0)
            .map(|(_, s)| i32::from(s.unsigned_abs()))
            .sum();
        assert_eq!(fora, 0, "nada fora dos múltiplos do atraso");
    }

    #[test]
    fn robo_troca_a_voz_pelas_bandas_laterais() {
        let fx = VoiceFx {
            robot: 100,
            robot_hz: 100,
            ..VoiceFx::default()
        };
        let input = sine(1_000.0, 0.3, 0.5);
        let out = run(fx, &input);
        let original = goertzel(&input, 1_000.0);
        let lados = [900.0, 1_100.0].map(|hz| db(goertzel(&out, hz) / original));
        let centro = db(goertzel(&out, 1_000.0) / original);
        println!(
            "robô: 900 Hz {:.1} dB, 1 kHz {centro:.1} dB, 1,1 kHz {:.1} dB",
            lados[0], lados[1]
        );
        // Anel puro: metade da amplitude em cada lado (-6 dB) e nada no centro.
        for lado in lados {
            assert!((lado + 6.0).abs() < 0.5, "{lado}");
        }
        assert!(centro < -40.0, "{centro}");
    }

    #[test]
    fn reverb_tem_cauda_que_decai_e_caverna_dura_mais_que_sala() {
        let cauda = |reverb| {
            let mut input = sine(500.0, 0.3, 3.0);
            input[4_800..].fill(0);
            let out = run(
                VoiceFx {
                    reverb,
                    ..VoiceFx::default()
                },
                &input,
            );
            // Nível em janelas de 100 ms depois que a entrada para.
            out[4_800..]
                .chunks(4_800)
                .map(|c| 20.0 * rms(c).max(1e-9).log10())
                .collect::<Vec<_>>()
        };
        let (sala, caverna) = (cauda(30), cauda(100));
        println!("reverb sala: {sala:.1?}");
        println!("reverb caverna: {caverna:.1?}");
        for niveis in [&sala, &caverna] {
            assert!(niveis[0] > -40.0, "tem cauda: {niveis:?}");
            // Os primeiros 100 ms ainda enchem os pentes. E depois de sumir, zero não decai.
            let ate_sumir = niveis.iter().take_while(|n| **n > -100.0).count();
            assert!(
                niveis[1..ate_sumir].windows(4).all(|w| w[3] < w[0]),
                "decai: {niveis:?}"
            );
        }
        assert!(caverna[10] - sala[10] > 15.0, "a caverna dura mais");
    }

    #[test]
    fn preset_preenche_os_sliders_e_volta_como_personalizado() {
        for p in Preset::ALL {
            assert_eq!(Preset::of(p.fx()), Some(p), "{p:?}");
            assert_eq!(p.fx(), p.fx().clamped(), "{p:?} cabe nos sliders");
        }
        assert_eq!(Preset::Squirrel.fx().pitch, 12);
        assert_eq!(Preset::Robot.fx().robot, 100);
        let mexido = VoiceFx {
            pitch: 11,
            ..Preset::Squirrel.fx()
        };
        assert_eq!(Preset::of(mexido), None);
        let lido: VoiceFx = serde_json::from_str(r#"{"pitch": 40, "echo_ms": 5}"#).unwrap();
        assert_eq!(
            lido.clamped(),
            VoiceFx {
                pitch: 12,
                echo_ms: 50,
                ..VoiceFx::default()
            }
        );
    }

    #[test]
    fn mudo_zera_as_caudas() {
        let mut chain = VoiceChain::new(Preset::Cave.fx());
        let mut loud = sine(300.0, 0.3, 0.01).try_into().unwrap();
        chain.process(&mut loud);
        chain.forget();
        let mut quiet = [0i16; FRAME];
        for _ in 0..50 {
            chain.process(&mut quiet);
            assert_eq!(quiet, [0; FRAME]);
        }
    }

    /// Atraso médio: o centro de energia de um pulso de tom curto, na entrada e na saída.
    fn atraso_ms(fx: VoiceFx) -> f64 {
        let hz = if fx.robot > 0 { 1_000.0 } else { 300.0 };
        let mut input = vec![0i16; 48_000];
        for i in 0..960 {
            let w = (std::f32::consts::PI * i as f32 / 960.0).sin().powi(2);
            input[24_000 + i] = (0.3 * w * 32768.0 * (TAU * hz * i as f32 / 48_000.0).sin()) as i16;
        }
        let out = run(fx, &input);
        // Só a primeira chegada: o eco e o reverb somam cópias depois, que não são atraso.
        let centro = |x: &[i16]| {
            let janela = &x[22_000..27_000];
            let e: Vec<f64> = janela.iter().map(|&s| f64::from(s).powi(2)).collect();
            e.iter().enumerate().map(|(i, e)| i as f64 * e).sum::<f64>() / e.iter().sum::<f64>()
        };
        (centro(&out) - centro(&input)) / 48.0
    }

    /// Atraso e custo de cada efeito. Em debug o tempo é só indicativo; em release:
    /// `cargo test --release voice_fx::tests::medidas -- --nocapture`.
    #[test]
    fn medidas() {
        let mut fxs: Vec<(String, VoiceFx)> = Preset::ALL
            .iter()
            .map(|p| (p.label().to_string(), p.fx()))
            .collect();
        fxs.push(("tom -12".into(), tom(-12)));
        let input = sine(220.0, 0.3, 2.0);
        for (nome, fx) in fxs {
            let atraso = atraso_ms(fx);
            let mut chain = VoiceChain::new(fx);
            let started = std::time::Instant::now();
            let mut worst = std::time::Duration::ZERO;
            let blocks = input.as_chunks::<FRAME>().0;
            for block in blocks {
                let mut b = *block;
                let t = std::time::Instant::now();
                chain.process(&mut b);
                worst = worst.max(t.elapsed());
            }
            let media = started.elapsed().as_secs_f64() * 1e3 / blocks.len() as f64;
            println!(
                "MEDIDA {nome:<8} atraso {atraso:5.1} ms | CPU por bloco de 10 ms: média \
                 {media:.3} ms, pior {:.3} ms",
                worst.as_secs_f64() * 1e3
            );
            assert!(atraso < 40.0, "{nome}: {atraso} ms");
        }
    }
}
