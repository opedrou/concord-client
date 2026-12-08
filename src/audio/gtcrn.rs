//! GTCRN como nível de redução de ruído (o mesmo modelo do site). O modelo trabalha a
//! 16 kHz, com STFT de 512 e passo de 256, e carrega o estado entre quadros. Aqui ele recebe
//! o bloco de 10 ms a 48 kHz, reamostra pra 16 kHz, enquadra, roda o modelo, refaz o sinal
//! por soma de janelas e volta a 48 kHz.
//!
//! Atraso somado: 30 ms de enquadramento (janela de 32 ms, fila que nunca seca) mais
//! uns 2 ms dos dois filtros de reamostragem.
//!
//! Modelo: `gtcrn_simple.onnx` do repositório oficial (versão streaming, pesos do DNS3), MIT,
//! com a licença em `gtcrn/LICENSE`. Embutido no binário.
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, OnceLock},
    thread,
};

use realfft::{ComplexToReal, RealFftPlanner, RealToComplex, num_complex::Complex};
use tract_onnx::prelude::*;

use super::FRAME;

static MODEL_BYTES: &[u8] = include_bytes!("gtcrn/gtcrn_simple.onnx");

const N_FFT: usize = 512;
const HOP: usize = 256;
const BINS: usize = N_FFT / 2 + 1;
/// Um bloco de 10 ms a 16 kHz.
const FRAME16: usize = FRAME / 3;
/// Zeros na fila de saída pra ela nunca secar: o pior resto de `160·k mod 256` é 224.
const PREFILL: usize = 224;

type Model = Arc<TypedRunnableModel>;

/// Carregado e otimizado uma vez pro processo todo. Leva uma fração de segundo: nunca na
/// thread de áudio.
static MODEL: OnceLock<Result<Model, String>> = OnceLock::new();
static STARTED: Mutex<bool> = Mutex::new(false);

fn load() -> Result<Model, String> {
    (|| -> TractResult<Model> {
        tract_onnx::onnx()
            .model_for_read(&mut std::io::Cursor::new(MODEL_BYTES))?
            .into_optimized()?
            .into_runnable()
    })()
    .map_err(|e| e.to_string())
}

/// Começa a carregar o modelo numa thread própria, se ainda não começou.
pub fn preload() {
    let mut started = STARTED.lock().unwrap();
    if !*started {
        *started = true;
        thread::spawn(|| {
            if let Err(e) = MODEL.get_or_init(load) {
                eprintln!("áudio: GTCRN não carregou: {e}");
            }
        });
    }
}

/// O modelo, quando já carregou. `None` enquanto carrega, ou se falhou.
pub fn model() -> Option<&'static Model> {
    MODEL.get()?.as_ref().ok()
}

/// Espera o carregamento: pros testes e pra bancada.
#[cfg(test)]
pub fn model_blocking() -> &'static Model {
    MODEL.get_or_init(load).as_ref().expect("modelo")
}

const TAPS: usize = 95;
/// Corte a 7,2 kHz, em fração de 48 kHz: sobra faixa até os 8 kHz do 16 kHz.
const CUTOFF: f32 = 7200.0 / 48_000.0;

/// Passa-baixa de fase linear (sinc com janela Kaiser), o mesmo pra descer e pra subir.
fn lowpass() -> [f32; TAPS] {
    let mid = (TAPS - 1) as f32 / 2.0;
    let beta = 8.0f32;
    let i0 = |x: f32| {
        let (mut sum, mut term) = (1.0f32, 1.0f32);
        for k in 1..30 {
            term *= (x / 2.0 / k as f32).powi(2);
            sum += term;
        }
        sum
    };
    let mut h: [f32; TAPS] = std::array::from_fn(|n| {
        let x = n as f32 - mid;
        let sinc = if x == 0.0 {
            2.0 * CUTOFF
        } else {
            (std::f32::consts::TAU * CUTOFF * x).sin() / (std::f32::consts::PI * x)
        };
        let r = x / mid;
        sinc * i0(beta * (1.0 - r * r).max(0.0).sqrt()) / i0(beta)
    });
    let sum: f32 = h.iter().sum();
    h.iter_mut().for_each(|v| *v /= sum);
    h
}

/// 48 -> 16 kHz: filtra e pega uma amostra a cada três.
struct Down {
    h: [f32; TAPS],
    /// As últimas `TAPS` amostras, a mais nova no fim.
    hist: [f32; TAPS],
}

impl Down {
    fn new() -> Self {
        Down {
            h: lowpass(),
            hist: [0.0; TAPS],
        }
    }

    fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        debug_assert_eq!(input.len() % 3, 0);
        for triple in input.chunks(3) {
            self.hist.rotate_left(3);
            self.hist[TAPS - 3..].copy_from_slice(triple);
            out.push(
                self.hist
                    .iter()
                    .rev()
                    .zip(&self.h)
                    .map(|(x, h)| x * h)
                    .sum(),
            );
        }
    }
}

/// 16 -> 48 kHz: insere dois zeros, filtra e compensa o ganho de 3.
struct Up {
    h: [f32; TAPS],
    /// As últimas entradas a 16 kHz, a mais nova no fim.
    hist: [f32; TAPS / 3 + 1],
}

impl Up {
    fn new() -> Self {
        Up {
            h: lowpass(),
            hist: [0.0; TAPS / 3 + 1],
        }
    }

    fn process(&mut self, input: &[f32], out: &mut [f32]) {
        for (i, x) in input.iter().enumerate() {
            self.hist.rotate_left(1);
            *self.hist.last_mut().unwrap() = *x;
            for phase in 0..3 {
                // Só as amostras que não são os zeros inseridos entram na soma.
                out[i * 3 + phase] = 3.0
                    * self
                        .hist
                        .iter()
                        .rev()
                        .enumerate()
                        .filter_map(|(k, x)| self.h.get(k * 3 + phase).map(|h| x * h))
                        .sum::<f32>();
            }
        }
    }
}

/// CPU gasta por esta thread até agora, em ns: o relógio da parede engana com a máquina
/// ocupada. Só Linux, só pra bancada.
#[cfg(test)]
pub(crate) fn cpu_ns() -> u64 {
    std::fs::read_to_string("/proc/thread-self/schedstat")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse().ok())
        .unwrap_or(0)
}

/// Tempo do modelo por quadro de 16 ms, pra bancada.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Default, Clone, Copy, Debug)]
pub struct Stats {
    pub frames: u64,
    pub total_ns: u64,
    pub worst_ns: u64,
    /// Vezes que a fila de saída secou. Tem que ser zero.
    pub dry: u64,
}

/// Uma instância do GTCRN em streaming, uma por cadeia de mic.
pub struct Gtcrn {
    state: TypedSimpleState,
    caches: [TValue; 3],
    down: Down,
    up: Up,
    window: [f32; N_FFT],
    forward: Arc<dyn RealToComplex<f32>>,
    inverse: Arc<dyn ComplexToReal<f32>>,
    /// Entrada a 16 kHz ainda sem quadro.
    pending: Vec<f32>,
    /// As últimas `N_FFT` amostras de entrada.
    window_in: [f32; N_FFT],
    /// Soma de janelas: o que ainda falta da metade seguinte.
    ola: [f32; N_FFT],
    /// Saída a 16 kHz pronta.
    ready: VecDeque<f32>,
    scratch16: Vec<f32>,
    out16: [f32; FRAME16],
    pub stats: Stats,
}

fn zeros(shape: &[usize]) -> TValue {
    Tensor::zero::<f32>(shape).expect("cache").into_tvalue()
}

impl Gtcrn {
    /// `model` vem de [`model`]. Estado zerado: serve pra primeira vez e pra voltar ao nível.
    pub fn new(model: &Model) -> Self {
        let mut planner = RealFftPlanner::<f32>::new();
        Gtcrn {
            state: model.spawn().expect("estado do modelo"),
            caches: [
                zeros(&[2, 1, 16, 16, 33]),
                zeros(&[2, 3, 1, 1, 16]),
                zeros(&[2, 1, 33, 16]),
            ],
            down: Down::new(),
            up: Up::new(),
            // Raiz da Hann periódica: a janela de análise e de síntese do treino.
            window: std::array::from_fn(|n| {
                (0.5 - 0.5 * (std::f32::consts::TAU * n as f32 / N_FFT as f32).cos()).sqrt()
            }),
            forward: planner.plan_fft_forward(N_FFT),
            inverse: planner.plan_fft_inverse(N_FFT),
            pending: Vec::with_capacity(2 * HOP),
            window_in: [0.0; N_FFT],
            ola: [0.0; N_FFT],
            ready: std::iter::repeat_n(0.0, PREFILL).collect(),
            scratch16: Vec::with_capacity(FRAME16),
            out16: [0.0; FRAME16],
            stats: Stats::default(),
        }
    }

    /// Um bloco de 10 ms a 48 kHz, na escala do `i16`. Devolve o bloco limpo, atrasado.
    pub fn process(&mut self, block: &[f32; FRAME]) -> [f32; FRAME] {
        self.scratch16.clear();
        self.down.process(block, &mut self.scratch16);
        self.pending.extend_from_slice(&self.scratch16);
        while self.pending.len() >= HOP {
            let mut hop = [0f32; HOP];
            hop.copy_from_slice(&self.pending[..HOP]);
            self.pending.drain(..HOP);
            self.frame(&hop);
        }
        for slot in self.out16.iter_mut() {
            // Fila seca não acontece (ver `PREFILL`); se acontecer, vira silêncio.
            *slot = self.ready.pop_front().unwrap_or_else(|| {
                self.stats.dry += 1;
                0.0
            });
        }
        let mut out = [0.0; FRAME];
        self.up.process(&self.out16, &mut out);
        out
    }

    /// Um passo de `HOP` amostras novas: janela, STFT, modelo, STFT inversa, soma.
    fn frame(&mut self, hop: &[f32; HOP]) {
        self.window_in.copy_within(HOP.., 0);
        self.window_in[N_FFT - HOP..].copy_from_slice(hop);
        let mut windowed: [f32; N_FFT] =
            std::array::from_fn(|n| self.window_in[n] * self.window[n] / 32768.0);
        let mut spec = [Complex::new(0.0f32, 0.0); BINS];
        self.forward.process(&mut windowed, &mut spec).expect("fft");
        // [1, 257, 1, 2]: parte real e imaginária de cada faixa.
        let mut mix = vec![0f32; BINS * 2];
        for (k, c) in spec.iter().enumerate() {
            mix[2 * k] = c.re;
            mix[2 * k + 1] = c.im;
        }
        let mix = Tensor::from_shape(&[1, BINS, 1, 2], &mix)
            .expect("mix")
            .into_tvalue();
        #[cfg(test)]
        let t0 = cpu_ns();
        let out = self
            .state
            .run(tvec![
                mix,
                self.caches[0].clone(),
                self.caches[1].clone(),
                self.caches[2].clone()
            ])
            .expect("quadro do modelo");
        self.stats.frames += 1;
        #[cfg(test)]
        {
            let ns = cpu_ns() - t0;
            self.stats.total_ns += ns;
            self.stats.worst_ns = self.stats.worst_ns.max(ns);
        }
        for (cache, new) in self.caches.iter_mut().zip(out.iter().skip(1)) {
            *cache = new.clone();
        }
        let enh: Vec<f32> = out[0]
            .to_plain_array_view::<f32>()
            .expect("saída")
            .iter()
            .copied()
            .collect();
        let mut spec_out = [Complex::new(0.0f32, 0.0); BINS];
        for (k, c) in spec_out.iter_mut().enumerate() {
            *c = Complex::new(enh[2 * k], enh[2 * k + 1]);
        }
        // A inversa exige DC e Nyquist reais.
        spec_out[0].im = 0.0;
        spec_out[BINS - 1].im = 0.0;
        let mut time = [0f32; N_FFT];
        self.inverse
            .process(&mut spec_out, &mut time)
            .expect("ifft");
        let scale = 32768.0 / N_FFT as f32;
        for ((ola, t), w) in self.ola.iter_mut().zip(&time).zip(&self.window) {
            *ola += t * w * scale;
        }
        self.ready.extend(&self.ola[..HOP]);
        self.ola.copy_within(HOP.., 0);
        self.ola[N_FFT - HOP..].fill(0.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(t: usize, hz: f32, amp: f32) -> [f32; FRAME] {
        std::array::from_fn(|i| {
            let x = (t * FRAME + i) as f32 / 48_000.0;
            amp * (x * hz * std::f32::consts::TAU).sin()
        })
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt()
    }

    #[test]
    fn reamostrador_ida_e_volta_conserva_um_tom_de_1_khz() {
        let (mut down, mut up) = (Down::new(), Up::new());
        let (mut out, mut input) = (vec![], vec![]);
        for t in 0..20 {
            let block = tone(t, 1000.0, 8000.0);
            let mut d = vec![];
            down.process(&block, &mut d);
            let mut u = [0.0; FRAME];
            up.process(&d, &mut u);
            input.extend(block);
            out.extend(u);
        }
        let tail = 3000..FRAME * 19;
        let err_at = |lag: usize| -> f32 {
            tail.clone()
                .map(|i| (out[i] - input[i - lag]).powi(2))
                .sum()
        };
        let best = (0..200usize)
            .min_by(|a, b| err_at(*a).total_cmp(&err_at(*b)))
            .unwrap();
        assert_eq!(best, 92, "atraso dos dois filtros: ~1,9 ms");
        let sig: f32 = tail.clone().map(|i| input[i - best].powi(2)).sum();
        assert!(
            err_at(best) / sig < 1e-3,
            "erro relativo {}",
            err_at(best) / sig
        );
    }

    #[test]
    fn reamostrador_corta_o_que_passa_de_8_khz() {
        let mut down = Down::new();
        let mut d = vec![];
        for t in 0..20 {
            down.process(&tone(t, 12_000.0, 8000.0), &mut d);
        }
        // 12 kHz a 16 kHz viraria 4 kHz: tem que ter sumido (-40 dB).
        assert!(rms(&d[200..]) < 8000.0 * 0.7 * 0.01, "{}", rms(&d[200..]));
    }

    #[test]
    fn fila_de_saida_nunca_seca_e_nao_cresce() {
        let mut g = Gtcrn::new(model_blocking());
        for t in 0..400 {
            g.process(&tone(t, 300.0, 3000.0));
            assert!(
                g.ready.len() < PREFILL + 2 * HOP,
                "cresce: {}",
                g.ready.len()
            );
        }
        assert_eq!(g.stats.dry, 0);
        // 400 blocos de 160 = 250 quadros de 256 e 1,5 de resto.
        assert_eq!(g.stats.frames, 400 * FRAME16 as u64 / HOP as u64);
    }

    #[test]
    fn modelo_derruba_ruido_e_nao_devolve_nan() {
        let mut g = Gtcrn::new(model_blocking());
        let mut seed = 12345u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0
        };
        let (mut last, mut in_rms) = ([0.0; FRAME], 0.0);
        for _ in 0..300 {
            let block: [f32; FRAME] = std::array::from_fn(|_| noise() * 1500.0);
            in_rms = rms(&block);
            last = g.process(&block);
        }
        assert!(last.iter().all(|s| s.is_finite()));
        assert!(rms(&last) < in_rms * 0.3, "{} contra {in_rms}", rms(&last));
    }

    #[test]
    fn instancia_nova_comeca_sem_estado_velho() {
        let model = model_blocking();
        let block = tone(0, 440.0, 4000.0);
        let run = || {
            let mut g = Gtcrn::new(model);
            (0..10).map(|_| g.process(&block)).collect::<Vec<_>>()
        };
        assert_eq!(run(), run());
    }

    #[test]
    fn enquadramento_conserva_a_forma_com_o_modelo_no_lugar_de_identidade() {
        // Sem modelo: analisa e sintetiza direto, pra provar que janela, STFT e soma
        // devolvem o que entrou, atrasado em N_FFT.
        let g = Gtcrn::new(model_blocking());
        let mut planner = RealFftPlanner::<f32>::new();
        let (fwd, inv) = (
            planner.plan_fft_forward(N_FFT),
            planner.plan_fft_inverse(N_FFT),
        );
        let input: Vec<f32> = (0..HOP * 12)
            .map(|n| 5000.0 * (n as f32 * 0.07).sin())
            .collect();
        let mut out: Vec<f32> = vec![];
        let mut win = [0f32; N_FFT];
        let mut ola = [0f32; N_FFT];
        for hop in input.chunks(HOP) {
            win.copy_within(HOP.., 0);
            win[N_FFT - HOP..].copy_from_slice(hop);
            let mut w: [f32; N_FFT] = std::array::from_fn(|n| win[n] * g.window[n]);
            let mut spec = [Complex::new(0.0, 0.0); BINS];
            fwd.process(&mut w, &mut spec).unwrap();
            spec[0].im = 0.0;
            spec[BINS - 1].im = 0.0;
            let mut time = [0f32; N_FFT];
            inv.process(&mut spec, &mut time).unwrap();
            for n in 0..N_FFT {
                ola[n] += time[n] * g.window[n] / N_FFT as f32;
            }
            out.extend(&ola[..HOP]);
            ola.copy_within(HOP.., 0);
            ola[N_FFT - HOP..].fill(0.0);
        }
        // A primeira metade emitida é de antes da entrada: a amostra n sai em n + HOP.
        for n in 2 * HOP..input.len() - HOP {
            assert!((out[n + HOP] - input[n]).abs() < 1.0, "{n}");
        }
    }
}
