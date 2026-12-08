//! Soundboard: na call, o painel sobre o palco com os sons do servidor e o "Parar" pra todos, e
//! o aviso de quem tocou; nas configurações, subir, ouvir só pra si, renomear, cortar e apagar.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::widget::text::Wrapping;
use iced::widget::{
    Column, Row, button, column, container, operation, row, scrollable, slider, space, text,
    text_input,
};
use iced::{Alignment, Element, Length, Task};

use super::sidebar::{CLOSE, icon, tipped};
use super::stage::floating;
use super::theme::{self, edge, fg, fg2, idle, red};
use super::voice::ActiveCall;
use super::{Main, Msg as App, Probe};
use crate::api::{Client, Error, Sound, User};
use crate::audio::{self, Engine};
use crate::config::Config;
use crate::soundboard::{self, Cooldown};

/// Quanto o "fulano tocou" fica na tela, como no site.
pub(super) const NOTICE_FOR: Duration = Duration::from_millis(2500);
const WIDTH: f32 = 340.0;
const COLUMNS: usize = 3;
/// Altura de todo botão da grade: 8 + duas linhas de texto + 8. Com altura fixa, nome de uma
/// linha fica no meio e a fileira não sai torta ao lado de um de duas. Mais de duas é cortado.
const BUTTON: f32 = 50.0;
const SPACING: f32 = 6.0;
/// Fileiras visíveis antes de a grade rolar.
const ROWS: usize = 4;
/// Os formatos que o site aceita, no seletor de arquivo.
const FORMATS: crate::chat::Filter = ("Áudio", &["*.mp3", "*.ogg", "*.wav", "*.flac", "*.m4a"]);
/// Mesmo teto do upload de som no servidor.
const MAX_BYTES: u64 = 1024 * 1024;
/// Limite do nome do botão, o mesmo do servidor.
const MAX_NAME: usize = 40;
/// Menor pedaço que o corte deixa: menos que isso vira clique, não som.
const MIN_CUT: f32 = 0.05;
/// Barras da forma de onda e a altura dela.
const BARS: usize = 96;
const WAVE_H: f32 = 64.0;
const NAME_ID: &str = "som-nome";

#[derive(Clone, Debug)]
pub enum Msg {
    /// Botão da barra: abre o painel ou fecha, se já está aberto.
    Open,
    /// Lista do servidor, pela id da call que pediu.
    Listed(u64, Result<Vec<Sound>, String>),
    /// "Tentar de novo" da lista que não veio.
    Reload,
    /// Clique num som: toca pra todos e pra si.
    Play(Sound),
    /// "Parar": corta os sons de todo mundo.
    Stop,
    /// Som tocado por alguém da sala, pelo nome, que é a chave do volume.
    Heard(u64, String, Sound),
    /// Alguém apertou o "Parar".
    Stopped(u64),
    /// Som baixado e decodificado, pela chave do cache, com o ganho que ele vai tocar.
    Ready(u64, String, Result<Arc<[i16]>, String>, f32),
    /// Passou o tempo do aviso. O número separa este aviso de um mais novo.
    Expire(u64, u64),
}

/// Aba Soundboard das configurações.
#[derive(Clone, Debug)]
pub enum Lib {
    /// Abriu a aba, ou "Tentar de novo": busca a lista.
    Load,
    Loaded(Result<Vec<Sound>, String>),
    /// "Subir som": abre o seletor de arquivo.
    Upload,
    Picked(Option<PathBuf>),
    Uploaded(Result<Sound, Error>),
    /// Primeiro clique no "Apagar": só pergunta.
    Delete(i64),
    Cancel,
    Confirm(i64),
    Deleted(Result<(), Error>),
    /// "Ouvir": baixa o som, com o corte salvo, e toca só aqui.
    Preview(Sound),
    Previewed(Result<Arc<[i16]>, String>),
    /// "Parar" a prévia.
    StopPreview,
    /// "Renomear": troca o nome por um campo de texto.
    Rename(i64),
    RenameInput(String),
    RenameSave,
    RenameCancel,
    Renamed(Result<Sound, Error>),
    /// "Cortar": abre o editor e baixa o som inteiro.
    Trim(Sound),
    TrimLoaded(i64, Result<Arc<[i16]>, String>),
    TrimStart(f32),
    TrimEnd(f32),
    /// "Som inteiro": tira o corte da tela.
    TrimWhole,
    /// "Ouvir corte": o que está na tela, só aqui.
    TrimPreview,
    TrimSave,
    TrimClose,
    Trimmed(Result<Sound, Error>),
}

/// Editor de corte aberto: o som inteiro decodificado, a forma de onda e as duas pontas.
#[derive(Debug)]
pub(super) struct Trim {
    pub(super) sound: Sound,
    /// `None` enquanto baixa; o erro, se o arquivo não abriu.
    pub(super) pcm: Option<Result<Arc<[i16]>, String>>,
    pub(super) peaks: Vec<f32>,
    /// Segundos do arquivo inteiro.
    pub(super) length: f32,
    pub(super) start: f32,
    pub(super) end: f32,
    pub(super) saving: bool,
}

impl Trim {
    fn set_start(&mut self, v: f32) {
        self.start = v.clamp(0.0, (self.end - MIN_CUT).max(0.0));
    }

    fn set_end(&mut self, v: f32) {
        self.end = v.clamp((self.start + MIN_CUT).min(self.length), self.length);
    }
}

/// Altura de cada barra, de 0 a 1: o maior pico do trecho, na escala do som mais alto, pra
/// um som baixo também aparecer.
fn peaks(pcm: &[i16], bars: usize) -> Vec<f32> {
    let top = |chunk: &[i16]| chunk.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0) as f32;
    let raw: Vec<f32> = (0..bars)
        .map(|i| top(&pcm[pcm.len() * i / bars..pcm.len() * (i + 1) / bars]))
        .collect();
    let max = raw.iter().copied().fold(0.0, f32::max);
    raw.iter()
        .map(|p| if max > 0.0 { p / max } else { 0.0 })
        .collect()
}

/// O que o PATCH leva: fim colado no fim do arquivo vira `None` (toca até o fim), como o site.
fn cut(start: f32, end: f32, length: f32) -> (f64, Option<f64>) {
    let end = (end < length - 0.01).then(|| round(end));
    (round(start), end)
}

fn round(v: f32) -> f64 {
    (f64::from(v) * 1000.0).round() / 1000.0
}

/// O pedaço de `pcm` entre os dois tempos, em segundos.
fn slice(pcm: &[i16], start: f32, end: f32) -> Arc<[i16]> {
    let at = |t: f32| ((f64::from(t.max(0.0)) * f64::from(audio::RATE)) as usize).min(pcm.len());
    let (a, b) = (at(start), at(end));
    pcm[a..b.max(a)].into()
}

/// Mesma limpeza do servidor: uma linha, sem espaço sobrando, até 40 caracteres.
fn clean_name(raw: &str) -> String {
    let one = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    one.chars().take(MAX_NAME).collect()
}

/// "0,25 s", com vírgula.
fn secs(v: f32) -> String {
    format!("{v:.2} s").replace('.', ",")
}

/// Lista, envio e o "Apagar" que pergunta, da aba Soundboard.
#[derive(Debug, Default)]
pub struct Library {
    pub(super) list: Option<Result<Vec<Sound>, String>>,
    /// Escolhendo ou subindo um arquivo.
    pub(super) busy: bool,
    /// Último erro de subir ou apagar.
    pub(super) error: Option<String>,
    /// Som com o "Apagar" clicado uma vez.
    pub(super) confirm: Option<i64>,
    /// Som sendo renomeado e o texto do campo.
    pub(super) rename: Option<(i64, String)>,
    pub(super) trim: Option<Trim>,
}

#[derive(Debug, Default)]
pub struct Board {
    /// Painel aberto.
    pub open: bool,
    /// `None` enquanto carrega; a lista é buscada de novo a cada abertura.
    list: Option<Result<Vec<Sound>, String>>,
    /// Sons já baixados e cortados. Só na memória, e somem ao sair da call, como no site.
    pcm: HashMap<String, Arc<[i16]>>,
    cooldown: Cooldown,
    /// "Fulano tocou tal som", e o número do aviso.
    pub notice: Option<String>,
    seq: u64,
}

impl Board {
    fn notify(&mut self, line: String) -> u64 {
        self.notice = Some(line);
        self.seq += 1;
        self.seq
    }
}

/// O som pode ter o corte trocado no site sem mudar de arquivo: o corte entra na chave.
pub(super) fn key(sound: &Sound) -> String {
    format!("{}#{}-{:?}", sound.url, sound.trim_start, sound.trim_end)
}

/// Ganho final: o volume da soundboard de quem tocou, vezes o da soundboard, vezes o geral, até
/// 2. No próprio clique, o de quem tocou é o "Minha soundboard". Surdo dá zero, e aí o som nem
/// é baixado.
/// ponytail: o ganho é o da hora do toque, como no site; mexer no slider não muda o som que já
/// está tocando. Um ganho vivo no `Mixer` se isso incomodar.
pub fn gain(config: &Config, by: Option<&str>) -> f32 {
    if config.deafened {
        return 0.0;
    }
    let person = by.map_or(config.own_soundboard_volume, |b| {
        config.volume_of(&Config::soundboard_key(b))
    });
    let all = [person, config.soundboard_volume, config.master_volume];
    all.map(audio::gain).iter().product::<f32>().min(2.0)
}

pub fn action(msg: &Msg) -> Option<String> {
    match msg {
        Msg::Open => Some("clicou na soundboard".into()),
        Msg::Play(_) => Some("tocou um som da soundboard".into()),
        Msg::Stop => Some("parou os sons da soundboard".into()),
        _ => None,
    }
}

pub fn library_action(msg: &Lib) -> Option<String> {
    match msg {
        Lib::Upload => Some("clicou em subir som".into()),
        Lib::Confirm(id) => Some(format!("apagou o som {id}")),
        Lib::Preview(s) => Some(format!("ouviu o som {}", s.id)),
        Lib::RenameSave => Some("renomeou um som".into()),
        Lib::Trim(s) => Some(format!("abriu o corte do som {}", s.id)),
        Lib::TrimSave => Some("salvou o corte de um som".into()),
        _ => None,
    }
}

/// Apagar só aparece pra quem subiu o som e pra admin, como o servidor confere.
pub(super) fn can_delete(user: &User, sound: &Sound) -> bool {
    user.is_admin || sound.uploaded_by == Some(user.id)
}

/// Nome do botão: o do arquivo, sem a extensão.
pub(super) fn upload_name(path: &Path) -> String {
    path.file_stem()
        .map_or_else(|| "som".into(), |s| s.to_string_lossy().into_owned())
}

/// Nome e bytes de um arquivo de som. Passou do teto, nem lê.
fn read_sound(path: &Path) -> Result<(String, Vec<u8>), String> {
    let unreadable = |_| "Não foi possível ler o arquivo.".to_owned();
    if std::fs::metadata(path).map_err(unreadable)?.len() > MAX_BYTES {
        return Err("O som passa de 1 MB.".into());
    }
    let bytes = std::fs::read(path).map_err(unreadable)?;
    Ok((upload_name(path), bytes))
}

fn upload_error(e: Error) -> String {
    match e {
        Error::Server(413) => "O som passa de 1 MB.".into(),
        Error::Unsupported => "Formato não aceito: use mp3, ogg, wav, flac ou m4a.".into(),
        Error::Server(400) => "O arquivo está vazio.".into(),
        Error::Offline => "Sem conexão com o servidor. Tente de novo.".into(),
        _ => "Não foi possível subir o som. Tente de novo.".into(),
    }
}

pub fn library(m: &mut Main, config: &Config, msg: Lib) -> Task<App> {
    let client = m.client.clone();
    let lib = &mut m.library;
    let task = App::SoundLibrary;
    match msg {
        Lib::Load => {
            lib.list = None;
            lib.confirm = None;
            Task::future(async move {
                let result = client.sounds().await.map_err(|e| format!("{e:?}"));
                task(Lib::Loaded(result))
            })
        }
        Lib::Loaded(result) => {
            lib.list = Some(result);
            Task::none()
        }
        Lib::Upload => {
            if lib.busy {
                return Task::none();
            }
            (lib.busy, lib.error) = (true, None);
            Task::future(async move {
                task(Lib::Picked(
                    crate::chat::pick_file("Subir som", Some(FORMATS)).await,
                ))
            })
        }
        Lib::Picked(None) => {
            lib.busy = false;
            Task::none()
        }
        Lib::Picked(Some(path)) => {
            match read_sound(&path) {
                Ok((name, bytes)) => Task::future(async move {
                    task(Lib::Uploaded(client.upload_sound(&name, bytes).await))
                }),
                Err(e) => {
                    (lib.busy, lib.error) = (false, Some(e));
                    Task::none()
                }
            }
        }
        Lib::Uploaded(result) => {
            lib.busy = false;
            match result {
                Ok(_) => library(m, config, Lib::Load),
                Err(e) => {
                    lib.error = Some(upload_error(e));
                    Task::none()
                }
            }
        }
        Lib::Delete(id) => {
            (lib.confirm, lib.error) = (Some(id), None);
            Task::none()
        }
        Lib::Cancel => {
            lib.confirm = None;
            Task::none()
        }
        Lib::Confirm(id) => {
            lib.confirm = None;
            Task::future(async move { task(Lib::Deleted(client.delete_sound(id).await)) })
        }
        // Já apagado por outra pessoa também sai da lista.
        Lib::Deleted(Ok(()) | Err(Error::Server(404))) => library(m, config, Lib::Load),
        Lib::Deleted(Err(e)) => {
            lib.error = Some(match e {
                Error::Server(403) => "Só quem subiu o som ou um admin pode apagar.".into(),
                _ => "Não foi possível apagar o som. Tente de novo.".into(),
            });
            Task::none()
        }
        Lib::Preview(sound) => {
            lib.error = None;
            Task::future(async move { task(Lib::Previewed(fetch(&client, sound).await)) })
        }
        Lib::Previewed(Ok(pcm)) => {
            listen(m, config, pcm);
            Task::none()
        }
        Lib::Previewed(Err(e)) => {
            log!("soundboard: prévia não tocou: {e}");
            lib.error = Some("Não foi possível tocar o som.".into());
            Task::none()
        }
        Lib::StopPreview => {
            hush(m);
            Task::none()
        }
        Lib::Rename(id) => {
            let name = listed(lib, id).map(|s| s.name.clone()).unwrap_or_default();
            (lib.rename, lib.error) = (Some((id, name)), None);
            operation::focus(NAME_ID)
        }
        Lib::RenameInput(text) => {
            if let Some((_, name)) = &mut lib.rename {
                *name = text;
            }
            Task::none()
        }
        Lib::RenameCancel => {
            lib.rename = None;
            Task::none()
        }
        Lib::RenameSave => {
            let Some((id, raw)) = lib.rename.clone() else {
                return Task::none();
            };
            let name = clean_name(&raw);
            // Vazio ou igual: nada a mandar. O servidor recusa nome vazio.
            if name.is_empty() || listed(lib, id).is_none_or(|s| s.name == name) {
                lib.rename = None;
                return Task::none();
            }
            Task::future(async move {
                task(Lib::Renamed(
                    client.update_sound(id, Some(&name), None).await,
                ))
            })
        }
        Lib::Renamed(Ok(sound)) => {
            lib.rename = None;
            replace(lib, sound);
            Task::none()
        }
        Lib::Renamed(Err(e)) => {
            lib.error = Some(edit_error(e));
            Task::none()
        }
        Lib::Trim(sound) => {
            let (id, whole) = (
                sound.id,
                Sound {
                    trim_start: 0.0,
                    trim_end: None,
                    ..sound.clone()
                },
            );
            lib.error = None;
            lib.trim = Some(Trim {
                sound,
                pcm: None,
                peaks: Vec::new(),
                length: 0.0,
                start: 0.0,
                end: 0.0,
                saving: false,
            });
            hush(m);
            Task::future(async move { task(Lib::TrimLoaded(id, fetch(&client, whole).await)) })
        }
        Lib::TrimLoaded(id, result) => {
            let Some(t) = lib.trim.as_mut().filter(|t| t.sound.id == id) else {
                return Task::none();
            };
            if let Ok(pcm) = &result {
                t.length = pcm.len() as f32 / audio::RATE as f32;
                t.peaks = peaks(pcm, BARS);
                t.end = t.length;
                // Corte salvo além do fim do arquivo encolhe pro que existe.
                t.set_end(t.sound.trim_end.map_or(t.length, |e| e as f32));
                t.set_start(t.sound.trim_start as f32);
            }
            t.pcm = Some(result);
            Task::none()
        }
        Lib::TrimStart(v) => {
            if let Some(t) = &mut lib.trim {
                t.set_start(v);
            }
            Task::none()
        }
        Lib::TrimEnd(v) => {
            if let Some(t) = &mut lib.trim {
                t.set_end(v);
            }
            Task::none()
        }
        Lib::TrimWhole => {
            if let Some(t) = &mut lib.trim {
                (t.start, t.end) = (0.0, t.length);
            }
            Task::none()
        }
        Lib::TrimPreview => {
            let heard = match &lib.trim {
                Some(Trim {
                    pcm: Some(Ok(pcm)),
                    start,
                    end,
                    ..
                }) => slice(pcm, *start, *end),
                _ => return Task::none(),
            };
            hush(m);
            listen(m, config, heard);
            Task::none()
        }
        Lib::TrimSave => {
            let Some(t) = lib.trim.as_mut().filter(|t| !t.saving && t.pcm.is_some()) else {
                return Task::none();
            };
            t.saving = true;
            let (id, (start, end)) = (t.sound.id, cut(t.start, t.end, t.length));
            Task::future(async move {
                task(Lib::Trimmed(
                    client.update_sound(id, None, Some((start, end))).await,
                ))
            })
        }
        Lib::Trimmed(Ok(sound)) => {
            lib.trim = None;
            replace(lib, sound);
            hush(m);
            Task::none()
        }
        Lib::Trimmed(Err(e)) => {
            if let Some(t) = &mut lib.trim {
                t.saving = false;
            }
            lib.error = Some(edit_error(e));
            Task::none()
        }
        Lib::TrimClose => {
            lib.trim = None;
            hush(m);
            Task::none()
        }
    }
}

fn listed(lib: &Library, id: i64) -> Option<&Sound> {
    lib.list
        .as_ref()?
        .as_ref()
        .ok()?
        .iter()
        .find(|s| s.id == id)
}

/// Põe na lista o som que o servidor devolveu depois de renomear ou cortar.
fn replace(lib: &mut Library, sound: Sound) {
    if let Some(Ok(list)) = &mut lib.list
        && let Some(old) = list.iter_mut().find(|s| s.id == sound.id)
    {
        *old = sound;
    }
}

fn edit_error(e: Error) -> String {
    match e {
        Error::Server(403) => "Só quem subiu o som ou um admin pode editar.".into(),
        Error::Server(404) => "O som não existe mais.".into(),
        Error::Offline => "Sem conexão com o servidor. Tente de novo.".into(),
        _ => "Não foi possível salvar. Tente de novo.".into(),
    }
}

/// Motor aberto: o da call ou o de teste da aba Voz.
fn engine(m: &Main) -> Option<&Engine> {
    match (&m.call, &m.probe) {
        (Some(call), _) => call.engine.as_ref(),
        (None, Probe::On(engine, _)) => Some(engine),
        _ => None,
    }
}

#[cfg(test)]
thread_local! {
    /// Quantas amostras cada prévia tocou, no teste.
    pub(super) static HEARD: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Toca só nesta máquina, com o ganho 1: pelo motor aberto, ou abrindo só a saída. Nada
/// vai pela sala.
fn listen(m: &Main, config: &Config, pcm: Arc<[i16]>) {
    if cfg!(test) {
        #[cfg(test)]
        HEARD.with(|h| h.borrow_mut().push(pcm.len()));
        return;
    }
    match engine(m) {
        Some(engine) => engine.sound(pcm, 1.0),
        None => audio::preview_once(pcm, config.output.as_deref()),
    }
}

/// Para a prévia. Com o motor da call, corta também a soundboard que estiver tocando aqui.
fn hush(m: &Main) {
    audio::stop_preview();
    if let Some(engine) = engine(m) {
        engine.stop_sounds();
    }
}

pub fn update(m: &mut Main, config: &Config, msg: Msg) -> Task<App> {
    let me = m.user.username.clone();
    let client = m.client.clone();
    let Some(call) = m.call.as_mut() else {
        return Task::none();
    };
    let id = call.id;
    match msg {
        Msg::Open => {
            if std::mem::take(&mut call.board.open) {
                return Task::none();
            }
            // Um painel por vez.
            (call.volume_panel, call.share_panel, call.share_menu) = (None, false, false);
            call.people = None;
            call.talk.open = false;
            call.board.open = true;
            list(call, client)
        }
        Msg::Reload => list(call, client),
        Msg::Listed(from, result) => {
            if from == id {
                call.board.list = Some(result);
            }
            Task::none()
        }
        Msg::Play(sound) => {
            // O mesmo cooldown dos outros: ninguém ouve um som que os outros descartaram.
            if !call.board.cooldown.allow(&me, Instant::now()) {
                return Task::none();
            }
            if let Some(c) = &call.call {
                c.play_sound(&sound);
            }
            let seq = call.board.notify(format!("Você tocou {}", sound.name));
            Task::batch([
                play(call, client, &sound, gain(config, None)),
                expire(id, seq),
            ])
        }
        Msg::Heard(from, by, sound) => {
            if from != id || !call.board.cooldown.allow(&by, Instant::now()) {
                return Task::none();
            }
            // O aviso aparece mesmo com o volume dela em zero, como no site.
            let seq = call.board.notify(format!("{by} tocou {}", sound.name));
            Task::batch([
                play(call, client, &sound, gain(config, Some(&by))),
                expire(id, seq),
            ])
        }
        // Para aqui na hora, mesmo sem sala, como no site.
        Msg::Stop => {
            if let Some(c) = &call.call {
                c.stop_sounds();
            }
            silence(call);
            Task::none()
        }
        Msg::Stopped(from) => {
            if from == id {
                silence(call);
            }
            Task::none()
        }
        Msg::Ready(from, key, result, gain) => {
            match result {
                Ok(pcm) if from == id => {
                    if let Some(engine) = &call.engine {
                        engine.sound(pcm.clone(), gain);
                    }
                    call.board.pcm.insert(key, pcm);
                }
                Ok(_) => {}
                Err(e) => log!("soundboard: som não tocou: {e}"),
            }
            Task::none()
        }
        Msg::Expire(from, seq) => {
            if from == id && call.board.seq == seq {
                call.board.notice = None;
            }
            Task::none()
        }
    }
}

/// Corta os sons da soundboard daqui e tira o aviso.
fn silence(call: &mut ActiveCall) {
    if let Some(engine) = &call.engine {
        engine.stop_sounds();
    }
    call.board.notice = None;
}

/// Busca a lista de novo: quem subiu um som no site vê ele na próxima abertura.
fn list(call: &mut ActiveCall, client: Client) -> Task<App> {
    call.board.list = None;
    let id = call.id;
    Task::future(async move {
        let result = client.sounds().await.map_err(|e| format!("{e:?}"));
        App::Soundboard(Msg::Listed(id, result))
    })
}

/// Toca já baixado, ou baixa e decodifica fora da thread da interface. Ganho zero não toca
/// nem baixa.
fn play(call: &mut ActiveCall, client: Client, sound: &Sound, gain: f32) -> Task<App> {
    if gain <= 0.0 {
        return Task::none();
    }
    let key = key(sound);
    if let Some(pcm) = call.board.pcm.get(&key) {
        if let Some(engine) = &call.engine {
            engine.sound(pcm.clone(), gain);
        }
        return Task::none();
    }
    let (id, sound) = (call.id, sound.clone());
    Task::future(async move {
        let pcm = fetch(&client, sound).await;
        App::Soundboard(Msg::Ready(id, key, pcm, gain))
    })
}

/// O arquivo vem de outra pessoa: decodificar roda numa thread à parte, e um pânico do
/// decodificador vira erro em vez de derrubar o app.
async fn fetch(client: &Client, sound: Sound) -> Result<Arc<[i16]>, String> {
    let bytes = client
        .sound(&sound.url)
        .await
        .map_err(|e| format!("download: {e:?}"))?;
    tokio::task::spawn_blocking(move || soundboard::decode(bytes, sound.trim_start, sound.trim_end))
        .await
        .map_err(|e| format!("decodificador: {e}"))?
}

fn expire(id: u64, seq: u64) -> Task<App> {
    Task::future(async move {
        tokio::time::sleep(NOTICE_FOR).await;
        App::Soundboard(Msg::Expire(id, seq))
    })
}

/// "Fulano tocou tal som", acima da barra, com o painel fechado.
pub fn notice(call: &ActiveCall) -> Option<Element<'_, App>> {
    // Abre no mesmo lugar dos painéis acima da barra: com um aberto, cobriria o pé dele. O da
    // soundboard já mostra o aviso no rodapé.
    let panel = call.board.open || call.people.is_some() || call.talk.open;
    let line = call.board.notice.as_deref().filter(|_| !panel)?;
    Some(
        container(text(line).size(13.5).font(theme::SEMIBOLD).color(idle()))
            .padding([7, 14])
            .style(theme::tooltip)
            .into(),
    )
}

/// Painel aberto, ou nada.
pub fn card(call: &ActiveCall) -> Option<Element<'_, App>> {
    let board = &call.board;
    if !board.open {
        return None;
    }
    let stop = button(text("Parar").size(13).font(theme::SEMIBOLD))
        .padding([5, 12])
        .style(theme::danger)
        .on_press(App::Soundboard(Msg::Stop));
    let stop = tipped(stop.into(), "Parar o som que está tocando, pra todo mundo");
    let close = button(container(icon(CLOSE, 16.0, fg2())).center(28))
        .padding(0)
        .style(theme::ghost)
        .on_press(App::CloseVolume);
    let head = row![
        text("Soundboard")
            .size(14.4)
            .font(theme::SEMIBOLD)
            .width(Length::Fill),
        stop,
        close
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let hint = |line: &'static str| text(line).size(13).color(fg2()).into();
    let body: Element<'_, App> = match &board.list {
        None => hint("Carregando sons…"),
        Some(Err(_)) => {
            let retry = button(text("Tentar de novo").size(13).font(theme::SEMIBOLD))
                .padding([5, 12])
                .style(theme::outline)
                .on_press(App::Soundboard(Msg::Reload));
            row![
                text("Não foi possível carregar os sons.")
                    .size(13)
                    .color(red())
                    .width(Length::Fill),
                retry
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .into()
        }
        Some(Ok(list)) if list.is_empty() => {
            hint("Nenhum som ainda. Suba um em Configurações › Soundboard.")
        }
        Some(Ok(list)) => grid(list),
    };
    let foot: Element<'_, App> = match &board.notice {
        Some(line) => text(line).size(12.5).color(idle()).into(),
        None => space().into(),
    };

    Some(
        container(column![head, body, foot].spacing(10))
            .width(WIDTH)
            .padding(14)
            .style(floating(edge()))
            .into(),
    )
}

/// Botões com o nome do som, em [`COLUMNS`] colunas, rolando depois de quatro fileiras.
fn grid(list: &[Sound]) -> Element<'_, App> {
    let mut rows = Column::new().spacing(SPACING);
    for chunk in list.chunks(COLUMNS) {
        let mut line = Row::new().spacing(SPACING);
        for sound in chunk {
            let name = text(&sound.name)
                .size(13)
                .color(fg())
                .center()
                .wrapping(Wrapping::WordOrGlyph);
            line = line.push(
                button(container(name).center(Length::Fill).clip(true))
                    .padding([8, 6])
                    .width(Length::FillPortion(1))
                    .height(BUTTON)
                    .style(theme::outline)
                    .on_press(App::Soundboard(Msg::Play(sound.clone()))),
            );
        }
        for _ in chunk.len()..COLUMNS {
            line = line.push(space().width(Length::FillPortion(1)));
        }
        rows = rows.push(line);
    }
    let shown = list.len().div_ceil(COLUMNS).min(ROWS) as f32;
    let height = shown * (BUTTON + SPACING) - SPACING;
    scrollable(rows)
        .height(height)
        .style(theme::thin_scroll)
        .into()
}

/// Aba Soundboard das configurações: subir, ouvir só pra si, renomear, cortar e apagar.
pub fn library_panel(m: &Main) -> Element<'_, App> {
    let lib = &m.library;
    let msg = App::SoundLibrary;
    let upload = button(
        text(if lib.busy { "Subindo…" } else { "Subir som" })
            .size(14)
            .font(theme::SEMIBOLD),
    )
    .padding([9, 16])
    .style(theme::primary)
    .on_press_maybe((!lib.busy).then(|| msg(Lib::Upload)));
    let error = lib.error.as_deref().map(|e| text(e).size(13).color(red()));
    let list: Element<'_, App> = match &lib.list {
        None => text("Carregando sons…").size(14).color(fg2()).into(),
        Some(Err(_)) => row![
            text("Não foi possível carregar os sons.")
                .size(14)
                .color(red()),
            small("Tentar de novo", theme::outline, Lib::Load),
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .into(),
        Some(Ok(list)) if list.is_empty() => text("Nenhum som ainda.").size(14).color(fg2()).into(),
        Some(Ok(list)) => Column::with_children(list.iter().map(|s| sound_row(m, s)))
            .spacing(4)
            .into(),
    };
    let hint = "Os sons tocam pra todo mundo na call, pelo botão da barra. Aceita mp3, ogg, wav, \
        flac ou m4a, até 1 MB. \"Ouvir\" toca só pra você. Renomear e cortar valem pro grupo todo.";
    column![
        text("Soundboard").size(20).font(theme::DISPLAY),
        text(hint).size(13).color(fg2()),
        row![upload]
            .push(error)
            .spacing(12)
            .align_y(Alignment::Center),
        list,
    ]
    .spacing(16)
    .into()
}

fn small<'a>(
    label: &'static str,
    style: fn(&iced::Theme, button::Status) -> button::Style,
    l: Lib,
) -> Element<'a, App> {
    button(text(label).size(13).font(theme::SEMIBOLD))
        .padding([5, 12])
        .style(style)
        .on_press(App::SoundLibrary(l))
        .into()
}

/// Uma linha da lista, e embaixo dela o editor de corte se for o som aberto.
fn sound_row<'a>(m: &'a Main, s: &'a Sound) -> Element<'a, App> {
    let lib = &m.library;
    let msg = App::SoundLibrary;
    let mut line = Row::new().spacing(8).height(34).align_y(Alignment::Center);
    match &lib.rename {
        Some((id, name)) if *id == s.id => {
            let field = text_input("Nome do som", name)
                .id(NAME_ID)
                .size(14)
                .padding([5, 10])
                .style(theme::field)
                .on_input(move |t| msg(Lib::RenameInput(t)))
                .on_submit(msg(Lib::RenameSave));
            line = line
                .push(field)
                .push(small("Salvar", theme::primary, Lib::RenameSave))
                .push(small("Cancelar", theme::ghost, Lib::RenameCancel));
        }
        _ => {
            line = line
                .push(text(&s.name).size(14).color(fg()).width(Length::Fill))
                .push(small("Ouvir", theme::outline, Lib::Preview(s.clone())))
                .push(small("Parar", theme::ghost, Lib::StopPreview));
            if can_delete(&m.user, s) {
                line = line
                    .push(small("Renomear", theme::outline, Lib::Rename(s.id)))
                    .push(small("Cortar", theme::outline, Lib::Trim(s.clone())));
                line = if lib.confirm == Some(s.id) {
                    line.push(text("Apagar pra todo mundo?").size(13).color(fg2()))
                        .push(small("Apagar", theme::danger, Lib::Confirm(s.id)))
                        .push(small("Cancelar", theme::ghost, Lib::Cancel))
                } else {
                    line.push(small("Apagar", theme::outline, Lib::Delete(s.id)))
                };
            }
        }
    }
    match lib.trim.as_ref().filter(|t| t.sound.id == s.id) {
        Some(t) => column![line, trimmer(t)].spacing(6).into(),
        None => line.into(),
    }
}

/// Forma de onda em barras (as de dentro do corte acesas), as duas pontas em sliders e a
/// prévia do que está na tela.
fn trimmer(t: &Trim) -> Element<'_, App> {
    let msg = App::SoundLibrary;
    let head = row![
        text(format!("Cortar \u{201c}{}\u{201d}", t.sound.name))
            .size(13.5)
            .font(theme::SEMIBOLD)
            .width(Length::Fill),
        text(format!(
            "{} \u{2192} {} ({})",
            secs(t.start),
            secs(t.end),
            secs((t.end - t.start).max(0.0))
        ))
        .size(13)
        .color(fg2()),
    ];
    let body: Element<'_, App> = match &t.pcm {
        None => text("Carregando áudio…").size(13).color(fg2()).into(),
        Some(Err(_)) => text("Não deu pra ler o áudio deste som.")
            .size(13)
            .color(red())
            .into(),
        Some(Ok(_)) => {
            let bars = t.peaks.iter().enumerate().map(|(i, p)| {
                let at = (i as f32 + 0.5) / BARS as f32 * t.length;
                let color = if (t.start..=t.end).contains(&at) {
                    theme::accent2()
                } else {
                    theme::surface()
                };
                container(space())
                    .width(Length::Fill)
                    .height((p * WAVE_H).max(2.0))
                    .style(theme::fill(color))
                    .into()
            });
            let wave = Row::with_children(bars)
                .spacing(1)
                .height(WAVE_H)
                .align_y(Alignment::Center);
            let end = t.length;
            let ends = column![
                row![
                    text("Início").size(13).color(fg2()).width(44),
                    slider(0.0..=end, t.start, move |v| msg(Lib::TrimStart(v))).step(0.01f32),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                row![
                    text("Fim").size(13).color(fg2()).width(44),
                    slider(0.0..=end, t.end, move |v| msg(Lib::TrimEnd(v))).step(0.01f32),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(6);
            let save = if t.saving { "Salvando…" } else { "Salvar" };
            let actions = row![
                small("Ouvir corte", theme::outline, Lib::TrimPreview),
                small("Parar", theme::ghost, Lib::StopPreview),
                small("Som inteiro", theme::outline, Lib::TrimWhole),
                space().width(Length::Fill),
                button(text(save).size(13).font(theme::SEMIBOLD))
                    .padding([5, 12])
                    .style(theme::primary)
                    .on_press_maybe((!t.saving).then(|| msg(Lib::TrimSave))),
                small("Fechar", theme::ghost, Lib::TrimClose),
            ]
            .spacing(8)
            .align_y(Alignment::Center);
            column![wave, ends, actions].spacing(10).into()
        }
    };
    container(column![head, body].spacing(10))
        .padding(12)
        .width(Length::Fill)
        .style(theme::card)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::VOLUME_PADRAO;

    #[test]
    fn ganho_e_o_volume_da_pessoa_vezes_os_gerais_e_surdo_zera() {
        // A posição padrão dá 1,008 na curva, e são até três multiplicadas.
        let close = |a: f32, b: f32| (a - b).abs() < 0.03;
        let mut c = Config {
            master_volume: 50,
            ..Config::default()
        };
        assert!(close(gain(&c, None), 0.5), "tudo no padrão: só o geral");
        c.volumes.insert(Config::soundboard_key("ana"), 100);
        assert!(close(gain(&c, Some("ana")), 2.0 * 0.5));

        c.own_soundboard_volume = 0;
        assert_eq!(gain(&c, None), 0.0, "o meu cala só o próprio clique");
        assert!(close(gain(&c, Some("ana")), 2.0 * 0.5));
        c.own_soundboard_volume = 50;
        assert!(close(gain(&c, None), 0.5 * 0.5));
        c.soundboard_volume = 50;
        assert!(
            close(gain(&c, None), 0.5 * 0.5 * 0.5),
            "o geral vale no meu"
        );
        assert!(
            close(gain(&c, Some("ana")), 2.0 * 0.5 * 0.5),
            "e no dos outros"
        );
        c.soundboard_volume = 0;
        assert_eq!((gain(&c, None), gain(&c, Some("ana"))), (0.0, 0.0));
        c.soundboard_volume = VOLUME_PADRAO;

        c.master_volume = 100;
        assert!(close(gain(&c, Some("ana")), 2.0), "teto em 2");
        c.volumes.insert(Config::soundboard_key("bia"), 0);
        assert_eq!(gain(&c, Some("bia")), 0.0);
        c.volumes.insert("caio".into(), 0);
        assert!(
            gain(&c, Some("caio")) > 0.0,
            "voz em zero não cala a soundboard"
        );
        c.deafened = true;
        assert_eq!(gain(&c, Some("ana")), 0.0);
    }

    #[test]
    fn apagar_so_pra_quem_subiu_ou_admin_e_nome_sem_extensao() {
        let user = |id, is_admin| User {
            id,
            username: "ana".into(),
            is_admin,
            avatar_url: None,
        };
        let de = |uploaded_by| Sound {
            id: 1,
            name: "a".into(),
            url: "/api/sounds/1?v=a.mp3".into(),
            trim_start: 0.0,
            trim_end: None,
            uploaded_by,
        };
        assert!(can_delete(&user(5, false), &de(Some(5))));
        assert!(!can_delete(&user(5, false), &de(Some(6))), "som de outro");
        assert!(!can_delete(&user(5, false), &de(None)), "conta apagada");
        assert!(
            can_delete(&user(5, true), &de(Some(6))),
            "admin apaga qualquer um"
        );
        assert_eq!(upload_name(Path::new("/x/Buzina alta.mp3")), "Buzina alta");
        assert_eq!(upload_name(Path::new("/x/sem-extensao")), "sem-extensao");
        assert_eq!(upload_name(Path::new("/x/a.b.ogg")), "a.b");
    }

    #[test]
    fn subir_recusa_arquivo_grande_antes_de_mandar() {
        let pasta = std::env::temp_dir().join(format!("concord-som-{}", std::process::id()));
        std::fs::create_dir_all(&pasta).unwrap();
        let grande = pasta.join("grande.mp3");
        std::fs::write(&grande, vec![0u8; MAX_BYTES as usize + 1]).unwrap();
        assert_eq!(read_sound(&grande).unwrap_err(), "O som passa de 1 MB.");
        let ok = pasta.join("sino.ogg");
        std::fs::write(&ok, [1, 2, 3]).unwrap();
        assert_eq!(read_sound(&ok).unwrap(), ("sino".to_owned(), vec![1, 2, 3]));
        std::fs::remove_dir_all(&pasta).unwrap();
        assert_eq!(upload_error(Error::Server(413)), "O som passa de 1 MB.");
        assert!(upload_error(Error::Unsupported).starts_with("Formato não aceito"));
    }

    #[test]
    fn corte_diferente_e_outro_som_no_cache() {
        let s = Sound {
            id: 1,
            name: "a".into(),
            url: "/api/sounds/1?v=a.mp3".into(),
            trim_start: 0.0,
            trim_end: None,
            uploaded_by: None,
        };
        let cortado = Sound {
            trim_end: Some(1.0),
            ..s.clone()
        };
        assert_ne!(key(&s), key(&cortado));
    }

    #[test]
    fn forma_de_onda_na_escala_do_pico_e_corte_no_fim_vira_nulo() {
        let pcm: Vec<i16> = [0, 0, 1000, -2000, 500, 500, 0, 0].into();
        let p = peaks(&pcm, 4);
        assert_eq!(p, [0.0, 1.0, 0.25, 0.0]);
        assert_eq!(peaks(&[0; 8], 4), [0.0; 4], "silêncio não divide por zero");
        assert_eq!(peaks(&[], 3), [0.0; 3], "som vazio");
        assert_eq!(cut(0.25, 1.0, 1.0), (0.25, None), "fim colado no fim");
        assert_eq!(cut(0.0, 0.5004, 1.0), (0.0, Some(0.5)));
        assert_eq!(secs(1.256), "1,26 s");
    }

    #[test]
    fn pontas_do_corte_nao_se_cruzam_nem_saem_do_arquivo() {
        let mut t = Trim {
            sound: Sound {
                id: 1,
                name: "a".into(),
                url: "/api/sounds/1?v=a.mp3".into(),
                trim_start: 0.0,
                trim_end: None,
                uploaded_by: None,
            },
            pcm: None,
            peaks: Vec::new(),
            length: 2.0,
            start: 0.0,
            end: 2.0,
            saving: false,
        };
        t.set_start(5.0);
        assert!((t.start - (2.0 - MIN_CUT)).abs() < 1e-6, "{}", t.start);
        t.set_start(-1.0);
        assert_eq!(t.start, 0.0);
        t.set_end(0.0);
        assert!((t.end - MIN_CUT).abs() < 1e-6, "{}", t.end);
        t.set_end(9.0);
        assert_eq!(t.end, 2.0);
    }

    #[test]
    fn corta_o_pcm_em_segundos_e_nome_sai_limpo() {
        let rampa: Vec<i16> = (0..96_000).map(|i| (i % 30_000) as i16).collect();
        let c = slice(&rampa, 0.5, 1.0);
        assert_eq!(c.len(), 24_000);
        assert_eq!(c[0], 24_000);
        assert!(
            slice(&rampa, 1.5, 1.0).is_empty(),
            "ao contrário vira vazio"
        );
        assert_eq!(slice(&rampa, 1.5, 9.0).len(), 24_000, "passou do fim");
        assert_eq!(clean_name("  Buzina \n  alta  "), "Buzina alta");
        assert_eq!(clean_name("   "), "");
        assert_eq!(clean_name(&"a".repeat(60)).chars().count(), 40);
    }
}
