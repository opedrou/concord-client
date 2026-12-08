use super::*;

fn flat(w: usize, h: usize, rgb: [u8; 3]) -> Vec<u8> {
    (0..w * h)
        .flat_map(|_| [rgb[0], rgb[1], rgb[2], 255])
        .collect()
}

fn px(frame: &[u8], w: usize, x: usize, y: usize) -> [u8; 3] {
    let at = (y * w + x) * 4;
    [frame[at], frame[at + 1], frame[at + 2]]
}

/// Metade esquerda é pessoa, a direita é fundo: o fundo só aparece onde a máscara é zero.
#[test]
fn pessoa_fica_e_o_resto_vira_fundo() {
    let (w, h) = (128, 72);
    let mut frame = flat(w, h, [200, 10, 10]);
    let back = flat(w, h, [10, 10, 200]);
    let mask: Vec<f32> = (0..MASK_W * MASK_H)
        .map(|i| if i % MASK_W < MASK_W / 2 { 1.0 } else { 0.0 })
        .collect();
    composite(&mut frame, w, h, &mask, &back);
    assert_eq!(px(&frame, w, 4, 30), [200, 10, 10], "pessoa");
    assert_eq!(px(&frame, w, w - 5, 30), [10, 10, 200], "fundo");
}

#[test]
fn meio_da_mascara_mistura_os_dois() {
    let (w, h) = (64, 36);
    let mut frame = flat(w, h, [200, 0, 0]);
    let back = flat(w, h, [0, 0, 200]);
    composite(&mut frame, w, h, &vec![0.5; MASK_W * MASK_H], &back);
    let [r, _, b] = px(&frame, w, 10, 10);
    assert!(
        (95..=105).contains(&r) && (95..=105).contains(&b),
        "{r} {b}"
    );
}

/// Borda dura (preto e branco) vira rampa, e longe dela o liso fica como estava.
#[test]
fn desfoque_suaviza_a_borda_e_mantem_o_liso() {
    let (w, h) = (320, 180);
    let mut frame = flat(w, h, [0, 0, 0]);
    for y in 0..h {
        for x in w / 2..w {
            frame[(y * w + x) * 4..][..3].fill(255);
        }
    }
    let out = blurred(&frame, w, h);
    assert_eq!(out.len(), w * h * 4);
    assert!(px(&out, w, 8, 90)[0] < 12, "preto liso");
    assert!(px(&out, w, w - 8, 90)[0] > 243, "branco liso");
    let borda = px(&out, w, w / 2, 90)[0];
    assert!(
        (60..=200).contains(&borda),
        "a borda devia estar no meio: {borda}"
    );
    let perto = px(&out, w, w / 2 - 6, 90)[0];
    assert!(perto > 0 && perto < borda, "rampa suave: {perto} < {borda}");
}

#[test]
fn reduzir_um_quadro_liso_mantem_a_cor() {
    let out = shrink(&flat(100, 50, [40, 80, 120]), 100, 50, 16, 9);
    assert!(out.chunks_exact(4).all(|p| p == [40, 80, 120, 255]));
}

#[test]
fn yuyv_e_nv12_cinza_viram_cinza() {
    // Y=126 com croma neutro é 128 em RGB.
    let cinza = |f: &Frame| {
        f.rgba
            .chunks_exact(4)
            .all(|p| p[..3].iter().all(|c| c.abs_diff(128) <= 2))
    };
    let yuyv = [126, 128, 126, 128].repeat(4);
    assert!(cinza(&to_rgba(FrameFormat::YUYV, 4, 2, &yuyv).unwrap()));
    let mut nv12 = vec![126u8; 8];
    nv12.extend([128, 128, 128, 128]);
    assert!(cinza(&to_rgba(FrameFormat::NV12, 4, 2, &nv12).unwrap()));
    assert!(
        to_rgba(FrameFormat::YUYV, 4, 2, &yuyv[..10]).is_none(),
        "quadro cortado"
    );
}

#[test]
fn mjpeg_decodifica_no_tamanho_do_quadro() {
    let mut jpeg = Vec::new();
    let pixels = vec![90u8; 32 * 18 * 3];
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .encode(&pixels, 32, 18, image::ExtendedColorType::Rgb8)
        .unwrap();
    let f = to_rgba(FrameFormat::MJPEG, 32, 18, &jpeg).unwrap();
    assert_eq!((f.width, f.height, f.rgba.len()), (32, 18, 32 * 18 * 4));
    assert!(to_rgba(FrameFormat::MJPEG, 32, 18, b"lixo").is_none());
}

#[test]
fn imagens_de_fundo_cobrem_o_quadro() {
    for bytes in [MESA, NATUREZA] {
        let out = picture(bytes, 320, 180);
        assert_eq!(out.len(), 320 * 180 * 4);
        assert!(
            out.chunks_exact(4).any(|p| p[..3] != out[..3]),
            "imagem lisa?"
        );
    }
}

/// O modelo embutido carrega e responde no tamanho e na faixa certos. Numa paisagem sem
/// ninguém, quase nada é pessoa.
#[test]
fn modelo_carrega_e_acha_pouca_pessoa_numa_paisagem() {
    let seg = Segmenter::new().unwrap();
    let paisagem = picture(NATUREZA, MASK_W as u32, MASK_H as u32);
    let mask = seg.mask(&paisagem).expect("máscara");
    assert_eq!(mask.len(), MASK_W * MASK_H);
    assert!(mask.iter().all(|p| (0.0..=1.0).contains(p)));
    let media = mask.iter().sum::<f32>() / mask.len() as f32;
    assert!(media < 0.25, "paisagem com {media:.2} de pessoa");
}

#[test]
fn sem_fundo_o_quadro_nao_muda_e_com_fundo_mantem_o_tamanho() {
    let mut fx = Effects::default();
    let original = flat(256, 144, [90, 120, 60]);
    let mut frame = Frame {
        width: 256,
        height: 144,
        rgba: original.clone(),
    };
    fx.apply(Background::Nenhum, &mut frame);
    assert_eq!(frame.rgba, original);
    for fundo in [Background::Desfoque, Background::Mesa, Background::Natureza] {
        fx.apply(fundo, &mut frame);
        assert_eq!(
            (frame.width, frame.height, frame.rgba.len()),
            (256, 144, original.len())
        );
    }
}

/// Com uma foto de pessoa de verdade (`CAMERA_FOTO`, fora do repo): confere que a pessoa fica
/// e o fundo muda, e grava `snapshots/camera-fundo-*.png`. Rode:
/// `CAMERA_FOTO=/caminho/foto.png cargo test --release camera::fx -- --ignored foto`
#[test]
#[ignore]
fn foto_de_pessoa_fica_e_o_fundo_troca() {
    let foto = std::env::var("CAMERA_FOTO").expect("CAMERA_FOTO");
    let foto = image::open(foto)
        .unwrap()
        .resize_to_fill(1280, 720, imageops::FilterType::Triangle)
        .into_rgba8();
    std::fs::create_dir_all("snapshots").unwrap();
    for fundo in Background::ALL {
        let mut fx = Effects::default();
        let mut frame = Frame {
            width: 1280,
            height: 720,
            rgba: foto.as_raw().clone(),
        };
        // Dois quadros: o segundo já mistura com a máscara do primeiro.
        fx.apply(fundo, &mut frame);
        let inicio = std::time::Instant::now();
        frame.rgba.copy_from_slice(foto.as_raw());
        fx.apply(fundo, &mut frame);
        fx.apply(fundo, &mut frame);
        println!("{fundo}: {:?} por quadro", inicio.elapsed() / 2);
        let (rosto, canto) = (
            px(&frame.rgba, 1280, 640, 250),
            px(&frame.rgba, 1280, 1200, 100),
        );
        let (rosto0, canto0) = (
            px(foto.as_raw(), 1280, 640, 250),
            px(foto.as_raw(), 1280, 1200, 100),
        );
        assert_eq!(rosto, rosto0, "{fundo}: o rosto mudou");
        if fundo != Background::Nenhum {
            assert_ne!(canto, canto0, "{fundo}: o fundo ficou igual");
        }
        let saida = RgbaImage::from_raw(1280, 720, frame.rgba).unwrap();
        let nome = format!(
            "snapshots/camera-fundo-{}.png",
            fundo.label().to_lowercase()
        );
        saida.save(nome).unwrap();
    }
}

/// A ampliação do fundo borrado: cor chapada continua chapada, e entre dois pixels sai o
/// meio-termo, sem passar das pontas.
#[test]
fn ampliar_interpola_sem_estourar() {
    let chapado = upscale(&flat(4, 2, [10, 200, 30]), 4, 2, 40, 20);
    assert_eq!(chapado.len(), 40 * 20 * 4);
    assert!(chapado.chunks(4).all(|p| p == [10, 200, 30, 255]));

    let dois = [0, 0, 0, 255, 255, 255, 255, 255];
    let largo = upscale(&dois, 2, 1, 8, 1);
    let r: Vec<u8> = largo.chunks(4).map(|p| p[0]).collect();
    assert_eq!((r[0], r[7]), (0, 255), "pontas iguais às de origem: {r:?}");
    assert!(r.windows(2).all(|w| w[0] <= w[1]), "sobe sem voltar: {r:?}");
    // O meio cai entre o 3 e o 4, simétricos em volta de 127,5.
    assert!(
        (u32::from(r[3]) + u32::from(r[4])).abs_diff(255) <= 2,
        "meio: {r:?}"
    );
}

/// Custo por quadro de 1280x720 já aquecido (modelo carregado, máscara e imagem prontas),
/// com a máscara rodando a cada [`EVERY`] quadros como na câmera:
/// `cargo test --release camera::fx -- --ignored --nocapture custo_do_fundo`
#[test]
#[ignore]
fn custo_do_fundo_por_quadro() {
    let (w, h) = (1280usize, 720usize);
    let quadro: Vec<u8> = (0..w * h)
        .flat_map(|i| {
            let (x, y) = (i % w, i / w);
            [
                (x * 7 % 251) as u8,
                (y * 5 % 241) as u8,
                ((x + y) % 239) as u8,
                255,
            ]
        })
        .collect();
    for fundo in Background::ALL {
        let mut fx = Effects::default();
        let mut frame = Frame {
            width: w as u32,
            height: h as u32,
            rgba: quadro.clone(),
        };
        for _ in 0..4 {
            frame.rgba.copy_from_slice(&quadro);
            fx.apply(fundo, &mut frame);
        }
        let mut tempos = Vec::new();
        for _ in 0..30 {
            frame.rgba.copy_from_slice(&quadro);
            let inicio = std::time::Instant::now();
            fx.apply(fundo, &mut frame);
            tempos.push(inicio.elapsed());
        }
        let media = tempos.iter().sum::<std::time::Duration>() / tempos.len() as u32;
        let pior = tempos.iter().max().unwrap();
        println!("CUSTO {fundo}: média {media:?}, pior {pior:?} por quadro");
    }
}
