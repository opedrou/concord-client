//! Quadro da câmera em RGBA e o fundo: segmentação de pessoa (modelo selfie do MediaPipe, em
//! ONNX, rodando no `tract`) e a composição com desfoque ou imagem.
use std::{borrow::Cow, sync::Arc};

use image::{DynamicImage, RgbaImage, imageops};
use nokhwa::utils::FrameFormat;
use tract_onnx::prelude::*;

use super::Background;

/// Tamanho que o modelo lê e devolve.
pub const MASK_W: usize = 256;
pub const MASK_H: usize = 144;

const MODEL: &[u8] = include_bytes!("../../assets/camera/selfie_landscape.onnx");
const MESA: &[u8] = include_bytes!("../../assets/camera/mesa.jpg");
const NATUREZA: &[u8] = include_bytes!("../../assets/camera/natureza.jpg");

/// Quadro cru da câmera, RGBA, sem fila: a thread de captura é dona dele.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

fn clamp8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

/// BT.601, faixa limitada, em inteiros.
fn yuv(y: u8, u: u8, v: u8, out: &mut [u8]) {
    let c = (i32::from(y) - 16) * 298;
    let (d, e) = (i32::from(u) - 128, i32::from(v) - 128);
    out[0] = clamp8((c + 409 * e + 128) >> 8);
    out[1] = clamp8((c - 100 * d - 208 * e + 128) >> 8);
    out[2] = clamp8((c + 516 * d + 128) >> 8);
    out[3] = 255;
}

/// Converte o que a câmera entrega pra RGBA. `None`: formato que não conhecemos, ou quadro
/// cortado (comum no primeiro quadro de algumas câmeras).
pub fn to_rgba(format: FrameFormat, width: u32, height: u32, raw: &[u8]) -> Option<Frame> {
    let (w, h) = (width as usize, height as usize);
    let mut rgba = vec![255u8; w * h * 4];
    match format {
        FrameFormat::MJPEG => {
            let image = image::load_from_memory_with_format(raw, image::ImageFormat::Jpeg).ok()?;
            let image = image.into_rgba8();
            return Some(Frame {
                width: image.width(),
                height: image.height(),
                rgba: image.into_raw(),
            });
        }
        FrameFormat::YUYV => {
            if raw.len() < w * h * 2 {
                return None;
            }
            for (px, src) in rgba.chunks_exact_mut(8).zip(raw.chunks_exact(4)) {
                yuv(src[0], src[1], src[3], &mut px[..4]);
                yuv(src[2], src[1], src[3], &mut px[4..]);
            }
        }
        FrameFormat::NV12 => {
            if raw.len() < w * h * 3 / 2 {
                return None;
            }
            let (luma, chroma) = raw.split_at(w * h);
            for y in 0..h {
                for x in 0..w {
                    let c = (y / 2) * w + x / 2 * 2;
                    yuv(
                        luma[y * w + x],
                        chroma[c],
                        chroma[c + 1],
                        &mut rgba[(y * w + x) * 4..][..4],
                    );
                }
            }
        }
        FrameFormat::RAWRGB | FrameFormat::RAWBGR => {
            if raw.len() < w * h * 3 {
                return None;
            }
            let swap = format == FrameFormat::RAWBGR;
            for (px, src) in rgba.chunks_exact_mut(4).zip(raw.chunks_exact(3)) {
                let (r, b) = if swap { (2, 0) } else { (0, 2) };
                px[..3].copy_from_slice(&[src[r], src[1], src[b]]);
            }
        }
        FrameFormat::GRAY => {
            if raw.len() < w * h {
                return None;
            }
            for (px, g) in rgba.chunks_exact_mut(4).zip(raw) {
                px[..3].fill(*g);
            }
        }
    }
    Some(Frame {
        width,
        height,
        rgba,
    })
}

/// Reduz por média de amostras de cada célula (no máximo 4x4 por célula, que basta pro
/// modelo e pro desfoque). RGBA.
pub fn shrink(src: &[u8], w: usize, h: usize, tw: usize, th: usize) -> Vec<u8> {
    let mut out = vec![0u8; tw * th * 4];
    for ty in 0..th {
        let (y0, y1) = (ty * h / th, ((ty + 1) * h / th).max(ty * h / th + 1));
        let sy = ((y1 - y0) / 4).max(1);
        for tx in 0..tw {
            let (x0, x1) = (tx * w / tw, ((tx + 1) * w / tw).max(tx * w / tw + 1));
            let sx = ((x1 - x0) / 4).max(1);
            let (mut sum, mut n) = ([0u32; 4], 0u32);
            for y in (y0..y1).step_by(sy) {
                for x in (x0..x1).step_by(sx) {
                    let p = &src[(y * w + x) * 4..][..4];
                    (0..4).for_each(|i| sum[i] += u32::from(p[i]));
                    n += 1;
                }
            }
            let o = &mut out[(ty * tw + tx) * 4..][..4];
            (0..4).for_each(|i| o[i] = (sum[i] / n.max(1)) as u8);
        }
    }
    out
}

/// Fundo borrado do próprio quadro: reduz, borra e volta ao tamanho. Borrar o pequeno custa
/// uma fração do grande, e o resultado é o mesmo a olho.
pub fn blurred(rgba: &[u8], w: usize, h: usize) -> Vec<u8> {
    let (sw, sh) = ((w / 8).max(2), (h / 8).max(2));
    let small = RgbaImage::from_raw(sw as u32, sh as u32, shrink(rgba, w, h, sw, sh))
        .unwrap_or_else(|| RgbaImage::new(sw as u32, sh as u32));
    let small = imageops::blur(&small, 1.5);
    upscale(small.as_raw(), sw, sh, w, h)
}

/// Amplia RGBA por interpolação linear, com os pesos em 1/256. O `imageops::resize` levava
/// uns 27 ms pra chegar a 1280x720, mais que um quadro inteiro a 30 fps.
pub fn upscale(src: &[u8], sw: usize, sh: usize, w: usize, h: usize) -> Vec<u8> {
    let axis = |n: usize, sn: usize| -> Vec<(usize, usize, u32)> {
        (0..n)
            .map(|i| {
                let f = ((i as f32 + 0.5) * sn as f32 / n as f32 - 0.5).clamp(0.0, sn as f32 - 1.0);
                let a = f as usize;
                (a, (a + 1).min(sn - 1), ((f - a as f32) * 256.0) as u32)
            })
            .collect()
    };
    let (ax, ay) = (axis(w, sw), axis(h, sh));
    let mut out = vec![0u8; w * h * 4];
    for (y, &(y0, y1, wy)) in ay.iter().enumerate() {
        let (r0, r1) = (&src[y0 * sw * 4..][..sw * 4], &src[y1 * sw * 4..][..sw * 4]);
        let row = &mut out[y * w * 4..][..w * 4];
        for (o, &(x0, x1, wx)) in row.chunks_exact_mut(4).zip(&ax) {
            for c in 0..4 {
                let lerp = |r: &[u8]| {
                    let (a, b) = (u32::from(r[x0 * 4 + c]), u32::from(r[x1 * 4 + c]));
                    a * (256 - wx) + b * wx
                };
                o[c] = ((lerp(r0) * (256 - wy) + lerp(r1) * wy) >> 16) as u8;
            }
        }
    }
    out
}

/// Imagem de fundo cortada pra cobrir `w` x `h`.
pub fn picture(bytes: &[u8], w: u32, h: u32) -> Vec<u8> {
    let image = image::load_from_memory(bytes).unwrap_or_else(|_| DynamicImage::new_rgba8(w, h));
    image
        .resize_to_fill(w, h, imageops::FilterType::Triangle)
        .into_rgba8()
        .into_raw()
}

/// Mistura `back` por baixo da pessoa. `mask` é a probabilidade de pessoa em
/// [`MASK_W`] x [`MASK_H`], ampliada com interpolação linear.
pub fn composite(frame: &mut [u8], w: usize, h: usize, mask: &[f32], back: &[u8]) {
    let ax: Vec<(usize, usize, f32)> = (0..w)
        .map(|x| {
            let f =
                ((x as f32 + 0.5) * MASK_W as f32 / w as f32 - 0.5).clamp(0.0, MASK_W as f32 - 1.0);
            let i = f as usize;
            (i, (i + 1).min(MASK_W - 1), f - i as f32)
        })
        .collect();
    for y in 0..h {
        let f = ((y as f32 + 0.5) * MASK_H as f32 / h as f32 - 0.5).clamp(0.0, MASK_H as f32 - 1.0);
        let (y0, wy) = (f as usize, f - f.floor());
        let y1 = (y0 + 1).min(MASK_H - 1);
        let (r0, r1) = (
            &mask[y0 * MASK_W..][..MASK_W],
            &mask[y1 * MASK_W..][..MASK_W],
        );
        for (x, &(x0, x1, wx)) in ax.iter().enumerate() {
            let top = r0[x0] + (r0[x1] - r0[x0]) * wx;
            let bottom = r1[x0] + (r1[x1] - r1[x0]) * wx;
            let a = (top + (bottom - top) * wy).clamp(0.0, 1.0);
            let a = (a * 256.0) as u32;
            if a >= 256 {
                continue;
            }
            let at = (y * w + x) * 4;
            for c in 0..3 {
                let (f, b) = (u32::from(frame[at + c]), u32::from(back[at + c]));
                frame[at + c] = ((f * a + b * (256 - a)) >> 8) as u8;
            }
        }
    }
}

/// O modelo selfie. Entrada RGB em `[0, 1]`, NCHW, 1x3x144x256; saída, a probabilidade de
/// pessoa por pixel.
pub struct Segmenter(Arc<TypedRunnableModel>);

impl Segmenter {
    pub fn new() -> Result<Self, String> {
        let load = || -> TractResult<_> {
            tract_onnx::onnx()
                .with_ignore_value_info(true)
                .model_for_read(&mut &MODEL[..])?
                .with_input_fact(0, f32::fact([1, 3, MASK_H, MASK_W]).into())?
                .into_optimized()?
                .into_runnable()
        };
        load().map(Self).map_err(|e| format!("{e:#}"))
    }

    /// `small` é o quadro já em [`MASK_W`] x [`MASK_H`], RGBA.
    pub fn mask(&self, small: &[u8]) -> Option<Vec<f32>> {
        let input = tract_ndarray::Array4::from_shape_fn((1, 3, MASK_H, MASK_W), |(_, c, y, x)| {
            f32::from(small[(y * MASK_W + x) * 4 + c]) / 255.0
        });
        let out = self.0.run(tvec!(input.into_tensor().into())).ok()?;
        let view = out[0].to_plain_array_view::<f32>().ok()?;
        let data: Vec<f32> = view.iter().copied().collect();
        (data.len() == MASK_W * MASK_H).then_some(data)
    }
}

/// Contraste da máscara: o modelo devolve rampas macias na borda, e abaixo de 0,35 ainda é
/// fundo. Entre 0,35 e 0,65 vira a transição.
pub fn sharpen(p: f32) -> f32 {
    ((p - 0.35) / 0.3).clamp(0.0, 1.0)
}

/// Estado do fundo numa thread de captura: o modelo (carregado na primeira vez que o fundo
/// liga), a última máscara e o fundo de imagem já no tamanho do quadro.
#[derive(Default)]
pub struct Effects {
    segmenter: Option<Segmenter>,
    failed: bool,
    mask: Vec<f32>,
    count: u64,
    picture: Option<(Background, u32, u32, Vec<u8>)>,
}

/// A máscara roda a cada [`EVERY`] quadros: a pessoa mexe pouco em 33 ms, e o modelo é o
/// maior custo do fundo.
const EVERY: u64 = 2;

impl Effects {
    pub fn apply(&mut self, background: Background, frame: &mut Frame) {
        if background == Background::Nenhum || self.failed {
            return;
        }
        if self.segmenter.is_none() {
            match Segmenter::new() {
                Ok(s) => self.segmenter = Some(s),
                Err(e) => {
                    self.failed = true;
                    log!("câmera: o modelo de fundo não carregou: {e}");
                    return;
                }
            }
        }
        let (w, h) = (frame.width as usize, frame.height as usize);
        let fresh = self.count.is_multiple_of(EVERY) || self.mask.is_empty();
        self.count += 1;
        if fresh {
            let small = shrink(&frame.rgba, w, h, MASK_W, MASK_H);
            let Some(new) = self.segmenter.as_ref().and_then(|s| s.mask(&small)) else {
                return;
            };
            // Mistura com a anterior: a borda não pisca de um quadro pro outro.
            if self.mask.len() == new.len() {
                self.mask
                    .iter_mut()
                    .zip(&new)
                    .for_each(|(old, new)| *old = (*old + sharpen(*new)) / 2.0);
            } else {
                self.mask = new.into_iter().map(sharpen).collect();
            }
        }
        let back: Cow<[u8]> = match background {
            Background::Desfoque => Cow::Owned(blurred(&frame.rgba, w, h)),
            Background::Mesa | Background::Natureza => {
                let stale = self.picture.as_ref().is_none_or(|(b, pw, ph, _)| {
                    *b != background || *pw != frame.width || *ph != frame.height
                });
                if stale {
                    let bytes = if background == Background::Mesa {
                        MESA
                    } else {
                        NATUREZA
                    };
                    self.picture = Some((
                        background,
                        frame.width,
                        frame.height,
                        picture(bytes, frame.width, frame.height),
                    ));
                }
                Cow::Borrowed(self.picture.as_ref().map_or(&[][..], |p| &p.3))
            }
            Background::Nenhum => return,
        };
        composite(&mut frame.rgba, w, h, &self.mask, &back);
    }
}

#[cfg(test)]
#[path = "fx_tests.rs"]
mod tests;
