//! Bancada da câmera própria: sala real, quadros sintéticos e um Chrome só olhando
//! (`ve.mjs`). Nunca abre câmera de verdade. Roda por `src/camera/bancada.sh`.
use std::{
    io::{BufRead, BufReader},
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

use livekit::{Room, RoomOptions};
use tokio::time::{sleep, timeout};

use super::*;
use crate::api::{Client, Secret};

fn var(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("faltou {name}"))
}

fn agora() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
}

/// Uma linha `AMOSTRA` do Chrome: hora, tamanhos dos `<video>` com imagem e o `inbound-rtp`.
struct Amostra {
    t: u128,
    videos: Vec<(u32, u32)>,
    recebe: String,
}

fn amostra(linha: &str) -> Option<Amostra> {
    let resto = linha.strip_prefix("AMOSTRA t=")?;
    let (t, resto) = resto.split_once(" videos=")?;
    let (n, resto) = resto.split_once(' ').unwrap_or((resto, ""));
    let (lista, recebe) = resto.split_once("recebe=")?;
    let n: usize = n.parse().ok()?;
    let videos: Vec<(u32, u32)> = lista
        .split(',')
        .filter_map(|s| s.trim().split_once('x'))
        .filter_map(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
        .collect();
    assert_eq!(videos.len(), n, "linha torta: {linha}");
    Some(Amostra {
        t: t.parse().ok()?,
        videos,
        recebe: recebe.trim().to_owned(),
    })
}

async fn estado(rx: &mut UnboundedReceiver<State>) -> State {
    timeout(Duration::from_secs(20), rx.recv())
        .await
        .expect("estado não veio")
        .expect("ator acabou")
}

/// Liga a câmera (sintética) numa sala real, confere no Chrome que a faixa chega em 16:9 com a
/// camada grande, troca o fundo com ela ligada, desliga e confere que a faixa some. Precisa
/// do `npm run dev` do site; as variáveis são as do `share/bancada.sh`, mais `OUT`.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn bancada_camera_propria() {
    let base = var("CONCORD_URL");
    let senha = Secret(var("CONCORD_PASS"));
    let cookie = Client::new(&base, None)
        .login(&var("CONCORD_USER"), &senha)
        .await
        .expect("login");
    let client = Client::new(&base, Some(cookie));
    let details = client
        .connection_details(&var("CONCORD_ROOM"), "bancada-camera-propria")
        .await
        .expect("token");
    let mut options = RoomOptions::default();
    options.auto_subscribe = false;
    let (room, mut events) =
        Room::connect(&details.server_url, &details.participant_token, options)
            .await
            .expect("sala");
    tokio::spawn(async move { while events.recv().await.is_some() {} });
    let me = room.local_participant();

    let (cmds, rx) = mpsc::unbounded_channel();
    let (states, mut estados) = mpsc::unbounded_channel();
    let (_room, room_rx) = watch::channel(Some(me.clone()));
    tokio::spawn(run(rx, room_rx, synthetic, Preview::default(), move |s| {
        let _ = states.send(s);
    }));

    let mut chrome = Command::new("node")
        .arg("src/camera/ve.mjs")
        .env("DURACAO_MS", "30000")
        .stdout(Stdio::piped())
        .spawn()
        .expect("node");
    let linhas = BufReader::new(chrome.stdout.take().unwrap());
    let (tx, mut lidas) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        for linha in linhas.lines().map_while(Result::ok) {
            println!("{linha}");
            let _ = tx.send(linha);
        }
    });
    timeout(Duration::from_secs(60), async {
        while let Some(l) = lidas.recv().await {
            if l == "NA SALA" {
                return;
            }
        }
        panic!("o Chrome acabou sem entrar na sala");
    })
    .await
    .expect("o Chrome não entrou");

    cmds.send(Cmd::Start(None, Background::Nenhum)).unwrap();
    assert_eq!(estado(&mut estados).await, State::Starting);
    assert_eq!(estado(&mut estados).await, State::On);
    let ligou = agora();
    println!("PUBLICADA a {ligou}");
    let camera = me
        .track_publications()
        .into_values()
        .find(|p| p.source() == TrackSource::Camera)
        .expect("publicação de câmera");
    println!(
        "PUBLICACAO simulcast={} {}x{} {}",
        camera.simulcasted(),
        camera.dimension().0,
        camera.dimension().1,
        camera.mime_type()
    );
    assert!(camera.simulcasted(), "sem as camadas do site");
    sleep(Duration::from_secs(8)).await;
    cmds.send(Cmd::Background(Background::Desfoque)).unwrap();
    sleep(Duration::from_secs(5)).await;
    let desligou = agora();
    cmds.send(Cmd::Stop).unwrap();
    assert_eq!(estado(&mut estados).await, State::Off);
    assert!(
        !me.track_publications()
            .into_values()
            .any(|p| p.source() == TrackSource::Camera),
        "a câmera continua publicada depois do Stop"
    );
    println!("DESPUBLICADA a {desligou}");
    let _ = chrome.wait();
    let _ = room.close().await;

    let mut todas = Vec::new();
    while let Ok(l) = lidas.try_recv() {
        todas.extend(amostra(&l));
    }
    let no_ar: Vec<_> = todas
        .iter()
        .filter(|a| a.t > ligou + 3000 && a.t < desligou)
        .collect();
    let depois: Vec<_> = todas.iter().filter(|a| a.t > desligou + 5000).collect();
    let maior = no_ar
        .iter()
        .flat_map(|a| a.videos.iter())
        .max_by_key(|(w, _)| *w)
        .copied();
    println!(
        "NO AR: {} amostras, maior faixa {maior:?}, ex.: {:?}",
        no_ar.len(),
        no_ar.last().map(|a| a.recebe.as_str())
    );
    println!(
        "DEPOIS: {} amostras, com vídeo: {}",
        depois.len(),
        depois.iter().filter(|a| !a.videos.is_empty()).count()
    );
    let (w, h) = maior.expect("o Chrome não recebeu a câmera");
    assert!(w >= 960, "faixa pequena demais: {w}x{h}");
    assert!(
        (f64::from(w) / f64::from(h) - 16.0 / 9.0).abs() < 0.02,
        "fora de 16:9: {w}x{h}"
    );
    assert!(depois.len() >= 3, "poucas amostras depois do Stop");
    assert!(
        depois.iter().all(|a| a.videos.is_empty()),
        "a faixa não saiu do Chrome"
    );
}
