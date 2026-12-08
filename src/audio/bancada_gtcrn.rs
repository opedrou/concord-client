//! Bancada do GTCRN contra o RNNoise, por `src/audio/bancada.sh bancada_gtcrn`.
use super::*;

/// Ruído que lembra sala de verdade: branco mais um ronco grave e um zumbido de 120 Hz.
fn ruido_de_sala(dado: &mut Dado, secs: f32, db: f32) -> Vec<f32> {
    let branco = dado.ruido(secs, db);
    let (mut grave, mut fase) = (0f32, 0f32);
    let pcm: Vec<f32> = branco
        .iter()
        .map(|b| {
            grave += 0.02 * (b - grave);
            fase += std::f32::consts::TAU * 120.0 / RATE as f32;
            b * 0.6 + grave * 6.0 + fase.sin() * amp(db - 6.0)
        })
        .collect();
    // Escala pro RMS pedido, o que a soma acima não garante.
    let rms = (pcm.iter().map(|s| s * s).sum::<f32>() / pcm.len() as f32).sqrt();
    pcm.iter().map(|s| s * amp(db) / rms).collect()
}

/// Energia média, em dBFS, dos blocos do `entered` que o gabarito marca como fala e como
/// pausa, já deslocados pelo atraso da cadeia.
fn nivel_por_trecho(gabarito: &[f32], trace: &[mic::Traced], atraso: isize) -> (f32, f32) {
    let desvio = atraso / FRAME as isize;
    let (mut fala, mut pausa) = ((0f64, 0usize), (0f64, 0usize));
    // Pula os 3 s de aquecimento do gate e do RNNoise.
    for (i, b) in gabarito.as_chunks::<FRAME>().0.iter().enumerate().skip(300) {
        let Some(t) = usize::try_from(i as isize + desvio)
            .ok()
            .and_then(|k| trace.get(k))
        else {
            continue;
        };
        let p = t
            .entered
            .iter()
            .map(|s| (*s as f64 / 32768.0).powi(2))
            .sum::<f64>()
            / FRAME as f64;
        let slot = if block_db(b) >= COM_FALA_DB {
            &mut fala
        } else {
            &mut pausa
        };
        slot.0 += p;
        slot.1 += 1;
    }
    let db = |(sum, n): (f64, usize)| 10.0 * (sum / n.max(1) as f64).max(1e-12).log10() as f32;
    (db(fala), db(pausa))
}

/// Piso (percentil 10) e fala (percentil 90) do nível dos blocos do `entered`, em dBFS. Não
/// depende de alinhar o sinal com o que entrou, que a bancada com PipeWire não garante com a
/// máquina ocupada: a fala tem pausa, então o piso é o ruído.
fn piso_e_fala(trace: &[mic::Traced]) -> (f32, f32) {
    let mut db: Vec<f32> = trace
        .iter()
        .skip(300)
        .map(|t| {
            let p = t
                .entered
                .iter()
                .map(|s| (*s as f32 / 32768.0).powi(2))
                .sum::<f32>()
                / FRAME as f32;
            10.0 * p.max(1e-12).log10()
        })
        .collect();
    db.sort_by(f32::total_cmp);
    (db[db.len() / 10], db[db.len() * 9 / 10])
}

/// GTCRN contra RNNoise: voz TTS com ruído de sala somado, nos dois níveis e sem redução.
/// Mede o RMS do trecho só-ruído e do trecho com fala, e a topologia do mic.
#[test]
#[ignore = "precisa do PipeWire próprio: src/audio/bancada.sh"]
fn bancada_gtcrn() {
    let _rig = Rig::new();
    let mut dado = Dado(0x1234_5678);
    let silencio = vec![0.0; RATE as usize * SOBRA as usize];
    let fala: Vec<f32> = silencio
        .iter()
        .copied()
        .chain(voz_de(&[
            "Portuguese_stable",
            "local_Portuguese",
            "Portuguese_expressive",
        ]))
        .collect();
    let segundos = fala.len() as f32 / RATE as f32;
    // O modelo carrega em outra thread: espera, pro nível valer desde o primeiro bloco.
    crate::audio::gtcrn::model_blocking();
    for (nome, ruido_db) in [("sala -40", -40.0)] {
        let sinal = Sinal {
            nome: "gtcrn",
            pcm: soma(&fala, 1.0, &ruido_de_sala(&mut dado, segundos, ruido_db)),
            gabarito: Some(fala.clone()),
        };
        let mut ref_off = (0.0, 0.0);
        for noise in [NoiseLevel::Off, NoiseLevel::Rnnoise, NoiseLevel::Gtcrn] {
            let trace = escuta(
                &sinal,
                AudioPrefs {
                    mic_gain: MicGain::Manual(0.0),
                    sensitivity: MANUAL,
                    ..prefs(noise)
                },
            );
            let (piso, topo) = piso_e_fala(&trace);
            if noise == NoiseLevel::Off {
                ref_off = (topo, piso);
            }
            println!(
                "GTCRN | {nome} | {noise:?} | fala (p90) {topo:6.1} dBFS ({:+.1} dB) | piso (p10) \
                 {piso:6.1} dBFS ({:+.1} dB) | fala menos piso {:.1} dB",
                topo - ref_off.0,
                piso - ref_off.1,
                topo - piso,
            );
        }
    }
    println!("{}", topologia_do_mic());
}

/// `pw-link -l` com o motor de pé: o mic aberto tem que ser só o `BancadaMic`.
fn topologia_do_mic() -> String {
    let (engine, _mic) = Engine::start(prefs(NoiseLevel::Gtcrn)).expect("start");
    engine.set_mic_muted(false);
    thread::sleep(Duration::from_millis(800));
    let links = Command::new("pw-link").arg("-l").output().expect("pw-link");
    let links = String::from_utf8_lossy(&links.stdout).into_owned();
    drop(engine);
    for linha in links.lines() {
        assert!(
            !linha.contains("alsa_") && !linha.contains("bluez"),
            "dispositivo real na topologia: {linha}"
        );
    }
    assert!(
        links.contains("bancada_mic"),
        "o mic da bancada não está ligado:\n{links}"
    );
    format!("TOPOLOGIA com GTCRN:\n{links}")
}

/// Custo da cadeia do mic por bloco de 10 ms em cada nível. O orçamento é 10 000 us.
#[test]
#[ignore = "mede CPU, sem áudio: cargo test bancada_custo_gtcrn -- --ignored --nocapture"]
fn bancada_custo_gtcrn() {
    let mut dado = Dado(7);
    let pcm = soma(
        &voz_de(&["Portuguese_stable"]),
        1.0,
        &ruido_de_sala(&mut dado, 16.0, -40.0),
    );
    crate::audio::gtcrn::model_blocking();
    for noise in [NoiseLevel::Off, NoiseLevel::Rnnoise, NoiseLevel::Gtcrn] {
        let mut chain = mic::MicChain::new(noise, MANUAL, MicGain::Auto, Meter::new());
        chain.muted = false;
        let mut tempos = vec![];
        for (n, bloco) in pcm.as_chunks::<FRAME>().0.iter().enumerate() {
            let mut b: [i16; FRAME] = std::array::from_fn(|i| (bloco[i] * 32768.0) as i16);
            let t0 = crate::audio::gtcrn::cpu_ns();
            chain.reverse(&mut [0; FRAME]);
            chain.process(&mut b);
            if n > 50 {
                tempos.push((crate::audio::gtcrn::cpu_ns() - t0) / 1000);
            }
        }
        tempos.sort_unstable();
        let media = tempos.iter().sum::<u64>() / tempos.len() as u64;
        println!(
            "CUSTO {noise:?}: CPU por bloco de 10 ms, média {media} us, p99 {} us, pior {} us \
             ({} blocos)",
            tempos[tempos.len() * 99 / 100],
            tempos.last().unwrap(),
            tempos.len()
        );
        if let Some(stats) = chain.gtcrn_stats() {
            println!(
                "CUSTO modelo (CPU) por quadro de 16 ms: média {} us, pior {} us ({} quadros)",
                stats.total_ns / stats.frames.max(1) / 1000,
                stats.worst_ns / 1000,
                stats.frames
            );
        }
    }
}

/// O mesmo placar sem servidor de áudio, em tempo de bloco e sem perder bloco: a bancada
/// com PipeWire fica sujeita ao tanto que a máquina está ocupada.
#[test]
#[ignore = "sem áudio: cargo test bancada_gtcrn_offline -- --ignored --nocapture"]
fn bancada_gtcrn_offline() {
    let mut dado = Dado(0x1234_5678);
    let fala: Vec<f32> = vec![0.0; RATE as usize * SOBRA as usize]
        .into_iter()
        .chain(voz_de(&[
            "Portuguese_stable",
            "local_Portuguese",
            "podcast_pizza",
        ]))
        .collect();
    let segundos = fala.len() as f32 / RATE as f32;
    crate::audio::gtcrn::model_blocking();
    for ruido_db in [-50.0, -42.0, -34.0, -26.0] {
        let pcm = soma(&fala, 1.0, &ruido_de_sala(&mut dado, segundos, ruido_db));
        let mut ref_off = (0.0, 0.0);
        for noise in [NoiseLevel::Off, NoiseLevel::Rnnoise, NoiseLevel::Gtcrn] {
            let mut chain = mic::MicChain::new(noise, MANUAL, MicGain::Manual(0.0), Meter::new());
            chain.muted = false;
            mic::TRACE.lock().unwrap().clear();
            for bloco in pcm.as_chunks::<FRAME>().0 {
                let mut b: [i16; FRAME] = std::array::from_fn(|i| (bloco[i] * 32768.0) as i16);
                chain.reverse(&mut [0; FRAME]);
                chain.process(&mut b);
            }
            let trace = std::mem::take(&mut *mic::TRACE.lock().unwrap());
            let lag = atraso(&fala, &trace);
            let (fala_db, pausa_db) = nivel_por_trecho(&fala, &trace, lag);
            if noise == NoiseLevel::Off {
                ref_off = (fala_db, pausa_db);
            }
            println!(
                "GTCRN-OFFLINE | ruído {ruido_db} | {noise:?} | fala {fala_db:6.1} dBFS ({:+.1} dB) \
                 | só ruído {pausa_db:6.1} dBFS ({:+.1} dB) | fala menos ruído {:.1} dB | \
                 atraso medido {} ms",
                fala_db - ref_off.0,
                pausa_db - ref_off.1,
                fala_db - pausa_db,
                lag / (RATE as isize / 1000),
            );
        }
    }
}
