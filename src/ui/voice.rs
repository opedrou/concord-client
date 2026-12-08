//! Estado da call ativa: conexão, quem está na sala e quem fala. Sem widgets.
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use iced::widget::image;
use iced::{Point, Size};

use super::board::Board;
use super::drawn;
use super::sounds::Cues;
use super::talk::Talk;
use crate::api::{self, Participant};
use crate::audio::{Engine, Meter, MicFrames};
use crate::call::{Call, End, Live};
use crate::config::Config;
use crate::share::{self, Quality};

/// Intervalo entre dois cliques na transmissão pra valerem como duplo clique.
pub const DOUBLE_CLICK: Duration = Duration::from_millis(350);

/// Quanto o anel de fala fica aceso depois que a pessoa cala, como na web.
const SPEAKING_HOLD: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Status {
    Connecting,
    Connected,
    Reconnecting(u32),
}

/// `Msg` precisa de `Clone + Debug`, e `MicFrames` não tem nenhum dos dois: a
/// mensagem leva o motor e os blocos do mic numa caixa que se abre uma vez.
#[derive(Clone)]
pub struct Boot(Arc<Mutex<Option<(Engine, MicFrames)>>>);

impl Boot {
    pub fn new((engine, mic): (Engine, MicFrames)) -> Self {
        Self(Arc::new(Mutex::new(Some((engine, mic)))))
    }

    pub fn take(&self) -> Option<(Engine, MicFrames)> {
        self.0.lock().ok()?.take()
    }
}

impl fmt::Debug for Boot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Boot")
    }
}

/// Motor aberto só pra medir o mic na aba Voz, sem call. Nada vai pra sala.
pub enum Probe {
    Off,
    /// Abrindo; o número separa esta abertura de uma anterior que chegou atrasada.
    Opening(u64),
    On(Engine, Meter),
    Failed,
}

pub struct ActiveCall {
    /// Separa esta call da anterior: eventos atrasados de quem saiu são ignorados.
    pub id: u64,
    pub slug: String,
    /// Quando entrou, pro tempo de call da sidebar.
    pub since: Instant,
    pub status: Status,
    /// `None` enquanto o motor de áudio ainda abre.
    pub call: Option<Call>,
    pub engine: Option<Engine>,
    /// Medidor do mic da call, pra aba Voz.
    pub meter: Option<Meter>,
    /// Sem duplicados e em ordem de nome. `None` até a primeira lista da sala.
    pub live: Option<Vec<Live>>,
    /// Quando tocar entrada, saída e transmissão.
    cues: Cues,
    /// Nome -> quando parou de falar. Quem passou de [`SPEAKING_HOLD`] sai.
    fading: HashMap<String, Instant>,
    /// Pessoa com o painel de volume aberto.
    pub volume_panel: Option<String>,
    /// Vem da call, por `Event::Share`.
    pub share: share::State,
    /// Vem da call, por `Event::Camera`.
    pub camera: crate::camera::State,
    /// Painel de qualidade aberto.
    pub share_panel: bool,
    /// Telas e janelas do seletor do Windows, com a miniatura, lidas ao abrir o painel.
    /// Vazia no Linux. `None` enquanto lê.
    pub share_sources: Option<Vec<(share::Source, Option<image::Handle>)>>,
    /// Escolhida no seletor. Na aba de telas sempre tem uma; na de aplicativos começa vazia.
    /// No Linux, a lembrada que vai no "Transmitir de novo".
    pub share_source: Option<share::Source>,
    /// "Escolher outra" no painel com fonte lembrada, ou a lembrada sumiu: o seletor de sempre.
    pub share_other: bool,
    /// Aba do seletor: `true` em Aplicativos.
    pub share_windows: bool,
    /// Áudio da transmissão no ar, por `Event::ShareAudio`.
    pub share_audio: Option<share::View>,
    /// Menu da seta do botão de transmitir aberto (áudio e trocar).
    pub share_menu: bool,
    /// O áudio da transmissão no ar está ligado.
    pub share_sound: bool,
    /// Identity de quem está sendo assistido.
    pub watching: Option<String>,
    /// Último quadro da transmissão assistida, já na GPU: trocar não pisca.
    pub screen: Option<image::Allocation>,
    /// Um quadro esperando subir pra GPU; o próximo só sai depois.
    pub screen_pending: bool,
    /// Quem assiste a transmissão de cada um: identity de quem transmite -> identities.
    pub viewers: HashMap<String, Vec<String>>,
    /// Prévia borrada de cada transmissão no ar, pela identity.
    pub previews: HashMap<String, image::Handle>,
    /// Último quadro da câmera de cada pessoa, já na GPU, pela identity.
    pub cameras: HashMap<String, image::Allocation>,
    /// Câmeras com um quadro subindo pra GPU: o próximo delas só sai depois.
    cameras_pending: HashSet<String>,
    /// A sala está sendo gravada.
    pub recording: bool,
    /// A minha conexão está ruim.
    pub unstable: bool,
    /// Prévia da própria transmissão, já na GPU, e se tem uma subindo.
    pub own: Option<image::Allocation>,
    pub own_pending: bool,
    /// Janela sem foco: a prévia própria para, a transmissão não.
    pub preview_paused: bool,
    /// Desenho em que o último quadro (tela, câmera ou prévia) subiu: o próximo só sobe
    /// depois de outro desenho, que solta o trocado. Ver [`drawn`].
    uploaded_at: Option<u64>,
    /// Tamanho da transmissão assistida.
    pub view: View,
    /// Último clique na transmissão e o número do recuo agendado: ver [`ActiveCall::screen_click`].
    last_click: Option<Instant>,
    click_seq: u64,
    /// Mouse perto do pé do palco: a barra de controles aparece.
    pub bar_near: bool,
    /// Último ponto do mouse no palco, e onde o painel de volume foi aberto.
    pub cursor: Point,
    pub volume_at: Point,
    /// Painel "Chamar pessoas" aberto.
    pub people: Option<super::people::Panel>,
    /// Painel, sons baixados e aviso da soundboard.
    pub board: Board,
    /// Modo foco: nasce desligado e vale só nesta call.
    pub foco: Foco,
    /// A tela cheia veio do teatro: sair dela volta pra ele, não pro Foco.
    from_theater: bool,
    /// A transmissão que eu assistia parou: o cartaz com o último quadro.
    pub ended: Option<Ended>,
    /// Painel e mensagens do chat da call.
    pub talk: Talk,
}

/// Modo foco: cala a voz de todos menos de `allowed`, só pra mim. Não mexe nos volumes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Foco {
    pub on: bool,
    /// Nomes (não identity: o sufixo muda a cada conexão) que seguem audíveis.
    pub allowed: BTreeSet<String>,
}

/// Cartaz de "a transmissão terminou": quem era e o último quadro, se chegou a ter um.
pub struct Ended {
    pub identity: String,
    pub name: String,
    pub frame: Option<image::Allocation>,
}

/// Como a transmissão assistida aparece, como no site.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum View {
    /// Num tile da grade, do tamanho das pessoas.
    #[default]
    Tile,
    /// Grande, com as pessoas numa coluna do lado.
    Focus,
    /// Só a transmissão, ocupando a janela (sem sidebar, membros e barra), sem sair do modo
    /// janela. O F daqui liga a tela cheia do sistema.
    Theater,
    /// A janela inteira, em tela cheia.
    Full,
}

impl ActiveCall {
    pub fn new(id: u64, slug: String) -> Self {
        Self {
            id,
            slug,
            since: Instant::now(),
            status: Status::Connecting,
            call: None,
            engine: None,
            meter: None,
            live: None,
            cues: Cues::default(),
            fading: HashMap::new(),
            volume_panel: None,
            share: share::State::Off,
            camera: crate::camera::State::Off,
            share_panel: false,
            share_sources: None,
            share_source: None,
            share_other: false,
            share_windows: false,
            share_audio: None,
            share_menu: false,
            share_sound: false,
            watching: None,
            screen: None,
            screen_pending: false,
            viewers: HashMap::new(),
            previews: HashMap::new(),
            cameras: HashMap::new(),
            cameras_pending: HashSet::new(),
            recording: false,
            unstable: false,
            own: None,
            own_pending: false,
            preview_paused: false,
            uploaded_at: None,
            view: View::Tile,
            last_click: None,
            click_seq: 0,
            bar_near: false,
            cursor: Point::ORIGIN,
            volume_at: Point::ORIGIN,
            people: None,
            board: Board::default(),
            foco: Foco::default(),
            from_theater: false,
            ended: None,
            talk: Talk::default(),
        }
    }

    /// A janela do sistema em tela cheia.
    pub fn fullscreen(&self) -> bool {
        self.watching.is_some() && self.view == View::Full
    }

    /// Só a transmissão na janela: teatro ou tela cheia.
    pub fn stage_only(&self) -> bool {
        self.watching.is_some() && matches!(self.view, View::Theater | View::Full)
    }

    /// Liga a tela cheia. Vinda do teatro, o Esc volta pra ele.
    pub fn enter_full(&mut self) {
        self.from_theater = self.view == View::Theater;
        self.view = View::Full;
        self.volume_panel = None;
    }

    /// Entra no teatro, ou sai dele pro Foco.
    pub fn toggle_theater(&mut self) {
        self.from_theater = false;
        self.view = if self.view == View::Theater {
            View::Focus
        } else {
            View::Theater
        };
        self.volume_panel = None;
    }

    /// Esc: um nível pra trás. Da tela cheia pro teatro (se veio dele) ou pro Foco; do
    /// teatro pro Foco.
    pub fn leave_stage(&mut self) {
        self.view = match self.view {
            View::Full if self.from_theater => View::Theater,
            View::Full | View::Theater => View::Focus,
            v => v,
        };
        self.from_theater = false;
    }

    /// Liga ou desliga o modo foco.
    pub fn toggle_foco(&mut self) {
        self.foco.on = !self.foco.on;
        self.push_foco();
    }

    /// Marca ou desmarca quem segue audível no foco.
    pub fn toggle_foco_person(&mut self, name: &str) {
        if !self.foco.allowed.remove(name) {
            self.foco.allowed.insert(name.to_owned());
        }
        self.push_foco();
    }

    /// Manda o foco pro motor (o que eu ouço) e pra sala (`concord.focus`, o que os outros veem).
    fn push_foco(&self) {
        let allowed: Vec<String> = self.foco.allowed.iter().cloned().collect();
        if let Some(engine) = &self.engine {
            engine.set_focus(self.foco.on.then(|| allowed.clone()));
        }
        if let Some(call) = &self.call {
            call.set_focus(self.foco.on, &allowed);
        }
    }

    /// Clique na transmissão assistida; dois em [`DOUBLE_CLICK`] ligam a tela cheia. No tile o
    /// primeiro aumenta na hora. No grande o recuo pro tile espera o segundo clique: devolve o
    /// número dele, pra agendar `screen_unfocus`.
    pub fn screen_click(&mut self, now: Instant) -> Option<u64> {
        self.click_seq += 1;
        if self
            .last_click
            .is_some_and(|t| now.duration_since(t) < DOUBLE_CLICK)
        {
            self.last_click = None;
            self.view = View::Full;
            self.volume_panel = None;
            return None;
        }
        self.last_click = Some(now);
        match self.view {
            View::Tile => {
                self.view = View::Focus;
                None
            }
            View::Focus => Some(self.click_seq),
            View::Full | View::Theater => None,
        }
    }

    /// Fim da espera de `screen_click`: sem segundo clique, o grande volta pro tile.
    pub fn screen_unfocus(&mut self, seq: u64) {
        if seq == self.click_seq && self.view == View::Focus {
            self.view = View::Tile;
        }
    }

    /// Na grade a barra fica sempre no pé do palco; só o Foco e a tela cheia a escondem.
    pub fn bar_docked(&self) -> bool {
        self.watching.is_none() || self.view == View::Tile
    }

    /// A barra fica com o mouse perto, ou enquanto algo dela está aberto.
    pub fn bar_visible(&self) -> bool {
        self.bar_docked()
            || self.bar_near
            || self.share_panel
            || self.share_menu
            || self.people.is_some()
            || self.board.open
            || self.talk.open
            || matches!(self.share, share::State::Choosing | share::State::Failed)
    }

    /// Algum painel solto sobre o palco aberto: o fundo pega o clique de fora.
    pub fn menu_open(&self) -> bool {
        self.volume_panel.is_some()
            || self.share_panel
            || self.share_menu
            || self.people.is_some()
            || self.board.open
            || self.talk.open
    }

    pub fn attach(&mut self, call: Call, engine: Engine) {
        call.preview().pause(self.preview_paused);
        self.call = Some(call);
        self.meter = Some(engine.meter());
        self.engine = Some(engine);
        self.push_foco();
    }

    pub fn leave(&self) {
        if let Some(call) = &self.call {
            call.leave();
        }
    }

    /// Botão de tela: abre e fecha o painel; com transmissão em andamento, para.
    pub fn share_button(&mut self) {
        match self.share {
            // O seletor aberto pra trocar: fecha ele, sem parar.
            share::State::Live if self.share_panel => self.share_panel = false,
            share::State::Choosing | share::State::Live => self.stop_share(),
            share::State::Off | share::State::Failed => {
                self.share = share::State::Off;
                self.share_panel = !self.share_panel;
                self.share_other = false;
                self.volume_panel = None;
            }
        }
    }

    /// No ar, o seletor do Windows troca o que sai em vez de começar outra.
    pub fn start_share(&mut self, quality: Quality, audio: bool) {
        if self.share == share::State::Live {
            return self.swap_share();
        }
        self.share_panel = false;
        self.share_sound = audio;
        if let Some(call) = &self.call {
            call.start_share(quality, audio, self.share_source.clone());
        }
    }

    /// Troca o que sai sem parar: no Windows vai o escolhido no seletor; no Linux, `None`
    /// abre o portal.
    pub fn swap_share(&mut self) {
        self.share_panel = false;
        if let Some(call) = &self.call {
            call.swap_share(self.share_source.clone());
        }
    }

    /// Lista nova do seletor, com as miniaturas já prontas pra tela. A lembrada (`last`) já
    /// vem marcada, na aba dela; se sumiu, fica o seletor de sempre.
    pub fn set_share_sources(
        &mut self,
        sources: Vec<(share::Source, Option<share::Thumb>)>,
        last: Option<&share::Source>,
    ) {
        let sources: Vec<_> = sources
            .into_iter()
            .map(|(s, t)| {
                let handle = t.map(|t| image::Handle::from_rgba(t.width, t.height, t.rgba));
                (s, handle)
            })
            .collect();
        if let Some(last) = last {
            match share::find(sources.iter().map(|(s, _)| s), last) {
                Some(s) => {
                    self.share_windows = s.window;
                    self.share_source = Some(s.clone());
                }
                None => self.share_other = true,
            }
        }
        self.share_sources = Some(sources);
        self.fix_share_source();
    }

    pub fn set_share_tab(&mut self, windows: bool) {
        self.share_windows = windows;
        self.fix_share_source();
    }

    /// A escolha fica se ainda existir e for da aba aberta. Senão, nas telas vai a
    /// primeira, que não dá pra desmarcar; nos aplicativos, nenhum.
    fn fix_share_source(&mut self) {
        let list = self.share_sources.as_deref().unwrap_or_default();
        let windows = self.share_windows;
        let kept = self
            .share_source
            .as_ref()
            .is_some_and(|c| c.window == windows && list.iter().any(|(s, _)| s == c));
        if !kept {
            self.share_source = list
                .iter()
                .find(|(s, _)| !windows && !s.window)
                .map(|(s, _)| s.clone());
        }
    }

    /// O áudio e a prévia própria só existem com a transmissão no ar.
    pub fn set_share(&mut self, state: share::State) {
        self.share = state;
        if state != share::State::Live {
            self.share_audio = None;
            self.share_menu = false;
            self.share_sound = false;
            self.own = None;
        }
    }

    /// Sem foco a prévia própria para de ser gerada; a transmissão segue.
    pub fn set_focus(&mut self, focused: bool) {
        self.preview_paused = !focused;
        if let Some(call) = &self.call {
            call.preview().pause(!focused);
        }
    }

    /// Relógio da prévia própria: só no ar e com foco. Sem foco nada sobe.
    pub fn preview_clock(&self) -> bool {
        self.share == share::State::Live && !self.preview_paused
    }

    /// Prévia própria nova pra subir pra GPU, se chegou uma e a anterior já subiu.
    pub fn pull_own(&mut self) -> Option<image::Handle> {
        if self.own_pending || self.share != share::State::Live || !self.can_upload() {
            return None;
        }
        let p = self.call.as_ref()?.preview().take()?;
        self.own_pending = true;
        Some(image::Handle::from_rgba(p.width, p.height, p.rgba))
    }

    /// A prévia subiu: só agora ela troca a do tile.
    pub fn own_ready(&mut self, allocation: Option<image::Allocation>) {
        self.own_pending = false;
        if self.share == share::State::Live && allocation.is_some() {
            self.own = allocation;
            self.uploaded_at = Some(drawn::count());
        }
    }

    pub fn set_share_audio(&mut self, view: share::View) {
        self.share_sound = view.choice != share::Choice::Silent;
        self.share_audio = Some(view);
    }

    /// Liga ou desliga o áudio da transmissão no ar. Ao ligar, vai o único app tocando
    /// ou, sem isso, o computador todo.
    pub fn toggle_share_sound(&mut self) {
        self.share_menu = false;
        self.share_sound = !self.share_sound;
        let choice = if !self.share_sound {
            share::Choice::Silent
        } else {
            match self.share_audio.as_ref().map(|v| v.apps.as_slice()) {
                Some([one]) => share::Choice::App(one.clone()),
                _ => share::Choice::All,
            }
        };
        if let Some(call) = &self.call {
            call.choose_share_audio(choice);
        }
    }

    pub fn stop_share(&self) {
        if let Some(call) = &self.call {
            call.stop_share();
        }
    }

    /// Mic e fone da config valem pra sala. `Call::set_mic_muted` já muta o motor.
    pub fn apply_mute(&self, config: &Config) {
        if let Some(call) = &self.call {
            call.set_mic_muted(config.mic_muted);
        }
        if let Some(engine) = &self.engine {
            engine.set_deafened(config.deafened);
        }
    }

    /// Entrada da própria pessoa, uma vez por call.
    pub fn cue_own_join(&mut self, now: Instant) {
        if let (Some(effect), Some(engine)) = (self.cues.connected(now), &self.engine) {
            engine.play(effect);
        }
    }

    pub fn participants(&mut self, list: Vec<Live>, now: Instant) {
        let effects = self.cues.roster(&list, now);
        if let Some(engine) = &self.engine {
            effects.into_iter().for_each(|e| engine.play(e));
        }
        // Mesma regra de nome repetido da sidebar: `api::occupants`.
        let flat: Vec<Participant> = list
            .iter()
            .map(|l| Participant {
                identity: l.identity.clone(),
                name: l.name.clone(),
                muted: l.muted,
                camera: l.camera,
                screen_share: l.screen_share,
            })
            .collect();
        let order: Vec<&str> = api::occupants(&flat)
            .into_iter()
            .map(|p| p.identity.as_str())
            .collect();
        let mut by_identity: HashMap<&str, &Live> =
            list.iter().map(|l| (l.identity.as_str(), l)).collect();
        let live: Vec<Live> = order
            .into_iter()
            .filter_map(|id| by_identity.remove(id).cloned())
            .collect();

        // O evento só chega quando o estado muda: o hold conta a partir de quem parou,
        // não de quem começou.
        let names: HashSet<&str> = live.iter().map(name_of).collect();
        let talking: HashSet<&str> = live.iter().filter(|l| l.speaking).map(name_of).collect();
        for l in self.live.iter().flatten().filter(|l| l.speaking) {
            if names.contains(name_of(l)) && !talking.contains(name_of(l)) {
                self.fading.insert(name_of(l).to_owned(), now);
            }
        }
        self.fading
            .retain(|n, _| names.contains(n.as_str()) && !talking.contains(n.as_str()));
        // Quem estava sendo assistido parou de transmitir ou saiu: volta pro palco.
        let still = self.watching.as_ref().is_some_and(|w| {
            live.iter()
                .any(|l| &l.identity == w && l.screen_share && !l.is_local)
        });
        self.previews
            .retain(|id, _| live.iter().any(|l| &l.identity == id && l.screen_share));
        // Câmera desligada ou muda: o tile volta pra foto.
        self.cameras
            .retain(|id, _| live.iter().any(|l| &l.identity == id && l.camera));
        // Quem eu assistia voltou a transmitir: reabre sozinho, como no site.
        let back = self.ended.as_ref().is_some_and(|e| {
            live.iter()
                .any(|l| l.identity == e.identity && l.screen_share && !l.is_local)
        });
        let ended = self.watching.as_ref().filter(|_| !still).map(|w| {
            let named = |list: &[Live]| {
                list.iter()
                    .find(|l| &l.identity == w)
                    .map(|l| name_of(l).to_owned())
            };
            Ended {
                identity: w.clone(),
                name: named(&live)
                    .or_else(|| named(self.live.as_deref().unwrap_or_default()))
                    .unwrap_or_default(),
                frame: self.screen.clone(),
            }
        });
        self.live = Some(live);
        if let Some(ended) = ended {
            self.watch(None);
            self.ended = Some(ended);
        } else if back && let Some(e) = self.ended.take() {
            self.watch(Some(e.identity));
        }
    }

    /// Assiste a transmissão de `identity`, ou volta pro palco com `None`.
    pub fn watch(&mut self, identity: Option<String>) {
        if identity.is_some() && self.ended.as_ref().map(|e| &e.identity) == identity.as_ref() {
            self.ended = None;
        }
        self.from_theater = false;
        self.screen = None;
        self.screen_pending = false;
        self.view = View::Tile;
        if let Some(call) = &self.call {
            call.watch(identity.clone());
        }
        self.watching = identity;
    }

    /// Já houve desenho depois do último quadro que subiu, e ele soltou o trocado.
    pub fn can_upload(&self) -> bool {
        drawn::since(self.uploaded_at)
    }

    /// Quadro novo pra subir pra GPU, se chegou um e o anterior já subiu.
    pub fn pull_screen(&mut self) -> Option<image::Handle> {
        if self.screen_pending || self.watching.is_none() || !self.can_upload() {
            return None;
        }
        let p = self.call.as_ref()?.screen().take()?;
        self.screen_pending = true;
        Some(image::Handle::from_rgba(p.width, p.height, p.rgba))
    }

    /// O quadro subiu: só agora ele troca o que está na tela.
    pub fn screen_ready(&mut self, allocation: Option<image::Allocation>) {
        self.screen_pending = false;
        if self.watching.is_some() && allocation.is_some() {
            self.screen = allocation;
            self.uploaded_at = Some(drawn::count());
        }
    }

    /// Nomes de quem assiste a transmissão de `identity`, na ordem do evento. Quem não está
    /// na lista da sala (saiu entre um evento e outro) fica de fora.
    pub fn viewers_of(&self, identity: &str) -> Vec<&str> {
        let live = self.live.as_deref().unwrap_or_default();
        self.viewers
            .get(identity)
            .into_iter()
            .flatten()
            .filter_map(|v| live.iter().find(|l| &l.identity == v))
            .map(name_of)
            .collect()
    }

    /// Imagens que a call segura: a tela assistida, a prévia própria, as câmeras e as prévias
    /// das transmissões.
    pub fn images(&self) -> usize {
        usize::from(self.screen.is_some())
            + usize::from(self.own.is_some())
            + self.cameras.len()
            + self.previews.len()
    }

    /// Relógio das câmeras: só com alguém de câmera ligada.
    pub fn camera_clock(&self) -> bool {
        self.live.iter().flatten().any(|l| l.camera)
    }

    /// Quadros novos de câmera pra subir pra GPU, um por pessoa, de quem não tem um subindo.
    pub fn pull_cameras(&mut self) -> Vec<(String, image::Handle)> {
        let Some(call) = self.call.as_ref().filter(|_| self.can_upload()) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for l in self.live.iter().flatten().filter(|l| l.camera) {
            if self.cameras_pending.contains(&l.identity) {
                continue;
            }
            let frame = if l.is_local {
                call.camera_preview().take()
            } else {
                call.cameras().take(&l.identity)
            };
            if let Some(p) = frame {
                self.cameras_pending.insert(l.identity.clone());
                let handle = image::Handle::from_rgba(p.width, p.height, p.rgba);
                out.push((l.identity.clone(), handle));
            }
        }
        out
    }

    /// O quadro subiu: troca o do tile, se a câmera ainda está ligada.
    pub fn camera_ready(&mut self, identity: String, allocation: Option<image::Allocation>) {
        self.cameras_pending.remove(&identity);
        let on = self
            .live
            .iter()
            .flatten()
            .any(|l| l.identity == identity && l.camera);
        if let (true, Some(a)) = (on, allocation) {
            self.cameras.insert(identity, a);
            self.uploaded_at = Some(drawn::count());
        }
    }

    pub fn set_preview(&mut self, identity: String, p: crate::call::Picture) {
        let handle = image::Handle::from_rgba(p.width, p.height, p.rgba);
        self.previews.insert(identity, handle);
    }

    pub fn tick(&mut self, now: Instant) {
        self.fading
            .retain(|_, t| now.saturating_duration_since(*t) < SPEAKING_HOLD);
    }

    pub fn speaking(&self, name: &str) -> bool {
        self.fading.contains_key(name)
            || self
                .live
                .iter()
                .flatten()
                .any(|l| l.speaking && name_of(l) == name)
    }

    /// Pede quadros de relógio só enquanto algum anel pode estar por apagar.
    pub fn holding(&self) -> bool {
        !self.fading.is_empty()
    }
}

pub fn name_of(l: &Live) -> &str {
    if l.name.is_empty() {
        &l.identity
    } else {
        &l.name
    }
}

/// Aviso curto na home quando a call acaba por outro motivo que não sair.
pub fn end_notice(end: End) -> Option<&'static str> {
    match end {
        End::Left | End::Unauthorized => None,
        End::Duplicate => Some("Você entrou nessa call de outro lugar."),
        End::Removed => Some("Você foi removido da call."),
        End::RoomClosed => Some("A sala foi fechada."),
        End::GaveUp => Some("Não foi possível reconectar à call."),
    }
}

pub const GAP: f32 = 14.0;
const PAD_X: f32 = 20.0;
const PAD_TOP: f32 = 6.0;
const PAD_BOTTOM: f32 = 14.0;
/// Margem entre o painel de volume e a borda do palco.
const PANEL_MARGIN: f32 = 8.0;

/// Colunas e fileiras da grade, nas contagens do site (2 colunas até 4, 3 até 9).
pub fn grid(n: usize) -> (usize, usize) {
    let cols = match n {
        0 | 1 => 1,
        2..=4 => 2,
        5..=9 => 3,
        _ => 4,
    };
    (cols, n.div_ceil(cols).max(1))
}

/// Tile em 16:9 que cabe na área do palco. Em janela alta manda a largura; em
/// janela baixa manda a altura.
// ponytail: sem rolagem, de 25 pessoas pra cima os tiles ficam minúsculos.
pub fn tile_size(area: Size, n: usize) -> Size {
    let (cols, rows) = grid(n);
    let by_width = (area.width - 2.0 * PAD_X - GAP * (cols - 1) as f32) / cols as f32;
    let by_height = (area.height - PAD_TOP - PAD_BOTTOM - GAP * (rows - 1) as f32) / rows as f32;
    let h = (by_width * 9.0 / 16.0).min(by_height).max(40.0);
    Size::new(h * 16.0 / 9.0, h)
}

/// Onde abrir o painel de volume: com o canto no ponto do clique direito, empurrado pra
/// dentro quando passaria da borda do palco.
pub fn panel_origin(area: Size, at: Point, panel: Size) -> Point {
    let (x, y) = (at.x, at.y);
    let fit = |value: f32, free: f32| value.min(free - PANEL_MARGIN).max(PANEL_MARGIN);
    Point::new(
        fit(x, area.width - panel.width),
        fit(y, area.height - panel.height),
    )
}

#[cfg(test)]
pub fn test_live(name: &str, speaking: bool) -> Live {
    Live {
        identity: format!("{name}__1"),
        name: name.into(),
        is_local: false,
        muted: false,
        camera: false,
        screen_share: false,
        speaking,
        not_hearing_me: false,
    }
}

#[cfg(test)]
mod tests {
    use super::test_live as live;
    use super::*;

    #[test]
    fn seletor_tela_sempre_marcada_aplicativo_so_no_clique() {
        let fonte = |id, title: &str| share::Source {
            window: id > 1,
            id,
            title: title.into(),
            ..Default::default()
        };
        let lista = |ids: &[u64]| {
            ids.iter()
                .map(|&id| (fonte(id, &id.to_string()), None))
                .collect::<Vec<_>>()
        };
        let mut call = ActiveCall::new(1, "call-tete".into());
        call.set_share_sources(lista(&[0, 1, 7]), None);
        assert_eq!(call.share_source, Some(fonte(0, "0")), "começa na tela 1");

        call.set_share_tab(true);
        assert_eq!(call.share_source, None, "aplicativo só no clique");
        call.share_source = Some(fonte(7, "7"));
        call.set_share_sources(lista(&[0, 1, 7]), None);
        assert_eq!(call.share_source, Some(fonte(7, "7")), "lista nova mantém");
        call.set_share_sources(lista(&[0, 1]), None);
        assert_eq!(call.share_source, None, "janela fechou");

        call.share_source = Some(fonte(1, "1"));
        call.set_share_tab(false);
        assert_eq!(call.share_source, Some(fonte(1, "1")), "tela 2 fica");
        call.set_share_sources(lista(&[0]), None);
        assert_eq!(call.share_source, Some(fonte(0, "0")), "monitor saiu");
    }

    #[test]
    fn seletor_abre_na_lembrada_e_sem_ela_fica_o_de_sempre() {
        let janela = |id, exe: &str, title: &str| share::Source {
            window: true,
            id,
            title: title.into(),
            exe: exe.into(),
            ..Default::default()
        };
        let tela = share::Source {
            id: 9,
            title: "Tela 1".into(),
            ..Default::default()
        };
        let lista = || {
            vec![
                (tela.clone(), None),
                (janela(40, "chrome.exe", "Concord - Chrome"), None),
                (janela(41, "code.exe", "a.rs - VS Code"), None),
            ]
        };
        // Reaberta depois: id novo, mesmo executável e título.
        let mut call = ActiveCall::new(1, "call-tete".into());
        call.set_share_sources(lista(), Some(&janela(7, "code.exe", "a.rs - VS Code")));
        assert!(call.share_windows, "abre na aba dela");
        assert_eq!(call.share_source.as_ref().map(|s| s.id), Some(41));
        assert!(!call.share_other);

        let mut call = ActiveCall::new(1, "call-tete".into());
        call.set_share_sources(lista(), Some(&janela(7, "spotify.exe", "Spotify")));
        assert!(call.share_other, "sumiu: o seletor de sempre");
        assert_eq!(
            call.share_source,
            Some(tela),
            "nas telas, a primeira, como sem lembrada"
        );
    }

    #[test]
    fn painel_abre_no_ponto_do_clique() {
        let area = Size::new(900.0, 600.0);
        let panel = Size::new(280.0, 150.0);
        assert_eq!(
            panel_origin(area, Point::new(120.0, 80.0), panel),
            Point::new(120.0, 80.0)
        );
    }

    #[test]
    fn painel_perto_da_borda_entra_no_palco() {
        let area = Size::new(500.0, 300.0);
        let panel = Size::new(280.0, 150.0);
        for at in [(0.0, 0.0), (499.0, 299.0), (480.0, 10.0), (10.0, 290.0)] {
            let p = panel_origin(area, Point::new(at.0, at.1), panel);
            assert!(p.x >= PANEL_MARGIN && p.x + panel.width <= area.width - PANEL_MARGIN + 0.01);
            assert!(p.y >= PANEL_MARGIN && p.y + panel.height <= area.height - PANEL_MARGIN + 0.01);
        }
    }

    #[test]
    fn nome_repetido_vira_um_e_a_lista_fica_em_ordem() {
        let mut c = ActiveCall::new(1, "call".into());
        let mut fantasma = live("ana", false);
        fantasma.identity = "ana__2".into();
        c.participants(
            vec![
                live("Zé", false),
                live("ana", false),
                fantasma,
                live("Bia", false),
            ],
            Instant::now(),
        );
        let nomes: Vec<_> = c.live.unwrap().iter().map(|l| l.name.clone()).collect();
        assert_eq!(nomes, ["ana", "Bia", "Zé"]);
    }

    #[test]
    fn anel_fica_aceso_enquanto_fala_e_apaga_400_ms_depois_de_parar() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut c = ActiveCall::new(1, "call".into());
        c.participants(vec![live("Ana", true)], t0);
        c.tick(ms(5000));
        assert!(c.speaking("Ana"), "segue aceso sem evento novo");
        assert!(!c.holding(), "falando não precisa de relógio");

        c.participants(vec![live("Ana", false)], ms(5000));
        c.tick(ms(5399));
        assert!(c.speaking("Ana") && c.holding(), "segura durante o hold");
        c.tick(ms(5400));
        assert!(!c.speaking("Ana") && !c.holding());
    }

    #[test]
    fn falar_de_novo_dentro_do_hold_renova() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut c = ActiveCall::new(1, "call".into());
        c.participants(vec![live("Ana", true)], t0);
        c.participants(vec![live("Ana", false)], ms(100));
        c.participants(vec![live("Ana", true)], ms(300));
        assert!(c.speaking("Ana") && !c.holding());
        c.participants(vec![live("Ana", false)], ms(400));
        c.tick(ms(799));
        assert!(c.speaking("Ana"));
        c.tick(ms(800));
        assert!(!c.speaking("Ana"));
    }

    #[test]
    fn quem_sai_da_sala_perde_o_anel() {
        let t0 = Instant::now();
        let mut c = ActiveCall::new(1, "call".into());
        c.participants(vec![live("Ana", true), live("Bia", true)], t0);
        c.participants(vec![live("Bia", false)], t0);
        assert!(!c.speaking("Ana") && c.speaking("Bia"));
    }

    #[test]
    fn grade_segue_as_contagens_do_site() {
        let cols: Vec<_> = (0..=10).map(|n| grid(n).0).collect();
        assert_eq!(cols, [1, 1, 2, 2, 2, 3, 3, 3, 3, 3, 4]);
        assert_eq!(grid(4), (2, 2));
        assert_eq!(grid(9), (3, 3));
        assert_eq!(grid(10), (4, 3));
    }

    #[test]
    fn tile_cabe_no_palco_em_16_por_9() {
        for n in [1, 2, 4, 9, 12] {
            let area = Size::new(900.0, 560.0);
            let t = tile_size(area, n);
            let (cols, rows) = grid(n);
            assert!((t.width / t.height - 16.0 / 9.0).abs() < 0.01);
            assert!(
                t.width * cols as f32 + GAP * (cols - 1) as f32 <= area.width - 2.0 * PAD_X + 0.5
            );
            assert!(t.height * rows as f32 + GAP * (rows - 1) as f32 <= area.height);
        }
    }

    #[test]
    fn duplo_clique_na_transmissao_liga_a_tela_cheia() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut call = ActiveCall::new(1, "call-tete".into());
        call.watching = Some("Ana__1".into());

        // Tile: o primeiro aumenta na hora, o segundo seguido vira tela cheia.
        assert_eq!(call.screen_click(ms(0)), None);
        assert_eq!(call.view, View::Focus);
        assert_eq!(call.screen_click(ms(200)), None);
        assert_eq!(call.view, View::Full);

        // Grande: o clique solto só recua quando a espera acaba sem segundo clique.
        call.view = View::Focus;
        let seq = call.screen_click(ms(1000)).expect("agenda o recuo");
        assert_eq!(call.view, View::Focus, "ainda espera");
        call.screen_unfocus(seq);
        assert_eq!(call.view, View::Tile);

        // Grande com dois cliques: tela cheia, e o recuo que já tinha saído não faz nada.
        call.view = View::Focus;
        let seq = call.screen_click(ms(3000)).expect("agenda o recuo");
        assert_eq!(call.screen_click(ms(3200)), None);
        assert_eq!(call.view, View::Full);
        call.screen_unfocus(seq);
        assert_eq!(call.view, View::Full);

        // Cliques espaçados não contam como duplo.
        call.view = View::Tile;
        call.screen_click(ms(5000));
        let seq = call.screen_click(ms(5500)).expect("agenda o recuo");
        assert_eq!(call.view, View::Focus);
        call.screen_unfocus(seq);
        assert_eq!(call.view, View::Tile);
    }

    #[test]
    fn barra_fixa_na_grade_e_so_no_mouse_no_foco_e_na_tela_cheia() {
        let mut call = ActiveCall::new(1, "call-tete".into());
        assert!(call.bar_visible(), "grade sem transmissão");
        call.watching = Some("Ana__1".into());
        assert!(call.bar_visible(), "transmissão no tile da grade");
        for view in [View::Focus, View::Full] {
            call.view = view;
            call.bar_near = false;
            assert!(!call.bar_visible(), "{view:?} esconde");
            call.bar_near = true;
            assert!(call.bar_visible(), "{view:?} com o mouse no pé");
        }
    }

    #[test]
    fn so_o_ultimo_motivo_de_fim_certo_gera_aviso() {
        assert_eq!(end_notice(End::Left), None);
        assert_eq!(end_notice(End::Unauthorized), None);
        assert!(end_notice(End::RoomClosed).is_some());
        assert!(end_notice(End::GaveUp).is_some());
    }
}
