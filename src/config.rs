//! Config e preferências em `~/.config/concord/` ou `%APPDATA%\Concord\`.
use std::collections::HashMap;
use std::{env, fs, io, path::PathBuf, sync::Mutex};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::audio::{
    AudioPrefs, GAIN_DEFAULT_DB, GAIN_MAX_DB, GAIN_MIN_DB, MANUAL_DEFAULT_DB, MANUAL_MAX_DB,
    MANUAL_MIN_DB, MicGain, NoiseLevel, Sensitivity, VoiceFx,
};
use crate::share::{Quality, Source};

pub const SIDEBAR_MIN: f32 = 200.0;
pub const SIDEBAR_MAX: f32 = 480.0;
const SIDEBAR_PADRAO: f32 = 288.0;
/// Posição do slider em que o ganho é 1: a mesma da web.
pub const VOLUME_PADRAO: u8 = 71;
/// Sufixo da chave de volume da transmissão de alguém. Ver [`Config::screen_key`].
pub const SCREEN: &str = " · tela";
/// Sufixo da chave de volume dos sons da soundboard de alguém. Ver [`Config::soundboard_key`].
pub const SOUNDBOARD: &str = " · soundboard";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub server: Option<String>,
    /// Fixo por instalação: a identity na sala é `<username>__<install_id>`.
    pub install_id: String,
    pub sidebar_width: f32,
    /// Lista de membros na lateral direita: aberta ou só o trilho.
    pub members_open: bool,
    pub mic_muted: bool,
    pub deafened: bool,
    pub mic_before_deafen: bool,
    /// Nome do dispositivo; `None` é o padrão do sistema.
    pub input: Option<String>,
    pub output: Option<String>,
    pub noise: NoiseLevel,
    pub sensitivity: Sensitivity,
    /// Último limiar manual, guardado também com o automático ligado.
    pub manual_db: f32,
    /// Ganho de entrada; quem já usava fica no automático, o AGC de antes.
    pub mic_gain: MicGain,
    /// Último ganho manual, guardado também com o automático ligado.
    pub manual_gain_db: f32,
    pub master_volume: u8,
    /// Todos os sons da soundboard, por cima do volume de cada pessoa.
    pub soundboard_volume: u8,
    /// Os sons que eu toco, só no meu fone: os outros ouvem no volume deles.
    pub own_soundboard_volume: u8,
    /// Nome da pessoa -> slider. Quem não está aqui fica em [`VOLUME_PADRAO`].
    pub volumes: HashMap<String, u8>,
    /// Volume de antes do botão de mudo, pra desmutar voltar nele.
    pub muted_from: HashMap<String, u8>,
    pub share_quality: Quality,
    /// Interruptor "Transmitir áudio". Só no Linux por enquanto.
    pub share_audio: bool,
    /// Última tela ou janela transmitida, pro "Transmitir de novo". No Linux leva o token do
    /// portal.
    pub share_last: Option<Source>,
    /// Versão cujas novidades já foram vistas, ou a instalada do zero.
    pub seen_version: Option<String>,
    /// Interruptor "Notificações": chamados e menções viram aviso do sistema.
    pub notifications: bool,
    /// Interruptor "Iniciar com o computador", em segundo plano (`crate::autostart`).
    pub autostart: bool,
    /// Data local (`AAAA-MM-DD`) do último som de abertura: toca na primeira do dia.
    pub greeted_on: Option<String>,
    /// Slug do último canal de voz em que entrou: o "Voltar pra" da home.
    pub last_voice: Option<String>,
    /// Nome da câmera; `None` é a primeira que o sistema lista.
    pub camera: Option<String>,
    /// Fundo da câmera: nenhum, desfoque ou imagem.
    pub camera_background: crate::camera::Background,
    /// Tema da interface. Quem não tem o campo fica no escuro.
    pub theme: ThemeMode,
    /// Anel de quem está falando.
    pub ring: RingStyle,
    /// Fundo do tile sem câmera.
    pub tile_bg: TileBg,
    /// Configurações › Experimental: modificador de voz. Desligado até ser testado.
    pub voice_fx_on: bool,
    /// Os sliders do modificador, guardados também com ele desligado.
    pub voice_fx: VoiceFx,
    /// Configurações › Experimental: overlay por cima do jogo. Desligado até ser testado.
    pub overlay_on: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

/// `Continuous` segue o canto do tile; `Cut` tem o canto menor que o do tile e quebra nele.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RingStyle {
    #[default]
    Continuous,
    Cut,
}

/// `Flat` é a cor da foto lisa; `Gradient` escurece o topo do tile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TileBg {
    #[default]
    Flat,
    Gradient,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server: None,
            install_id: Uuid::new_v4().to_string(),
            sidebar_width: SIDEBAR_PADRAO,
            members_open: true,
            mic_muted: false,
            deafened: false,
            mic_before_deafen: false,
            input: None,
            output: None,
            noise: NoiseLevel::default(),
            sensitivity: Sensitivity::default(),
            manual_db: MANUAL_DEFAULT_DB,
            mic_gain: MicGain::default(),
            manual_gain_db: GAIN_DEFAULT_DB,
            master_volume: VOLUME_PADRAO,
            soundboard_volume: VOLUME_PADRAO,
            own_soundboard_volume: VOLUME_PADRAO,
            volumes: HashMap::new(),
            muted_from: HashMap::new(),
            share_quality: Quality::default(),
            share_audio: true,
            share_last: None,
            seen_version: None,
            notifications: true,
            autostart: true,
            greeted_on: None,
            last_voice: None,
            camera: None,
            camera_background: crate::camera::Background::default(),
            theme: ThemeMode::default(),
            ring: RingStyle::default(),
            tile_bg: TileBg::default(),
            voice_fx_on: false,
            voice_fx: VoiceFx::default(),
            overlay_on: false,
        }
    }
}

impl Config {
    /// Lê e registra no log. Ver [`Config::read`].
    pub fn load() -> Self {
        let c = Self::read();
        c.note();
        c
    }

    /// Arquivo ilegível vira config nova: o que se perde é o endereço e as
    /// preferências, nada que impeça de abrir. Não escreve no log: a abertura em segundo
    /// plano sem login sai antes de gastar um arquivo de log.
    pub fn read() -> Self {
        let mut c: Self = path()
            .and_then(|p| fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        if Uuid::parse_str(&c.install_id).is_err() {
            c.install_id = Uuid::new_v4().to_string();
        }
        c.sidebar_width = c.sidebar_width.clamp(SIDEBAR_MIN, SIDEBAR_MAX);
        c.master_volume = c.master_volume.min(100);
        c.soundboard_volume = c.soundboard_volume.min(100);
        c.own_soundboard_volume = c.own_soundboard_volume.min(100);
        c.manual_db = clamp_db(c.manual_db);
        if let Sensitivity::Manual(db) = c.sensitivity {
            c.manual_db = clamp_db(db);
            c.sensitivity = Sensitivity::Manual(c.manual_db);
        }
        c.manual_gain_db = clamp_gain(c.manual_gain_db);
        if let MicGain::Manual(db) = c.mic_gain {
            c.manual_gain_db = clamp_gain(db);
            c.mic_gain = MicGain::Manual(c.manual_gain_db);
        }
        c.volumes.values_mut().for_each(|v| *v = (*v).min(100));
        c.voice_fx = c.voice_fx.clamped();
        c
    }

    /// Escreve num temporário e renomeia, pra queda no meio não truncar o arquivo.
    pub fn save(&self) -> io::Result<()> {
        self.note();
        let p = path().ok_or_else(|| io::Error::other("sem pasta de config"))?;
        fs::create_dir_all(p.parent().expect("config tem pasta"))?;
        let tmp = p.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        fs::rename(tmp, p)
    }

    /// A config em uso vai pro log ao abrir e a cada mudança gravada. Fica de fora a
    /// largura da barra, que muda arrastando e não explica bug nenhum.
    pub fn note(&self) {
        static LAST: Mutex<String> = Mutex::new(String::new());
        let mut volumes: Vec<_> = self.volumes.iter().collect();
        volumes.sort();
        let text = format!(
            "servidor {}, entrada {}, saída {}, ruído {:?}, sensibilidade {:?}, ganho {:?}, \
             volume geral {}, soundboard {}, minha soundboard {}, volumes {volumes:?}, \
             mic mudo {}, surdo {}, transmissão {:?} com áudio {}, notificações {}, iniciar com o computador {}, som de abertura em {}, \
             câmera {} com fundo {:?}, modificador de voz {:?}",
            self.server.as_deref().unwrap_or("nenhum"),
            self.input.as_deref().unwrap_or("padrão"),
            self.output.as_deref().unwrap_or("padrão"),
            self.noise,
            self.sensitivity,
            self.mic_gain,
            self.master_volume,
            self.soundboard_volume,
            self.own_soundboard_volume,
            self.mic_muted,
            self.deafened,
            self.share_quality,
            self.share_audio,
            self.notifications,
            self.autostart,
            self.greeted_on.as_deref().unwrap_or("nunca"),
            self.camera.as_deref().unwrap_or("padrão"),
            self.camera_background,
            self.voice_fx(),
        );
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if *last != text {
            log!("config: {text}");
            *last = text;
        }
    }

    pub fn audio_prefs(&self) -> AudioPrefs {
        AudioPrefs {
            input: self.input.clone(),
            output: self.output.clone(),
            noise: self.noise,
            sensitivity: self.sensitivity,
            mic_gain: self.mic_gain,
            voice_fx: self.voice_fx(),
            master: self.master_volume,
            volumes: self.volumes.clone(),
        }
    }

    /// O que vai pro motor: os sliders só com o interruptor ligado.
    pub fn voice_fx(&self) -> Option<VoiceFx> {
        self.voice_fx_on.then_some(self.voice_fx)
    }

    /// Desligar o automático volta ao último limiar manual.
    pub fn set_auto(&mut self, auto: bool) {
        self.sensitivity = if auto {
            Sensitivity::Auto
        } else {
            Sensitivity::Manual(self.manual_db)
        };
    }

    /// Só vale no modo manual; o slider nem aparece no automático.
    pub fn set_threshold(&mut self, db: f32) {
        if let Sensitivity::Manual(_) = self.sensitivity {
            self.manual_db = clamp_db(db);
            self.sensitivity = Sensitivity::Manual(self.manual_db);
        }
    }

    /// Igual à sensibilidade: desligar o automático volta ao último ganho manual.
    pub fn set_auto_gain(&mut self, auto: bool) {
        self.mic_gain = if auto {
            MicGain::Auto
        } else {
            MicGain::Manual(self.manual_gain_db)
        };
    }

    pub fn set_gain(&mut self, db: f32) {
        if let MicGain::Manual(_) = self.mic_gain {
            self.manual_gain_db = clamp_gain(db);
            self.mic_gain = MicGain::Manual(self.manual_gain_db);
        }
    }

    /// Chave do volume da transmissão de `name`: separada da voz, e é o rótulo do tile.
    pub fn screen_key(name: &str) -> String {
        format!("{name}{SCREEN}")
    }

    /// Chave do volume dos sons que `name` toca na soundboard: separada da voz, como no site.
    pub fn soundboard_key(name: &str) -> String {
        format!("{name}{SOUNDBOARD}")
    }

    pub fn volume_of(&self, name: &str) -> u8 {
        self.volumes.get(name).copied().unwrap_or(VOLUME_PADRAO)
    }

    /// Nomes com voz em zero, em ordem, pra `concord.muted`. Volume de transmissão e de
    /// soundboard não é voz: fica fora.
    pub fn muted_people(&self) -> Vec<String> {
        let mut names: Vec<_> = self
            .volumes
            .iter()
            .filter(|(n, v)| **v == 0 && !n.ends_with(SCREEN) && !n.ends_with(SOUNDBOARD))
            .map(|(n, _)| n.clone())
            .collect();
        names.sort();
        names
    }

    /// Devolve a lista de mudos nova só quando alguém entrou ou saiu do zero.
    pub fn set_volume(&mut self, name: &str, slider: u8) -> Option<Vec<String>> {
        let slider = slider.min(100);
        let was_zero = self.volume_of(name) == 0;
        self.volumes.insert(name.to_owned(), slider);
        if slider > 0 {
            self.muted_from.remove(name);
        }
        (was_zero != (slider == 0)).then(|| self.muted_people())
    }

    /// Botão de mudo: zera guardando o volume, ou volta pro guardado. Devolve o slider
    /// novo e, como [`Config::set_volume`], a lista de mudos se ela mudou.
    pub fn toggle_person(&mut self, name: &str) -> (u8, Option<Vec<String>>) {
        let now = self.volume_of(name);
        let to = if now == 0 {
            self.muted_from.remove(name).unwrap_or(VOLUME_PADRAO)
        } else {
            self.muted_from.insert(name.to_owned(), now);
            0
        };
        (to, self.set_volume(name, to))
    }

    /// Desmutar desliga o surdo, igual à web (`setMicMuted`).
    pub fn toggle_mic(&mut self) {
        self.mic_muted = !self.mic_muted;
        if !self.mic_muted {
            self.deafened = false;
        }
    }

    /// Ficar surdo muta junto; sair devolve o mic ao estado anterior.
    pub fn toggle_deafen(&mut self) {
        if self.deafened {
            self.deafened = false;
            self.mic_muted = self.mic_before_deafen;
        } else {
            self.mic_before_deafen = self.mic_muted;
            self.deafened = true;
            self.mic_muted = true;
        }
    }
}

/// Mantém o limiar dentro do slider; NaN do arquivo cai no mínimo.
pub fn clamp_db(db: f32) -> f32 {
    if db.is_nan() {
        MANUAL_MIN_DB
    } else {
        db.clamp(MANUAL_MIN_DB, MANUAL_MAX_DB)
    }
}

/// NaN do arquivo cai em 0 dB, que não mexe em nada.
fn clamp_gain(db: f32) -> f32 {
    if db.is_nan() {
        0.0
    } else {
        db.clamp(GAIN_MIN_DB, GAIN_MAX_DB)
    }
}

fn path() -> Option<PathBuf> {
    Some(dir()?.join("config.json"))
}

/// Ver `crate::log`.
pub fn log_dir() -> Option<PathBuf> {
    Some(dir()?.join("logs"))
}

/// Ver `crate::update`.
pub fn update_path() -> Option<PathBuf> {
    Some(dir()?.join("update.json"))
}

/// Porta da instância aberta. Ver `crate::instance`.
pub fn instance_path() -> Option<PathBuf> {
    Some(dir()?.join("instance.port"))
}

#[cfg(windows)]
pub fn dir() -> Option<PathBuf> {
    Some(PathBuf::from(env::var_os("APPDATA")?).join("Concord"))
}

#[cfg(not(windows))]
pub fn dir() -> Option<PathBuf> {
    let base = env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(env::var_os("HOME")?).join(".config")))?;
    Some(base.join("concord"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surdo_guarda_e_devolve_o_mic() {
        let mut c = Config::default();
        c.toggle_deafen();
        assert!(c.deafened && c.mic_muted);
        c.toggle_deafen();
        assert!(!c.deafened && !c.mic_muted);

        c.toggle_mic();
        c.toggle_deafen();
        c.toggle_deafen();
        assert!(
            !c.deafened && c.mic_muted,
            "quem já estava mudo continua mudo"
        );
    }

    #[test]
    fn desmutar_desliga_o_surdo() {
        let mut c = Config::default();
        c.toggle_deafen();
        c.toggle_mic();
        assert!(!c.deafened && !c.mic_muted);
    }

    #[test]
    fn volume_so_avisa_ao_cruzar_o_zero() {
        let mut c = Config::default();
        assert_eq!(c.volume_of("Ana"), VOLUME_PADRAO);
        assert_eq!(c.set_volume("Ana", 40), None);
        assert_eq!(c.set_volume("Ana", 0), Some(vec!["Ana".to_owned()]));
        assert_eq!(c.set_volume("Ana", 0), None);
        assert_eq!(
            c.set_volume("Bia", 0),
            Some(vec!["Ana".into(), "Bia".into()])
        );
        assert_eq!(c.set_volume("Ana", 5), Some(vec!["Bia".to_owned()]));
    }

    #[test]
    fn botao_de_mudo_volta_no_volume_de_antes() {
        let mut c = Config::default();
        c.set_volume("Ana", 40);
        assert_eq!(c.toggle_person("Ana"), (0, Some(vec!["Ana".to_owned()])));
        assert_eq!(c.toggle_person("Ana"), (40, Some(vec![])));
        // Zerada no slider, sem volume guardado: volta no padrão.
        c.set_volume("Bia", 0);
        assert_eq!(c.toggle_person("Bia").0, VOLUME_PADRAO);
        // Mexer no slider depois do mudo esquece o guardado.
        c.toggle_person("Ana");
        c.set_volume("Ana", 30);
        c.set_volume("Ana", 0);
        assert_eq!(c.toggle_person("Ana").0, VOLUME_PADRAO);
    }

    #[test]
    fn config_antiga_fica_no_visual_de_antes() {
        let c: Config = serde_json::from_str(r#"{"mic_muted":true}"#).unwrap();
        assert_eq!(
            (c.theme, c.ring, c.tile_bg),
            (ThemeMode::Dark, RingStyle::Continuous, TileBg::Flat)
        );
        let c = Config {
            theme: ThemeMode::Light,
            ring: RingStyle::Cut,
            tile_bg: TileBg::Gradient,
            ..Config::default()
        };
        let volta: Config = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(
            (volta.theme, volta.ring, volta.tile_bg),
            (ThemeMode::Light, RingStyle::Cut, TileBg::Gradient)
        );
    }

    #[test]
    fn config_antiga_ganha_os_padroes_de_voz() {
        let c: Config = serde_json::from_str(r#"{"mic_muted":true}"#).unwrap();
        let p = c.audio_prefs();
        assert_eq!(
            (p.input, p.noise, p.master),
            (None, NoiseLevel::Rnnoise, 71)
        );
        assert!(p.volumes.is_empty());
    }

    #[test]
    fn gtcrn_vai_e_volta_pelo_arquivo_de_config() {
        let c = Config {
            noise: NoiseLevel::Gtcrn,
            ..Config::default()
        };
        let json = serde_json::to_string(&c).unwrap();
        let back: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(back.noise, NoiseLevel::Gtcrn);
        assert_eq!(back.audio_prefs().noise, NoiseLevel::Gtcrn);
    }

    #[test]
    fn volume_de_transmissao_em_zero_nao_vira_mudo_de_voz() {
        let mut c = Config::default();
        let tela = Config::screen_key("Ana");
        assert_eq!(tela, "Ana · tela");
        c.set_volume(&tela, 0);
        c.set_volume(&Config::soundboard_key("Ana"), 0);
        c.set_volume("Bia", 0);
        assert_eq!(c.muted_people(), ["Bia"]);
        assert_eq!(c.volume_of("Ana"), VOLUME_PADRAO, "a voz da Ana não mudou");
    }

    #[test]
    fn config_antiga_vem_em_automatico_com_o_manual_padrao() {
        let c: Config = serde_json::from_str(r#"{"mic_muted":true}"#).unwrap();
        assert_eq!(c.sensitivity, Sensitivity::Auto);
        assert_eq!(c.manual_db, MANUAL_DEFAULT_DB);
        assert_eq!(c.audio_prefs().sensitivity, Sensitivity::Auto);
    }

    #[test]
    fn qualidade_da_tela_vem_alta_e_volta_do_arquivo() {
        let c: Config = serde_json::from_str(r#"{"mic_muted":true}"#).unwrap();
        assert_eq!(c.share_quality, Quality::Alta);
        let c = Config {
            share_quality: Quality::Economica,
            ..Config::default()
        };
        let c: Config = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(c.share_quality, Quality::Economica);
    }

    #[test]
    fn audio_da_tela_vem_ligado_e_volta_do_arquivo() {
        let c: Config = serde_json::from_str(r#"{"mic_muted":true}"#).unwrap();
        assert!(c.share_audio);
        let c = Config {
            share_audio: false,
            ..Config::default()
        };
        let c: Config = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert!(!c.share_audio);
    }

    #[test]
    fn notificacoes_e_autostart_vem_ligados_e_voltam_do_arquivo() {
        let c: Config = serde_json::from_str(r#"{"mic_muted":true}"#).unwrap();
        assert!(c.notifications && c.autostart && c.greeted_on.is_none());
        let c = Config {
            notifications: false,
            autostart: false,
            greeted_on: Some("2026-11-18".into()),
            ..Config::default()
        };
        let c: Config = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert!(!c.notifications && !c.autostart);
        assert_eq!(c.greeted_on.as_deref(), Some("2026-11-18"));
    }

    #[test]
    fn sensibilidade_vai_e_volta_do_arquivo() {
        let mut c = Config::default();
        c.set_auto(false);
        c.set_threshold(-55.0);
        let c: Config = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(c.audio_prefs().sensitivity, Sensitivity::Manual(-55.0));
    }

    #[test]
    fn automatico_guarda_o_ultimo_manual() {
        let mut c = Config::default();
        c.set_auto(false);
        assert_eq!(c.sensitivity, Sensitivity::Manual(MANUAL_DEFAULT_DB));
        c.set_threshold(-62.0);
        c.set_auto(true);
        c.set_threshold(-10.0);
        assert_eq!((c.sensitivity, c.manual_db), (Sensitivity::Auto, -62.0));
        c.set_auto(false);
        assert_eq!(c.sensitivity, Sensitivity::Manual(-62.0));
    }

    #[test]
    fn limiar_respeita_a_faixa() {
        let mut c = Config::default();
        c.set_auto(false);
        c.set_threshold(-500.0);
        assert_eq!(c.sensitivity, Sensitivity::Manual(MANUAL_MIN_DB));
        c.set_threshold(12.0);
        assert_eq!(c.sensitivity, Sensitivity::Manual(MANUAL_MAX_DB));
        c.set_threshold(f32::NAN);
        assert_eq!(c.sensitivity, Sensitivity::Manual(MANUAL_MIN_DB));
    }

    #[test]
    fn ganho_vem_no_automatico_e_guarda_o_ultimo_manual() {
        let mut c: Config = serde_json::from_str(r#"{"mic_muted":true}"#).unwrap();
        assert_eq!(
            c.audio_prefs().mic_gain,
            MicGain::Auto,
            "quem já usava não muda"
        );
        c.set_gain(6.0);
        assert_eq!(c.mic_gain, MicGain::Auto, "slider escondido não mexe");
        c.set_auto_gain(false);
        assert_eq!(c.mic_gain, MicGain::Manual(0.0));
        c.set_gain(-7.0);
        c.set_auto_gain(true);
        c.set_auto_gain(false);
        assert_eq!(c.mic_gain, MicGain::Manual(-7.0));
        c.set_gain(99.0);
        assert_eq!(c.mic_gain, MicGain::Manual(GAIN_MAX_DB));
        let c: Config = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(c.audio_prefs().mic_gain, MicGain::Manual(GAIN_MAX_DB));
    }

    #[test]
    fn campo_novo_nao_derruba_config_antiga() {
        let c: Config = serde_json::from_str(r#"{"server":"https://a.b"}"#).unwrap();
        assert_eq!(c.server.as_deref(), Some("https://a.b"));
        assert_eq!(c.sidebar_width, SIDEBAR_PADRAO);
        assert!(c.members_open);
    }

    #[test]
    fn camera_e_fundo_voltam_do_arquivo_e_faltando_ficam_no_padrao() {
        let c: Config = serde_json::from_str(r#"{"mic_muted":true}"#).unwrap();
        assert_eq!(c.camera, None);
        assert_eq!(c.camera_background, crate::camera::Background::Nenhum);
        let c = Config {
            camera: Some("Webcam".into()),
            camera_background: crate::camera::Background::Desfoque,
            ..Config::default()
        };
        let c: Config = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(c.camera.as_deref(), Some("Webcam"));
        assert_eq!(c.camera_background, crate::camera::Background::Desfoque);
    }
}
