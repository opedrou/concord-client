//! Canal de texto aberto, no lugar do palco: a call continua tocando por trás. A lógica
//! fica em `crate::chat`.
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, Stream, StreamExt};

use iced::advanced::text::Span;
use iced::keyboard::{Key, key::Named};
use iced::widget::operation::{self, AbsoluteOffset};
use iced::widget::text::Wrapping;
use iced::widget::text_editor::{Action, Binding, Cursor, Edit, KeyPress, Motion, Position};
use iced::widget::{
    Column, Row, button, column, container, image, mouse_area, progress_bar, rich_text, row,
    scrollable, space, span, stack, text, text_editor,
};
use iced::{
    Alignment, Background, Border, Color, Element, Length, Padding, Subscription, Task, Theme,
    border,
};

use super::sidebar::{CLOSE, HASH, icon, tipped};
use super::theme::{self, accent2, bg, bg2, edge, edge2, fg, fg2, fg3, idle, red, red_soft, wash};
use super::{Main, Msg as App, avatar};
use crate::api::{Attachment, Channel, Client, Error, Kind, Member, Message, Page, Uploaded, User};
use crate::chat::{self as logic, Live, Timeline, Window};
use crate::config::ThemeMode;

const CLIP: &[u8] = include_bytes!("../../assets/icons/paperclip.svg");
const TRASH: &[u8] = include_bytes!("../../assets/icons/trash.svg");
const ARROW_DOWN: &[u8] = include_bytes!("../../assets/icons/arrow-down.svg");
const LISTA: &str = "chat-lista";
/// Até quantos pixels do fim a lista ainda conta como "no fim".
const NO_FIM: f32 = 24.0;
const COMPOSER: &str = "chat-composer";
const ROSTO: f32 = 40.0;
/// Busca do que perdeu que falhou com o tempo real de pé: tenta de novo depois disso.
const DE_NOVO: Duration = Duration::from_secs(3);
/// Imagem maior que isso nem baixa pra mostrar: fica como arquivo, que abre por clique.
const MAX_IMAGEM: u64 = 20 * 1024 * 1024;
/// Maior imagem na mensagem, em pixels lógicos.
const IMAGEM: (f32, f32) = (400.0, 300.0);
const TEXTO: f32 = 14.8;
/// Largura da lista do `@`.
const MENU: f32 = 280.0;
/// Seleção bem visível no fundo escuro: o `soft()` do tema some aqui.
/// Sugestões do `@` na lista, e o maior começo de nome que ainda procura.
const SUGESTOES: usize = 6;
const MAX_PREFIXO: usize = 32;
fn selecao() -> Color {
    Color {
        a: 0.45,
        ..theme::accent()
    }
}
/// Fundo da pílula da menção, atrás do `@nome`.
fn pilula() -> Color {
    Color {
        a: 0.32,
        ..theme::accent()
    }
}

#[derive(Clone, Debug)]
pub enum Msg {
    /// Clique no canal na sidebar.
    Open,
    Close,
    Loaded(Result<Window, Error>),
    More,
    MoreLoaded(Result<Page, Error>),
    Draft(Action),
    /// Seleção no texto de uma mensagem.
    Select(i64, Action),
    Send,
    Sent(Result<Message, Error>),
    /// Mouse entrou (`true`) ou saiu de uma mensagem.
    Hover(i64, bool),
    /// Evento do SSE do canal.
    Live(Live),
    /// Tenta de novo a busca do que perdeu.
    Recover,
    /// Botão "Tentar de novo" da tela de erro, com a lista vazia.
    Retry,
    /// A lista rolou: `true` se está no fim, onde chega a mensagem nova.
    Scrolled(bool),
    /// Botão "Novas mensagens": desce até o fim.
    JumpToNew,
    /// Botão de anexar: abre o seletor do sistema.
    Attach,
    Picked(Option<PathBuf>),
    /// Arquivo solto na janela com o chat aberto.
    Dropped(PathBuf),
    /// Ctrl+V no campo.
    Paste,
    /// A imagem que estava no clipboard, já num arquivo temporário. `None`: não tinha.
    Pasted(Option<PathBuf>),
    /// O texto do clipboard, quando não tinha imagem.
    PasteText(Option<String>),
    /// Bytes já entregues e o total do upload.
    Progress(u64, u64),
    Uploaded(Result<Uploaded, String>),
    /// Tira o anexo pronto antes de enviar.
    Unattach,
    /// Imagem de um anexo já reduzida, com a largura e a altura guardadas.
    Image(i64, Option<(image::Handle, u32, u32)>),
    /// Clique no anexo: baixa e abre no app do sistema.
    OpenFile(i64),
    Opened(i64, Result<(), String>),
    /// Clique no botão de um link da mensagem: abre no navegador.
    OpenLink(String),
    LinkOpened(Result<(), String>),
    /// "Apagar" pede confirmação; o "Apagar" da confirmação manda.
    AskDelete(i64),
    CancelDelete,
    Delete(i64),
    Deleted(i64, Result<(), Error>),
    /// Sessão vencida no meio: volta pro login.
    Expired,
    /// Lista de `@` aberta no campo: setas, aceitar, fechar e clique.
    Mention(Suggest),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Suggest {
    Prev,
    Next,
    Accept,
    Dismiss,
    /// Clique numa linha da lista.
    At(usize),
    /// Mouse sobre uma linha: vira a escolhida, pra Tab e Enter aceitarem a que está destacada.
    Hover(usize),
}

pub struct Chat {
    pub channel: i64,
    name: String,
    timeline: Timeline,
    /// Texto de cada mensagem num editor só de leitura: é o que deixa selecionar e copiar.
    texts: HashMap<i64, text_editor::Content>,
    draft: text_editor::Content,
    loaded: bool,
    loading_more: bool,
    sending: bool,
    error: Option<String>,
    hover: Option<i64>,
    /// O tempo real caiu e está tentando voltar.
    lost: bool,
    live: bool,
    /// A lista está no fim: mensagem nova entra à vista e a tela segue descendo.
    at_bottom: bool,
    /// Chegou mensagem enquanto a pessoa lia o histórico: mostra "Novas mensagens".
    unread: bool,
    /// Um anexo por mensagem: sobe assim que escolhe, como na web.
    upload: Upload,
    images: HashMap<i64, Picture>,
    /// Anexos baixando pra abrir.
    opening: HashSet<i64>,
    /// Mensagem com a confirmação de apagar aberta.
    confirm: Option<i64>,
    /// Nomes pra sugerir no `@`: todos menos a própria pessoa.
    members: Vec<String>,
    /// Todos os nomes, inclusive o próprio: é o que vira pílula nas mensagens.
    everyone: Vec<String>,
    /// Linha marcada na lista do `@`.
    pick: usize,
    /// Esc fechou a lista deste `@` (linha e coluna dele): só volta com texto novo.
    dismissed: Option<(usize, usize)>,
}

/// O `@nome` que está sendo digitado, logo antes do cursor.
struct Mention {
    line: usize,
    /// Onde está o `@` na linha e onde o cursor está, em bytes.
    at: usize,
    end: usize,
    prefix: String,
}

enum Upload {
    Idle,
    Picking,
    Sending { name: String, sent: u64, total: u64 },
    Ready(Uploaded),
}

enum Picture {
    Loading,
    Ready(image::Handle, u32, u32),
    Failed,
}

impl Chat {
    /// Mensagens e imagens na memória, pros contadores de saúde.
    pub fn sizes(&self) -> (usize, usize) {
        (self.timeline.messages.len(), self.images.len())
    }

    pub fn open(client: &Client, channel: &Channel) -> (Self, Task<App>) {
        let chat = Self {
            channel: channel.id,
            name: channel.name.clone(),
            timeline: Timeline::default(),
            texts: HashMap::new(),
            everyone: Vec::new(),
            draft: text_editor::Content::new(),
            loaded: false,
            loading_more: false,
            sending: false,
            error: None,
            hover: None,
            lost: false,
            live: false,
            at_bottom: true,
            unread: false,
            upload: Upload::Idle,
            images: HashMap::new(),
            opening: HashSet::new(),
            confirm: None,
            members: Vec::new(),
            pick: 0,
            dismissed: None,
        };
        let task = Task::batch([chat.recover(client), operation::focus(COMPOSER)]);
        (chat, task)
    }

    /// SSE do canal enquanto o chat está aberto: fechou, a conexão cai junto.
    pub fn subscription(&self, client: &Client) -> Subscription<App> {
        Subscription::run_with(Feed(client.clone(), self.channel), feed)
    }

    /// Quem aparece na tela, pra baixar as fotos.
    pub fn authors(&self) -> impl Iterator<Item = &str> {
        let listed = self.suggestions().into_iter().flat_map(|(_, names)| names);
        self.timeline
            .messages
            .iter()
            .map(|m| m.author_name.as_str())
            .chain(listed)
    }

    pub fn set_members(&mut self, members: &[Member], me: &str) {
        self.members = members
            .iter()
            .filter(|p| p.username != me)
            .map(|p| p.username.clone())
            .collect();
        self.everyone = members.iter().map(|p| p.username.clone()).collect();
    }

    /// "Mencionar" da lista de membros: `@nome ` onde está o cursor, e o foco vai pro campo.
    pub fn mention_member(&mut self, name: &str) -> Task<App> {
        let Position { line, column } = self.draft.cursor().position;
        let before = self.draft.line(line).map_or_else(String::new, |l| {
            l.text.get(..column).unwrap_or_default().to_owned()
        });
        self.edit(Action::Edit(Edit::Paste(Arc::new(mention_text(
            &before, name,
        )))));
        operation::focus(COMPOSER)
    }

    /// O `@` antes do cursor. Sem seleção, e não enquanto envia.
    fn mention(&self) -> Option<Mention> {
        let cursor = self.draft.cursor();
        if cursor.selection.is_some() || self.sending {
            return None;
        }
        let Position { line, column } = cursor.position;
        let text = self.draft.line(line)?.text;
        let (at, prefix) = find_mention(&text, column)?;
        Some(Mention {
            line,
            at,
            end: column,
            prefix: prefix.to_owned(),
        })
    }

    /// A lista do `@`, se tem o que mostrar.
    fn suggestions(&self) -> Option<(Mention, Vec<&str>)> {
        let mention = self.mention()?;
        if self.dismissed == Some((mention.line, mention.at)) {
            return None;
        }
        let names = rank(&self.members, &mention.prefix);
        (!names.is_empty()).then_some((mention, names))
    }

    fn suggest(&mut self, step: Suggest) -> Task<App> {
        let Some((mention, names)) = self.suggestions() else {
            return Task::none();
        };
        let (count, anchor) = (names.len(), (mention.line, mention.at));
        let current = self.pick.min(count - 1);
        let chosen = match step {
            Suggest::Accept => names.get(current),
            Suggest::At(i) => names.get(i),
            _ => None,
        }
        .map(|name| (*name).to_owned());
        match (step, chosen) {
            (Suggest::Prev, _) => self.pick = (current + count - 1) % count,
            (Suggest::Next, _) => self.pick = (current + 1) % count,
            (Suggest::Dismiss, _) => self.dismissed = Some(anchor),
            (Suggest::Hover(i), _) => self.pick = i.min(count - 1),
            (_, Some(name)) => {
                // Troca do `@` até o cursor pelo nome exato, que o servidor confere com
                // maiúscula e minúscula, e deixa o espaço pra seguir escrevendo.
                let (line, from, to) = (mention.line, mention.at, mention.end);
                self.draft.move_to(Cursor {
                    position: Position { line, column: to },
                    selection: Some(Position { line, column: from }),
                });
                self.edit(Action::Edit(Edit::Paste(Arc::new(format!("@{name} ")))));
                return operation::focus(COMPOSER);
            }
            _ => {}
        }
        Task::none()
    }

    /// Primeira carga, ou o que perdeu depois da mais nova da tela.
    fn recover(&self, client: &Client) -> Task<App> {
        let (client, channel, asked) = (client.clone(), self.channel, self.timeline.newest());
        Task::future(async move {
            App::Chat(
                channel,
                Msg::Loaded(logic::recover(&client, channel, asked).await),
            )
        })
    }

    pub fn update(&mut self, msg: Msg, client: &Client) -> Task<App> {
        let newest = self.timeline.newest();
        let task = self.handle(msg, client);
        // Mensagem mais nova que a da tela, com a lista rolada pra cima: avisa.
        if newest.is_some() && self.timeline.newest() > newest && !self.at_bottom {
            self.unread = true;
        }
        Task::batch([task, self.fetch_images(client)])
    }

    fn handle(&mut self, msg: Msg, client: &Client) -> Task<App> {
        let channel = self.channel;
        match msg {
            Msg::Loaded(Ok(window)) => {
                self.loaded = true;
                self.error = None;
                self.timeline.recovered(window);
                self.sync();
            }
            Msg::Loaded(Err(e)) => {
                let task = self.failed(e, "Não foi possível carregar as mensagens.");
                if !self.live || e == Error::Unauthorized {
                    return task;
                }
                // Sem a busca, o que chegou com a conexão fora ficaria faltando até a próxima queda.
                return Task::future(async move {
                    tokio::time::sleep(DE_NOVO).await;
                    App::Chat(channel, Msg::Recover)
                });
            }
            Msg::Recover => return self.recover(client),
            Msg::Retry => {
                self.error = None;
                return self.recover(client);
            }
            Msg::Scrolled(bottom) => {
                self.at_bottom = bottom;
                self.unread &= !bottom;
            }
            Msg::JumpToNew => {
                (self.at_bottom, self.unread) = (true, false);
                return to_bottom();
            }
            Msg::Attach => {
                if !matches!(self.upload, Upload::Idle) || self.sending {
                    return Task::none();
                }
                self.upload = Upload::Picking;
                return Task::future(async move {
                    App::Chat(
                        channel,
                        Msg::Picked(logic::pick_file("Anexar arquivo", None).await),
                    )
                });
            }
            Msg::Picked(picked) => {
                if !matches!(self.upload, Upload::Picking) {
                    return Task::none();
                }
                let Some(path) = picked else {
                    self.upload = Upload::Idle;
                    return Task::none();
                };
                return self.start_upload(path, client, false);
            }
            // Arrastado pra janela: mesmo caminho do botão, com o mesmo limite e os mesmos erros.
            Msg::Dropped(path) => return self.attach(path, client, false),
            // Ctrl+V: imagem no clipboard anexa; sem imagem, cola o texto como o campo faria.
            Msg::Paste => {
                return Task::future(async move {
                    App::Chat(channel, Msg::Pasted(logic::clipboard_image().await))
                });
            }
            Msg::Pasted(Some(path)) => return self.attach(path, client, true),
            Msg::Pasted(None) => {
                return iced::clipboard::read()
                    .map(move |text| App::Chat(channel, Msg::PasteText(text)));
            }
            Msg::PasteText(text) => {
                if let Some(text) = text {
                    self.edit(Action::Edit(Edit::Paste(Arc::new(text))));
                }
            }
            Msg::Progress(now, all) => {
                if let Upload::Sending { sent, total, .. } = &mut self.upload {
                    (*sent, *total) = (now, all);
                }
            }
            Msg::Uploaded(result) => {
                if matches!(self.upload, Upload::Sending { .. }) {
                    match result {
                        Ok(uploaded) => self.upload = Upload::Ready(uploaded),
                        Err(e) => (self.upload, self.error) = (Upload::Idle, Some(e)),
                    }
                }
            }
            // O arquivo que subiu fica sem dono; o servidor limpa em 24 h.
            Msg::Unattach => {
                if matches!(self.upload, Upload::Ready(_)) {
                    self.upload = Upload::Idle;
                }
            }
            Msg::Image(id, picture) => {
                let picture =
                    picture.map_or(Picture::Failed, |(h, w, ht)| Picture::Ready(h, w, ht));
                if self.images.contains_key(&id) {
                    self.images.insert(id, picture);
                }
            }
            Msg::OpenFile(id) => {
                let found = self.timeline.messages.iter().find(|m| m.id == id);
                let Some(attachment) = found.and_then(|m| m.attachment.clone()) else {
                    return Task::none();
                };
                if !self.opening.insert(id) {
                    return Task::none();
                }
                let client = client.clone();
                return Task::future(async move {
                    let (name, url) = (&attachment.name, &attachment.url);
                    let result = logic::open_attachment(&client, id, name, url).await;
                    App::Chat(channel, Msg::Opened(id, result))
                });
            }
            Msg::AskDelete(id) => self.confirm = Some(id),
            Msg::CancelDelete => self.confirm = None,
            Msg::Delete(id) => {
                self.confirm = None;
                let client = client.clone();
                return Task::future(async move {
                    let result = client.delete_message(channel, id).await;
                    App::Chat(channel, Msg::Deleted(id, result))
                });
            }
            // Já apagada por outro caminho também sai da tela.
            Msg::Deleted(id, Ok(()) | Err(Error::Server(404))) => {
                self.timeline.remove(id);
                self.sync();
            }
            Msg::Deleted(_, Err(Error::Server(403))) => {
                self.error = Some("Só quem mandou ou um admin apaga a mensagem.".to_owned());
            }
            Msg::Deleted(_, Err(e)) => {
                return self.failed(e, "Não foi possível apagar a mensagem.");
            }
            Msg::OpenLink(link) => {
                return Task::future(async move {
                    App::Chat(channel, Msg::LinkOpened(logic::open_link(link).await))
                });
            }
            Msg::LinkOpened(result) => {
                if let Err(e) = result {
                    self.error = Some(e);
                }
            }
            Msg::Opened(id, result) => {
                self.opening.remove(&id);
                if let Err(e) = result {
                    self.error = Some(e);
                }
            }
            // A cada volta, busca o que perdeu. A primeira cobre o que chegou entre a carga
            // inicial e o servidor começar a mandar os eventos.
            Msg::Live(Live::Connected) => {
                (self.live, self.lost) = (true, false);
                return self.recover(client);
            }
            Msg::Live(Live::Event(event)) => {
                self.timeline.apply(event);
                self.sync();
            }
            Msg::Live(Live::Lost) => (self.live, self.lost) = (false, true),
            Msg::Live(Live::Unauthorized) => return self.failed(Error::Unauthorized, ""),
            Msg::More => {
                if self.loading_more || !self.timeline.has_more {
                    return Task::none();
                }
                self.loading_more = true;
                let (client, before) = (client.clone(), self.timeline.oldest());
                return Task::future(async move {
                    let page = client.messages(channel, before, logic::PAGINA).await;
                    App::Chat(channel, Msg::MoreLoaded(page))
                });
            }
            Msg::MoreLoaded(result) => {
                self.loading_more = false;
                match result {
                    Ok(page) => {
                        self.timeline.older(page);
                        self.sync();
                    }
                    Err(e) => return self.failed(e, "Não foi possível carregar as mensagens."),
                }
            }
            Msg::Draft(action) => self.edit(action),
            Msg::Mention(step) => return self.suggest(step),
            Msg::Select(id, action) => {
                if let Some(content) = self.texts.get_mut(&id).filter(|_| !action.is_edit()) {
                    content.perform(action);
                }
            }
            Msg::Send => return self.send(client),
            Msg::Sent(result) => {
                self.sending = false;
                match result {
                    Ok(message) => {
                        self.draft = text_editor::Content::new();
                        self.upload = Upload::Idle;
                        self.timeline.insert(message);
                        self.sync();
                        (self.at_bottom, self.unread) = (true, false);
                        return to_bottom();
                    }
                    Err(e) => return self.failed(e, "Não foi possível enviar a mensagem."),
                }
            }
            Msg::Hover(id, true) => self.hover = Some(id),
            Msg::Hover(id, false) => {
                if self.hover == Some(id) {
                    self.hover = None;
                }
            }
            Msg::Open | Msg::Close | Msg::Expired => {}
        }
        Task::none()
    }

    /// Anexa o que não veio do seletor (arrastado ou colado), só com o campo livre: é um anexo
    /// por mensagem. `temporary`: arquivo nosso, que some depois de lido.
    fn attach(&mut self, path: PathBuf, client: &Client, temporary: bool) -> Task<App> {
        if !matches!(self.upload, Upload::Idle) || self.sending {
            if temporary {
                let _ = std::fs::remove_file(&path);
            }
            self.error = Some("Só um anexo por mensagem.".to_owned());
            return Task::none();
        }
        self.start_upload(path, client, temporary)
    }

    fn start_upload(&mut self, path: PathBuf, client: &Client, temporary: bool) -> Task<App> {
        let name = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        (self.upload, self.error) = (Upload::sending(name), None);
        upload(client.clone(), self.channel, path, temporary)
    }

    fn failed(&mut self, e: Error, what: &str) -> Task<App> {
        if e == Error::Unauthorized {
            return Task::done(App::Chat(self.channel, Msg::Expired));
        }
        self.error = Some(what.to_owned());
        Task::none()
    }

    /// Enquanto envia, o texto fica parado: a resposta limpa o campo.
    fn edit(&mut self, action: Action) {
        if self.sending && action.is_edit() {
            return;
        }
        let edit = action.is_edit();
        self.draft.perform(action);
        if !edit {
            return;
        }
        (self.error, self.pick, self.dismissed) = (None, 0, None);
        let text = self.draft.text();
        if !logic::fits(&text) {
            // Colou demais: corta no limite, como o `maxLength` da web.
            self.draft = text_editor::Content::with_text(&logic::cut(&text));
            self.draft.perform(Action::Move(Motion::DocumentEnd));
        }
    }

    fn send(&mut self, client: &Client) -> Task<App> {
        let text = self.draft.text();
        let content = text.trim();
        // Só o anexo, sem legenda, vale: é o caso mais comum de foto.
        let attachment = match &self.upload {
            Upload::Ready(uploaded) => Some(uploaded.clone()),
            Upload::Idle => None,
            Upload::Picking | Upload::Sending { .. } => return Task::none(),
        };
        if self.sending || (content.is_empty() && attachment.is_none()) || !logic::fits(content) {
            return Task::none();
        }
        self.sending = true;
        self.error = None;
        let (client, channel, content) = (client.clone(), self.channel, content.to_owned());
        Task::future(async move {
            let sent = client
                .send_message(channel, &content, attachment.as_ref())
                .await;
            App::Chat(channel, Msg::Sent(sent))
        })
    }

    /// Baixa as imagens que apareceram, uma vez cada.
    fn fetch_images(&mut self, client: &Client) -> Task<App> {
        let channel = self.channel;
        let new: Vec<(i64, String)> = self
            .timeline
            .messages
            .iter()
            .filter(|m| !self.images.contains_key(&m.id))
            .filter_map(|m| Some((m.id, m.attachment.as_ref()?)))
            .filter(|(_, a)| a.kind == Kind::Image && a.size() <= MAX_IMAGEM)
            .map(|(id, a)| (id, a.url.clone()))
            .collect();
        Task::batch(new.into_iter().map(|(id, url)| {
            self.images.insert(id, Picture::Loading);
            let client = client.clone();
            Task::future(async move {
                let picture = match client.attachment(&url, MAX_IMAGEM as usize).await {
                    Ok(bytes) => tokio::task::spawn_blocking(move || logic::thumbnail(&bytes))
                        .await
                        .ok()
                        .flatten()
                        .map(|(w, h, rgba)| (image::Handle::from_rgba(w, h, rgba), w, h)),
                    Err(_) => None,
                };
                App::Chat(channel, Msg::Image(id, picture))
            })
        }))
    }

    /// Um editor por mensagem com texto, criado uma vez e solto quando ela sai.
    fn sync(&mut self) {
        let ids: HashSet<i64> = self.timeline.messages.iter().map(|m| m.id).collect();
        self.texts.retain(|id, _| ids.contains(id));
        self.images.retain(|id, _| ids.contains(id));
        for m in self
            .timeline
            .messages
            .iter()
            .filter(|m| !m.content.is_empty())
        {
            self.texts
                .entry(m.id)
                .or_insert_with(|| text_editor::Content::with_text(&m.content));
        }
    }
}

impl Upload {
    fn sending(name: String) -> Self {
        Self::Sending {
            name,
            sent: 0,
            total: 0,
        }
    }
}

/// Lê o arquivo fora da thread da interface e sobe, avisando o andamento. `temporary` apaga o
/// arquivo assim que lido.
fn upload(client: Client, channel: i64, path: PathBuf, temporary: bool) -> Task<App> {
    let run = iced::stream::channel(8, async move |mut out| {
        let result = async {
            let read = tokio::task::spawn_blocking(move || {
                let read = logic::read_attachment(&path);
                if temporary {
                    let _ = std::fs::remove_file(&path);
                }
                read
            });
            let (name, bytes) = read.await.map_err(|e| e.to_string())??;
            let mut progress = out.clone();
            let sent = move |sent, total| {
                let _ = progress.try_send(Msg::Progress(sent, total));
            };
            client
                .upload(&name, bytes, sent)
                .await
                .map_err(|e| match e {
                    Error::Server(413) => "O arquivo passa de 95 MB.".to_owned(),
                    Error::Unauthorized => "Sua sessão expirou. Entre de novo.".to_owned(),
                    _ => "Não foi possível enviar o arquivo.".to_owned(),
                })
        };
        let _ = out.send(Msg::Uploaded(result.await)).await;
    });
    Task::run(run, move |msg| App::Chat(channel, msg))
}

/// Chave da assinatura: o canal e a sessão do cliente.
struct Feed(Client, i64);

impl Hash for Feed {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // O cookie entra: trocar a senha dá um novo, e a assinatura velha não entra mais.
        (self.1, self.0.session_key()).hash(state);
    }
}

fn feed(Feed(client, channel): &Feed) -> impl Stream<Item = App> + use<> {
    let channel = *channel;
    logic::live(client.clone(), channel).map(move |live| App::Chat(channel, Msg::Live(live)))
}

/// Com a lista presa no pé, deslocamento zero é a mensagem mais nova.
fn to_bottom() -> Task<App> {
    operation::scroll_to(
        LISTA,
        AbsoluteOffset {
            x: None,
            y: Some(0.0),
        },
    )
}

pub fn view<'a>(m: &'a Main, chat: &'a Chat) -> Element<'a, App> {
    let channel = chat.channel;
    let close = button(container(icon(CLOSE, 16.0, fg2())).center(30))
        .padding(0)
        .style(theme::ghost)
        .on_press(App::Chat(channel, Msg::Close));
    let lost = chat
        .lost
        .then(|| text("Reconectando…").size(12.5).color(idle()));
    let header = container(
        row![
            icon(HASH, 18.0, fg3()),
            text(&chat.name).size(16.5).font(theme::SEMIBOLD),
            space().width(Length::Fill),
        ]
        .push(lost)
        .push(close)
        .spacing(8)
        .align_y(Alignment::Center),
    )
    .padding([10, 16])
    .width(Length::Fill);

    let empty = |label| -> Element<'a, App> {
        container(text(label).size(14).color(fg2()))
            .center(Length::Fill)
            .into()
    };
    let body = if chat.timeline.messages.is_empty() {
        match (chat.loaded, &chat.error) {
            (false, None) => empty("Carregando mensagens…"),
            (false, Some(error)) => {
                let retry = button(text("Tentar de novo").size(13.5))
                    .padding([7, 16])
                    .style(theme::outline)
                    .on_press(App::Chat(channel, Msg::Retry));
                container(
                    column![text(error).size(14).color(fg2()), retry]
                        .spacing(12)
                        .align_x(Alignment::Center),
                )
                .center(Length::Fill)
                .into()
            }
            (true, _) => empty("Nenhuma mensagem ainda."),
        }
    } else {
        list(m, chat)
    };
    let divider = container(space())
        .width(Length::Fill)
        .height(1)
        .style(theme::fill(edge()));
    container(column![header, divider, body, composer(m, chat)])
        .width(Length::Fill)
        .height(Length::Fill)
        .style(theme::fill(bg()))
        .into()
}

fn list<'a>(m: &'a Main, chat: &'a Chat) -> Element<'a, App> {
    let channel = chat.channel;
    let more = chat.timeline.has_more.then(|| {
        let label = if chat.loading_more {
            "Carregando…"
        } else {
            "Carregar mais"
        };
        container(
            button(text(label).size(13.5))
                .padding([7, 16])
                .style(theme::outline)
                .on_press_maybe((!chat.loading_more).then_some(App::Chat(channel, Msg::More))),
        )
        .center_x(Length::Fill)
        .padding(Padding {
            top: 4.0,
            bottom: 8.0,
            ..Padding::ZERO
        })
    });
    let rows = chat
        .timeline
        .messages
        .iter()
        .enumerate()
        .map(|(index, message)| message_row(m, chat, index, message));
    let items = Column::new().push(more).extend(rows).padding(Padding {
        top: 8.0,
        right: 14.0,
        bottom: 12.0,
        left: 10.0,
    });
    // Pouca mensagem fica embaixo, junto do campo, como no Discord.
    let scroll = container(
        scrollable(items)
            .id(LISTA)
            .anchor_bottom()
            .on_scroll(move |v| App::Chat(channel, Msg::Scrolled(v.absolute_offset().y <= NO_FIM)))
            .style(theme::thin_scroll),
    )
    .width(Length::Fill)
    .align_bottom(Length::Fill);
    // A camada de cima fica sempre, vazia sem aviso: o iced liga a posição da rolagem ao lugar
    // na árvore, e trocar a lista de lugar a mandaria pro fim.
    let new: Element<'a, App> = if chat.unread {
        let label = row![
            icon(ARROW_DOWN, 14.0, fg()),
            text("Novas mensagens").size(13.5).font(theme::SEMIBOLD),
        ]
        .spacing(6)
        .align_y(Alignment::Center);
        let jump = button(label)
            .padding([7, 14])
            .style(theme::primary)
            .on_press(App::Chat(channel, Msg::JumpToNew));
        container(jump)
            .center_x(Length::Fill)
            .align_bottom(Length::Fill)
            .padding(Padding {
                bottom: 14.0,
                ..Padding::ZERO
            })
            .into()
    } else {
        space().into()
    };
    stack![scroll, new].into()
}

fn message_row<'a>(
    m: &'a Main,
    chat: &'a Chat,
    index: usize,
    message: &'a Message,
) -> Element<'a, App> {
    let (channel, id) = (chat.channel, message.id);
    let starts = chat.timeline.starts_group(index);
    let hovered = chat.hover == Some(id);

    let mut body = Column::new().spacing(4);
    if let Some(content) = chat.texts.get(&id) {
        let selectable = text_editor(content)
            .highlight_with::<Mentions>(chat.everyone.clone(), purple)
            .on_action(move |action| App::Chat(channel, Msg::Select(id, action)))
            .size(TEXTO)
            .padding(0)
            .style(read_only);
        let found = mention_ranges(&message.content, &chat.everyone);
        if found.is_empty() {
            body = body.push(selectable);
        } else {
            // Camada de baixo com o mesmo texto e tamanho, só com o fundo das menções: o editor
            // por cima segue selecionável. As duas quebram linha igual.
            body = body.push(stack![
                mention_layer(&message.content, &found, pill),
                selectable
            ]);
        }
    }
    if let Some(links) = link_buttons(channel, &message.content) {
        body = body.push(links);
    }
    if let Some(attachment) = &message.attachment {
        body = body.push(attachment_view(chat, id, attachment));
    }

    let name = message.author_name.as_str();
    let gutter: Element<'a, App> = if starts {
        avatar::view(name, m.avatar(name), ROSTO)
    } else if hovered {
        text(clock(message.created_at))
            .size(10.5)
            .color(fg3())
            .center()
            .width(ROSTO)
            .into()
    } else {
        space().width(ROSTO).into()
    };
    let main: Element<'a, App> = if starts {
        let meta = row![
            text(name).size(15).font(theme::SEMIBOLD).color(fg()),
            text(when(message.created_at)).size(11.5).color(fg3()),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        column![meta, body].spacing(3).into()
    } else {
        body.into()
    };
    let confirming = chat.confirm == Some(id);
    let delete = (can_delete(&m.user, message) && (hovered || confirming))
        .then(|| delete_actions(channel, id, confirming));
    let line = row![container(gutter).width(ROSTO), main]
        .push(delete)
        .spacing(14)
        .align_y(Alignment::Start);
    let cell = container(line)
        .padding(if starts { [5, 8] } else { [1, 8] })
        .width(Length::Fill)
        .style(move |_| container::Style {
            background: hovered.then_some(Background::Color(wash())),
            border: border::rounded(9),
            ..Default::default()
        });
    let cell = mouse_area(cell)
        .on_enter(App::Chat(channel, Msg::Hover(id, true)))
        .on_exit(App::Chat(channel, Msg::Hover(id, false)));
    if starts && index > 0 {
        column![space().height(10), cell].into()
    } else {
        cell.into()
    }
}

/// Links da mensagem como botões "Abrir link · domínio" embaixo dela. O texto vem de um
/// editor só de leitura, que não sabe de clique em trecho: o botão deixa o texto selecionável.
fn link_buttons(channel: i64, content: &str) -> Option<Element<'_, App>> {
    const MAX: usize = 4;
    let found = logic::links(content);
    if found.is_empty() {
        return None;
    }
    let buttons = found.into_iter().take(MAX).map(|link| {
        let host: String = logic::host(link).chars().take(40).collect();
        let label = button(text(format!("Abrir link · {host}")).size(12.5))
            .padding([3, 10])
            .style(theme::outline)
            .on_press(App::Chat(channel, Msg::OpenLink(link.to_owned())));
        // O endereço inteiro no tooltip: o domínio sozinho esconde pra onde o link vai.
        tipped(label.into(), link)
    });
    Some(Row::with_children(buttons).spacing(6).wrap().into())
}

/// Estimativa de que o texto cabe no campo sem rolar: poucas linhas, contando a quebra como
/// uma a cada `CHARS_LINHA` letras. Janela bem estreita pode errar pra menos.
fn short(text: &str) -> bool {
    const CHARS_LINHA: usize = 28;
    let rows: usize = text
        .lines()
        .map(|l| l.chars().count().div_ceil(CHARS_LINHA).max(1))
        .sum();
    rows <= 5
}

/// Cor do `@nome` no editor.
fn purple(_: &(), _: &Theme) -> iced::advanced::text::highlighter::Format<iced::Font> {
    iced::advanced::text::highlighter::Format {
        color: Some(accent2()),
        font: None,
    }
}

/// Texto invisível com o mesmo tamanho do editor, e `marked` aplicado em cada menção: o
/// fundo ou o sublinhado que o `Format` do editor não faz.
/// Fundo roxo da menção, na mensagem e no campo.
fn pill(s: Span<'_, (), iced::Font>) -> Span<'_, (), iced::Font> {
    s.background(Background::Color(pilula()))
        .border(border::rounded(4))
}

fn mention_layer<'a>(
    content: &str,
    found: &[Range<usize>],
    marked: fn(Span<'a, (), iced::Font>) -> Span<'a, (), iced::Font>,
) -> Element<'a, App> {
    let hidden = |s: &str| span(s.to_owned()).color(Color::TRANSPARENT);
    let mut spans = Vec::new();
    let mut from = 0;
    for r in found {
        spans.push(hidden(&content[from..r.start]));
        spans.push(marked(hidden(&content[r.clone()])));
        from = r.end;
    }
    spans.push(hidden(&content[from..]));
    rich_text::<(), App, Theme, iced::Renderer>(spans)
        .size(TEXTO)
        .width(Length::Fill)
        .into()
}

/// Pinta de roxo claro o `@nome` de cada linha do editor, com as regras de `mention_ranges`.
struct Mentions {
    names: Vec<String>,
    line: usize,
}

impl text::Highlighter for Mentions {
    type Settings = Vec<String>;
    type Highlight = ();
    type Iterator<'a> = std::vec::IntoIter<(Range<usize>, ())>;

    fn new(names: &Vec<String>) -> Self {
        Self {
            names: names.clone(),
            line: 0,
        }
    }

    fn update(&mut self, names: &Vec<String>) {
        self.names.clone_from(names);
    }

    fn change_line(&mut self, line: usize) {
        self.line = self.line.min(line);
    }

    fn highlight_line(&mut self, line: &str) -> Self::Iterator<'_> {
        self.line += 1;
        let found = mention_ranges(line, &self.names);
        found
            .into_iter()
            .map(|r| (r, ()))
            .collect::<Vec<_>>()
            .into_iter()
    }

    fn current_line(&self) -> usize {
        self.line
    }
}

/// Onde estão as menções em `content` (bytes, com o `@`). Mesma regra do servidor: `@` fora
/// de palavra, mais um nome que existe, o mais longo primeiro, sem letra, número ou `_` logo
/// depois. Maiúscula e minúscula contam.
fn mention_ranges(content: &str, names: &[String]) -> Vec<Range<usize>> {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut by_length: Vec<&str> = names.iter().map(String::as_str).collect();
    by_length.sort_by_key(|n| std::cmp::Reverse(n.len()));
    let mut found: Vec<Range<usize>> = Vec::new();
    for (at, _) in content.match_indices('@') {
        if found.last().is_some_and(|r| at < r.end) {
            continue;
        }
        if content[..at].chars().next_back().is_some_and(word) {
            continue;
        }
        let after = &content[at + 1..];
        let name = by_length.iter().find(|n| {
            !n.is_empty()
                && after.starts_with(**n)
                && !after[n.len()..].chars().next().is_some_and(word)
        });
        if let Some(n) = name {
            found.push(at..at + 1 + n.len());
        }
    }
    found
}

/// A própria mensagem, ou qualquer uma pra admin. O servidor confere de novo.
fn can_delete(user: &User, message: &Message) -> bool {
    user.is_admin || message.author_id == Some(user.id)
}

/// Apagar não tem volta: o primeiro clique só pergunta.
fn delete_actions<'a>(channel: i64, id: i64, confirming: bool) -> Element<'a, App> {
    let small = |label, style: fn(&Theme, button::Status) -> button::Style, msg| {
        button(text(label).size(12.5))
            .padding([3, 10])
            .style(style)
            .on_press(App::Chat(channel, msg))
    };
    if !confirming {
        let trash = button(container(icon(TRASH, 16.0, fg3())).center(26))
            .padding(0)
            .style(delete_style)
            .on_press(App::Chat(channel, Msg::AskDelete(id)));
        return tipped(trash.into(), "Apagar mensagem");
    }
    row![
        text("Apagar a mensagem?").size(12.5).color(fg2()),
        small("Apagar", theme::danger, Msg::Delete(id)),
        small("Cancelar", theme::ghost, Msg::CancelDelete),
    ]
    .spacing(6)
    .align_y(Alignment::Center)
    .into()
}

fn delete_style(_: &Theme, status: button::Status) -> button::Style {
    let hot = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: hot.then_some(Background::Color(red_soft())),
        text_color: if hot { red() } else { fg3() },
        border: border::rounded(8),
        ..Default::default()
    }
}

/// Imagem na mensagem; o resto, e a imagem que não deu pra mostrar, vira um cartão. Clique
/// abre no app do sistema.
fn attachment_view<'a>(chat: &'a Chat, id: i64, attachment: &'a Attachment) -> Element<'a, App> {
    let open = App::Chat(chat.channel, Msg::OpenFile(id));
    let opening = chat.opening.contains(&id);
    match chat.images.get(&id) {
        Some(Picture::Ready(handle, w, h)) => {
            let scale = (IMAGEM.0 / *w as f32).min(IMAGEM.1 / *h as f32).min(1.0);
            let picture = image(handle.clone())
                .width(*w as f32 * scale)
                .height(*h as f32 * scale)
                .border_radius(8);
            return button(picture)
                .padding(0)
                .style(|_, _| button::Style::default())
                .on_press_maybe((!opening).then_some(open))
                .into();
        }
        Some(Picture::Loading) => {
            return container(text("Carregando imagem…").size(13).color(fg3()))
                .center_x(240)
                .center_y(150)
                .style(chip)
                .into();
        }
        Some(Picture::Failed) | None => {}
    }
    let kind = match attachment.kind {
        Kind::Image => "Imagem",
        Kind::Video => "Vídeo",
        Kind::Audio => "Áudio",
        Kind::File => "Arquivo",
    };
    let label = column![
        text(&attachment.name)
            .size(14)
            .font(theme::MEDIUM)
            .color(fg()),
        text(format!("{kind} · {}", size(attachment.size())))
            .size(12)
            .color(fg3()),
    ]
    .spacing(2);
    let action = button(text(if opening { "Abrindo…" } else { "Abrir" }).size(13.5))
        .padding([6, 14])
        .style(theme::outline)
        .on_press_maybe((!opening).then_some(open));
    container(row![label, action].spacing(18).align_y(Alignment::Center))
        .padding([8, 12])
        .style(chip)
        .into()
}

fn composer<'a>(m: &'a Main, chat: &'a Chat) -> Element<'a, App> {
    let channel = chat.channel;
    let suggestions = chat.suggestions();
    let listed = suggestions.is_some();
    let editor = text_editor(&chat.draft)
        .id(COMPOSER)
        .placeholder(format!("Conversar em #{}", chat.name))
        .highlight_with::<Mentions>(chat.everyone.clone(), purple)
        .on_action(move |action| App::Chat(channel, Msg::Draft(action)))
        .key_binding(move |key| editor_keys(key, channel, listed))
        .size(TEXTO)
        .padding([9, 0])
        .max_height(140)
        .style(read_only);
    // Pílula por baixo das menções, igual à da mensagem, só com o campo curto: se rolar,
    // desalinharia. O `stack` fica sempre, com a camada vazia sem menção: o iced liga o
    // estado ao lugar na árvore, e trocar o editor de lugar tirava o foco ao digitar.
    let draft = chat.draft.text();
    let found = mention_ranges(&draft, &chat.everyone);
    let under: Element<'_, App> = if found.is_empty() || !short(&draft) {
        space().into()
    } else {
        let under = mention_layer(&draft, &found, pill);
        container(under).padding([9, 0]).into()
    };
    let editor = stack![editor].push_under(under).width(Length::Fill);
    let idle = matches!(chat.upload, Upload::Idle);
    let attached = matches!(chat.upload, Upload::Ready(_));
    let typed = !chat.draft.text().trim().is_empty();
    let ready = !chat.sending && (idle || attached) && (typed || attached);
    let enabled = idle && !chat.sending;
    let attach =
        button(container(icon(CLIP, 20.0, if enabled { fg2() } else { fg3() })).center(34))
            .padding(0)
            .style(theme::ghost)
            .on_press_maybe(enabled.then_some(App::Chat(channel, Msg::Attach)));
    let attach = tipped(attach.into(), "Anexar arquivo");
    let send = button(
        text(if chat.sending {
            "Enviando…"
        } else {
            "Enviar"
        })
        .size(14)
        .font(theme::SEMIBOLD),
    )
    .padding([8, 16])
    .style(theme::primary)
    .on_press_maybe(ready.then_some(App::Chat(channel, Msg::Send)));
    let card = container(
        row![attach, editor, send]
            .spacing(10)
            .align_y(Alignment::End),
    )
    .padding(Padding {
        top: 5.0,
        right: 6.0,
        bottom: 5.0,
        left: 6.0,
    })
    .style(|_| container::Style {
        background: Some(bg2().into()),
        border: Border {
            color: edge2(),
            width: 1.0,
            radius: 14.0.into(),
        },
        ..Default::default()
    });
    // Lista vazia e sem carregar: o erro já está no meio da tela, com o botão de tentar de novo.
    let in_body = !chat.loaded && chat.timeline.messages.is_empty();
    let error = chat
        .error
        .as_deref()
        .filter(|_| !in_body)
        .map(|e| text(e).size(13.5).color(red()));
    let upload: Option<Element<'_, App>> = match &chat.upload {
        Upload::Idle => None,
        Upload::Picking => Some(text("Escolhendo o arquivo…").size(13).color(fg2()).into()),
        Upload::Sending { name, sent, total } => {
            let done = if *total == 0 {
                0.0
            } else {
                *sent as f32 / *total as f32
            };
            let label = format!("Enviando {name}… {:.0}%", done * 100.0);
            Some(
                row![
                    text(label).size(13).color(fg2()),
                    progress_bar(0.0..=1.0, done).girth(6).length(Length::Fill),
                ]
                .spacing(12)
                .align_y(Alignment::Center)
                .into(),
            )
        }
        Upload::Ready(uploaded) => {
            let remove = button(container(icon(CLOSE, 12.0, fg2())).center(22))
                .padding(0)
                .style(theme::ghost)
                .on_press(App::Chat(channel, Msg::Unattach));
            let label = format!("{} · {}", uploaded.name, size(uploaded.size));
            Some(
                container(
                    row![text(label).size(13).color(fg()), remove]
                        .spacing(6)
                        .align_y(Alignment::Center),
                )
                .padding(Padding {
                    top: 4.0,
                    right: 6.0,
                    bottom: 4.0,
                    left: 10.0,
                })
                .style(chip)
                .into(),
            )
        }
    };
    let mentions = suggestions.map(|(_, names)| mention_list(m, chat, &names));
    // O campo fica sempre no mesmo lugar da árvore: com a lista do `@` entrando antes dele na
    // mesma coluna, o iced recriava o editor e o foco sumia ao digitar o `@`.
    let above = error.is_some() || upload.is_some() || mentions.is_some();
    let above = column![]
        .push(error)
        .push(upload)
        .push(mentions)
        .spacing(6)
        .padding(Padding {
            bottom: if above { 6.0 } else { 0.0 },
            ..Padding::ZERO
        });
    column![above, card]
        .padding(Padding {
            top: 4.0,
            right: 16.0,
            bottom: 16.0,
            left: 16.0,
        })
        .into()
}

/// Lista do `@` sobre o campo, com a linha marcada em destaque.
fn mention_list<'a>(m: &'a Main, chat: &Chat, names: &[&'a str]) -> Element<'a, App> {
    let channel = chat.channel;
    let current = chat.pick.min(names.len().saturating_sub(1));
    let rows = names.iter().enumerate().map(|(i, name)| {
        let line = row![
            avatar::view(name, m.avatar(name), 22.0),
            text(*name)
                .size(14)
                .font(theme::MEDIUM)
                .wrapping(Wrapping::None),
        ]
        .spacing(10)
        .align_y(Alignment::Center);
        let item = button(line)
            .padding([5, 10])
            .width(Length::Fill)
            .style(theme::nav_item(i == current))
            .on_press(App::Chat(channel, Msg::Mention(Suggest::At(i))));
        mouse_area(item)
            .on_enter(App::Chat(channel, Msg::Mention(Suggest::Hover(i))))
            .into()
    });
    container(Column::with_children(rows).spacing(2))
        .padding(4)
        .width(MENU)
        .style(|_| container::Style {
            background: Some(bg2().into()),
            border: Border {
                color: edge2(),
                width: 1.0,
                radius: 12.0.into(),
            },
            ..Default::default()
        })
        .into()
}

/// Com a lista do `@` aberta, setas, Tab e Enter são dela, e Esc fecha: Enter não envia.
fn editor_keys(key: KeyPress, channel: i64, listed: bool) -> Option<Binding<App>> {
    let focused = matches!(key.status, text_editor::Status::Focused { .. });
    if listed && focused && key.modifiers.is_empty() {
        let step = match key.key.as_ref() {
            Key::Named(Named::ArrowUp) => Some(Suggest::Prev),
            Key::Named(Named::ArrowDown) => Some(Suggest::Next),
            Key::Named(Named::Enter | Named::Tab) => Some(Suggest::Accept),
            Key::Named(Named::Escape) => Some(Suggest::Dismiss),
            _ => None,
        };
        if let Some(step) = step {
            return Some(Binding::Custom(App::Chat(channel, Msg::Mention(step))));
        }
    }
    enter_sends(key, channel)
}

/// O que entra no campo ao mencionar alguém: o nome com `@` e um espaço pra seguir escrevendo,
/// separado por outro espaço do texto que já estava antes do cursor.
fn mention_text(before: &str, name: &str) -> String {
    let glued = before
        .chars()
        .next_back()
        .is_some_and(|c| !c.is_whitespace());
    format!("{}@{name} ", if glued { " " } else { "" })
}

/// `@` com começo de nome logo antes da coluna `column` (em bytes) da linha: devolve onde o
/// `@` está e o que vem depois dele. O `@` tem de abrir a linha ou vir depois de espaço
/// (`a@b` é e-mail), e o começo não pode terminar em espaço: quem digitou "@Ana " já seguiu
/// escrevendo, e a lista não pode tomar o Enter dela.
fn find_mention(line: &str, column: usize) -> Option<(usize, &str)> {
    let before = line.get(..column)?;
    let at = before.rfind('@')?;
    if !before[..at]
        .chars()
        .next_back()
        .is_none_or(char::is_whitespace)
    {
        return None;
    }
    let prefix = &before[at + 1..];
    if prefix.ends_with(char::is_whitespace) || prefix.chars().count() > MAX_PREFIXO {
        return None;
    }
    Some((at, prefix))
}

/// Quem combina com o começo digitado, sem ligar pra maiúscula: primeiro os que começam
/// assim, depois os que só contêm. Na ordem da lista do servidor dentro de cada grupo.
fn rank<'a>(names: &'a [String], prefix: &str) -> Vec<&'a str> {
    let wanted = prefix.to_lowercase();
    let (mut starts, mut contains) = (Vec::new(), Vec::new());
    for name in names {
        let lower = name.to_lowercase();
        if lower.starts_with(&wanted) {
            starts.push(name.as_str());
        } else if lower.contains(&wanted) {
            contains.push(name.as_str());
        }
    }
    starts.extend(contains);
    starts.truncate(SUGESTOES);
    starts
}

/// Enter envia; Shift+Enter quebra a linha, como na web.
fn enter_sends(key: KeyPress, channel: i64) -> Option<Binding<App>> {
    let focused = matches!(key.status, text_editor::Status::Focused { .. });
    match key.key.as_ref() {
        Key::Named(Named::Enter) if focused && !key.modifiers.shift() => {
            Some(Binding::Custom(App::Chat(channel, Msg::Send)))
        }
        // O colar padrão do campo só lê texto: vai por `Msg::Paste`, que olha a imagem antes.
        _ => match Binding::from_key_press(key) {
            Some(Binding::Paste) => Some(Binding::Custom(App::Chat(channel, Msg::Paste))),
            binding => binding,
        },
    }
}

/// Editor sem borda nem fundo: parece texto, mas deixa selecionar.
fn read_only(_: &Theme, _: text_editor::Status) -> text_editor::Style {
    text_editor::Style {
        background: Background::Color(Color::TRANSPARENT),
        border: Border::default(),
        placeholder: fg3(),
        value: if theme::mode() == ThemeMode::Dark {
            Color::from_rgb8(0xe8, 0xe8, 0xea)
        } else {
            fg()
        },
        selection: selecao(),
    }
}

fn chip(_: &Theme) -> container::Style {
    container::Style {
        background: Some(bg2().into()),
        border: Border {
            color: edge(),
            width: 1.0,
            radius: 10.0.into(),
        },
        ..Default::default()
    }
}

fn size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    match bytes as f64 {
        b if b < KB => format!("{bytes} B"),
        b if b < KB * KB => format!("{:.0} KB", b / KB),
        b => format!("{:.1} MB", b / (KB * KB)),
    }
}

/// Data e hora local do cabeçalho do grupo: "Hoje 19:13", "Ontem 19:13", ou a data.
fn when(ms: i64) -> String {
    use chrono::{DateTime, Local};
    DateTime::from_timestamp_millis(ms)
        .map(|at| at.with_timezone(&Local).naive_local())
        .map_or_else(String::new, |at| relative(at, Local::now().date_naive()))
}

/// `at` e `today` no mesmo fuso, pra o teste não depender do relógio nem do fuso da máquina.
fn relative(at: chrono::NaiveDateTime, today: chrono::NaiveDate) -> String {
    let clock = at.format("%H:%M");
    match (today - at.date()).num_days() {
        0 => format!("Hoje {clock}"),
        1 => format!("Ontem {clock}"),
        _ => at.format("%d/%m/%Y %H:%M").to_string(),
    }
}

pub(super) fn clock(ms: i64) -> String {
    use chrono::{DateTime, Local};
    DateTime::from_timestamp_millis(ms)
        .map(|at| at.with_timezone(&Local).format("%H:%M").to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::super::{Screen, Tab};
    use super::*;
    use crate::api::{ChannelKind, User};
    use crate::config::Config;

    fn msg(id: i64, author: &str, minute: i64, content: &str) -> Message {
        Message {
            id,
            author_id: Some(author.len() as i64),
            author_name: author.into(),
            content: content.into(),
            created_at: 1_700_000_000_000 + minute * 60_000,
            attachment: None,
        }
    }

    pub(super) fn app() -> super::super::App {
        let mut a = super::super::App {
            config: Config::default(),
            screen: Screen::Connecting,
            minimized: false,
            news: false,
            news_testing: false,
            window: Some(iced::window::Id::unique()),
        };
        let user = User {
            id: 3,
            username: "Opedro".into(),
            is_admin: false,
            avatar_url: None,
        };
        let _ = a.enter_main("https://a.b".into(), None, user, true);
        let m = main(&mut a);
        m.channels = vec![
            Channel {
                id: 1,
                name: "geral".into(),
                slug: "geral".into(),
                kind: ChannelKind::Text,
            },
            Channel {
                id: 2,
                name: "Call".into(),
                slug: "call".into(),
                kind: ChannelKind::Voice,
            },
        ];
        a
    }

    pub(super) fn main(a: &mut super::super::App) -> &mut Main {
        match &mut a.screen {
            Screen::Main(m) => m,
            _ => panic!("fora da tela principal"),
        }
    }

    fn chat(a: &mut super::super::App) -> &mut Chat {
        main(a).chat.as_mut().expect("chat aberto")
    }

    #[test]
    fn canal_de_texto_abre_e_canal_de_voz_fecha() {
        let mut a = app();
        let _ = a.update(App::Chat(2, Msg::Open));
        assert!(main(&mut a).chat.is_none(), "canal de voz não abre chat");
        let _ = a.update(App::Chat(1, Msg::Open));
        assert_eq!(chat(&mut a).channel, 1);
        let page = Page {
            messages: vec![msg(1, "ana", 0, "oi"), msg(2, "ana", 1, "")],
            has_more: false,
        };
        let _ = a.update(App::Chat(1, Msg::Loaded(Ok(Window::first(page)))));
        // Só a que tem texto ganha editor.
        assert_eq!(chat(&mut a).texts.len(), 1);
        // Resposta de outro canal não entra.
        let _ = a.update(App::Chat(9, Msg::Sent(Ok(msg(3, "ana", 2, "x")))));
        assert_eq!(chat(&mut a).timeline.messages.len(), 2);
        // Configurações abrem por cima e não fecham o chat.
        let _ = a.update(App::OpenSettings(Tab::About));
        let _ = a.update(App::CloseSettings);
        assert!(main(&mut a).chat.is_some());
        let _ = a.update(App::JoinChannel("call".into()));
        assert!(main(&mut a).chat.is_none());
    }

    #[test]
    fn enter_envia_e_shift_enter_quebra_linha() {
        let mut a = app();
        let _ = a.update(App::Chat(1, Msg::Open));
        let c = chat(&mut a);
        for ch in "oi".chars() {
            c.edit(Action::Edit(text_editor::Edit::Insert(ch)));
        }
        let focused = text_editor::Status::Focused { is_hovered: false };
        let key = |shift| KeyPress {
            key: Key::Named(Named::Enter),
            modified_key: Key::Named(Named::Enter),
            physical_key: iced::keyboard::key::Physical::Code(iced::keyboard::key::Code::Enter),
            modifiers: if shift {
                iced::keyboard::Modifiers::SHIFT
            } else {
                iced::keyboard::Modifiers::empty()
            },
            text: None,
            status: focused,
        };
        assert!(matches!(
            enter_sends(key(false), 1),
            Some(Binding::Custom(App::Chat(1, Msg::Send)))
        ));
        assert!(matches!(enter_sends(key(true), 1), Some(Binding::Enter)));

        let _ = c.update(Msg::Send, &Client::new("https://a.b", None));
        assert!(c.sending);
        // Enquanto envia, digitar não muda o campo; a resposta limpa.
        c.edit(Action::Edit(text_editor::Edit::Insert('!')));
        assert_eq!(c.draft.text(), "oi");
        let _ = c.update(
            Msg::Sent(Ok(msg(5, "Opedro", 0, "oi"))),
            &Client::new("https://a.b", None),
        );
        assert!(!c.sending);
        assert_eq!(c.draft.text(), "");
        assert_eq!(c.timeline.messages.len(), 1);
    }

    #[test]
    fn arroba_so_vale_no_comeco_ou_depois_de_espaco() {
        let ok = |line, col| find_mention(line, col);
        assert_eq!(ok("@an", 3), Some((0, "an")));
        assert_eq!(ok("@", 1), Some((0, "")));
        assert_eq!(ok("oi @an", 6), Some((3, "an")));
        assert_eq!(ok("oi\t@an", 6), Some((3, "an")));
        // Só conta até o cursor: o resto da linha não entra.
        assert_eq!(ok("oi @ana tchau", 6), Some((3, "an")));
        // E-mail, arroba colado, e começo que já terminou em espaço.
        assert_eq!(ok("a@b", 3), None);
        assert_eq!(ok("fulano@dominio.com", 18), None);
        assert_eq!(ok("@@an", 4), None);
        assert_eq!(ok("@Ana ", 5), None);
        assert_eq!(ok("sem nada", 8), None);
        // Vale o último `@` antes do cursor.
        assert_eq!(ok("@ana @bi", 8), Some((5, "bi")));
        // Acento: a coluna é em bytes, e no meio de um caractere não acha nada.
        assert_eq!(ok("ação @zé", "ação @zé".len()), Some((7, "zé")));
        assert_eq!(ok("@zé", 3), None);
        assert_eq!(ok("@zé", 100), None);
        let longo = format!("@{}", "a".repeat(40));
        assert_eq!(find_mention(&longo, longo.len()), None);
    }

    #[test]
    fn lista_do_arroba_poe_quem_comeca_primeiro_e_corta_em_seis() {
        let nomes: Vec<String> = [
            "Mariana",
            "Ana Maria",
            "Joana",
            "Bruno",
            "ANA",
            "Hugo",
            "Dana",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(
            rank(&nomes, "ana"),
            ["Ana Maria", "ANA", "Mariana", "Joana", "Dana"]
        );
        assert_eq!(rank(&nomes, "ANA M"), ["Ana Maria"]);
        assert_eq!(rank(&nomes, "zzz"), Vec::<&str>::new());
        // Sem começo nenhum, os seis primeiros.
        assert_eq!(rank(&nomes, "").len(), SUGESTOES);
        assert_eq!(rank(&nomes, "")[0], "Mariana");
    }

    fn membro(id: i64, username: &str) -> Member {
        Member {
            id,
            username: username.into(),
            avatar_url: None,
        }
    }

    fn digita(c: &mut Chat, texto: &str) {
        for ch in texto.chars() {
            c.edit(Action::Edit(text_editor::Edit::Insert(ch)));
        }
    }

    fn tecla(key: Named, modifiers: iced::keyboard::Modifiers) -> KeyPress {
        KeyPress {
            key: Key::Named(key),
            modified_key: Key::Named(key),
            physical_key: iced::keyboard::key::Physical::Code(iced::keyboard::key::Code::Enter),
            modifiers,
            text: None,
            status: text_editor::Status::Focused { is_hovered: false },
        }
    }

    #[test]
    fn aceitar_troca_pelo_nome_exato_e_enter_nao_envia_com_a_lista_aberta() {
        let mut a = app();
        let _ = a.update(App::Chat(1, Msg::Open));
        let c = chat(&mut a);
        let todos = [
            membro(1, "Opedro"),
            membro(2, "Ana Maria"),
            membro(3, "Zé da Silva"),
            membro(4, "Bruno"),
        ];
        c.set_members(&todos, "Opedro");
        assert_eq!(
            c.members,
            ["Ana Maria", "Zé da Silva", "Bruno"],
            "sem a própria pessoa"
        );
        let cliente = Client::new("https://a.b", None);

        digita(c, "oi @an");
        let (mention, nomes) = c.suggestions().expect("lista aberta");
        assert_eq!((mention.at, mention.prefix.as_str()), (3, "an"));
        assert_eq!(nomes, ["Ana Maria"]);
        let vazio = iced::keyboard::Modifiers::empty();
        let custom = |k| editor_keys(tecla(k, vazio), 1, true);
        assert!(matches!(
            custom(Named::Enter),
            Some(Binding::Custom(App::Chat(1, Msg::Mention(Suggest::Accept))))
        ));
        assert!(matches!(
            custom(Named::Tab),
            Some(Binding::Custom(App::Chat(1, Msg::Mention(Suggest::Accept))))
        ));
        assert!(matches!(
            custom(Named::ArrowDown),
            Some(Binding::Custom(App::Chat(1, Msg::Mention(Suggest::Next))))
        ));
        assert!(matches!(
            custom(Named::Escape),
            Some(Binding::Custom(App::Chat(
                1,
                Msg::Mention(Suggest::Dismiss)
            )))
        ));
        // Sem lista, ou com Shift, o Enter segue como era.
        assert!(matches!(
            editor_keys(tecla(Named::Enter, vazio), 1, false),
            Some(Binding::Custom(App::Chat(1, Msg::Send)))
        ));
        assert!(matches!(
            editor_keys(
                tecla(Named::Enter, iced::keyboard::Modifiers::SHIFT),
                1,
                true
            ),
            Some(Binding::Enter)
        ));

        let _ = c.update(Msg::Mention(Suggest::Accept), &cliente);
        assert_eq!(c.draft.text(), "oi @Ana Maria ");
        assert!(c.suggestions().is_none(), "terminou em espaço: fechou");
        assert_eq!(c.draft.cursor().position.column, "oi @Ana Maria ".len());

        // Mouse sobre uma linha escolhe ela: Tab e Enter aceitam a destacada.
        let seguinte = c.draft.text();
        c.draft = text_editor::Content::new();
        digita(c, "@");
        let _ = c.update(Msg::Mention(Suggest::Hover(2)), &cliente);
        assert_eq!(c.pick, 2);
        let _ = c.update(Msg::Mention(Suggest::Accept), &cliente);
        assert_eq!(c.draft.text(), "@Bruno ");
        c.draft = text_editor::Content::new();
        digita(c, &seguinte);

        // Acento e maiúscula: entra o nome do servidor, não o que foi digitado.
        digita(c, "e @zé");
        let _ = c.update(Msg::Mention(Suggest::At(0)), &cliente);
        assert_eq!(c.draft.text(), "oi @Ana Maria e @Zé da Silva ");
    }

    #[test]
    fn mencionar_da_lista_de_membros_cola_o_nome_no_cursor() {
        assert_eq!(mention_text("", "Ana"), "@Ana ");
        assert_eq!(mention_text("oi ", "Ana"), "@Ana ");
        assert_eq!(mention_text("oi", "Ana"), " @Ana ");
        let mut a = app();
        let _ = a.update(App::Chat(1, Msg::Open));
        let c = chat(&mut a);
        let _ = c.mention_member("Ana");
        assert_eq!(c.draft.text(), "@Ana ");
        digita(c, "oi");
        let _ = c.mention_member("Zé da Silva");
        assert_eq!(c.draft.text(), "@Ana oi @Zé da Silva ");
        // Cursor no fim do que foi colado, pra seguir escrevendo.
        digita(c, "!");
        assert_eq!(c.draft.text(), "@Ana oi @Zé da Silva !");
    }

    #[test]
    fn setas_dao_a_volta_esc_fecha_e_texto_novo_reabre() {
        let mut a = app();
        let _ = a.update(App::Chat(1, Msg::Open));
        let c = chat(&mut a);
        let todos = ["Ana", "Ari", "Bruno"].map(|n| membro(9, n));
        c.set_members(&todos, "Opedro");
        let cliente = Client::new("https://a.b", None);
        digita(c, "@a");
        assert_eq!(c.suggestions().unwrap().1, ["Ana", "Ari"]);
        let _ = c.update(Msg::Mention(Suggest::Next), &cliente);
        assert_eq!(c.pick, 1);
        let _ = c.update(Msg::Mention(Suggest::Next), &cliente);
        assert_eq!(c.pick, 0, "dá a volta");
        let _ = c.update(Msg::Mention(Suggest::Prev), &cliente);
        assert_eq!(c.pick, 1);
        let _ = c.update(Msg::Mention(Suggest::Accept), &cliente);
        assert_eq!(c.draft.text(), "@Ari ");

        // Apaga o espaço e o `i`: "@Ar" volta a listar; Esc fecha até haver texto novo.
        for _ in 0..2 {
            c.edit(Action::Edit(text_editor::Edit::Backspace));
        }
        assert_eq!(c.suggestions().unwrap().1, ["Ari"]);
        let _ = c.update(Msg::Mention(Suggest::Dismiss), &cliente);
        assert!(c.suggestions().is_none());
        c.edit(Action::Edit(text_editor::Edit::Backspace));
        assert_eq!(c.draft.text(), "@A");
        assert!(c.suggestions().is_some(), "texto novo reabre");

        // Com seleção, ou enquanto envia, nada abre.
        c.edit(Action::SelectAll);
        assert!(c.suggestions().is_none());
        c.edit(Action::Move(Motion::DocumentEnd));
        assert!(c.suggestions().is_some());
        c.sending = true;
        assert!(c.suggestions().is_none());
    }

    #[test]
    fn tempo_real_entra_sai_e_avisa_a_queda() {
        use crate::api::ChatEvent;
        let mut a = app();
        let _ = a.update(App::Chat(1, Msg::Open));
        let live = |l| App::Chat(1, Msg::Live(l));
        let _ = a.update(live(Live::Connected));
        assert!(chat(&mut a).live);
        let _ = a.update(live(Live::Event(ChatEvent::Created {
            message: msg(7, "ana", 0, "nova"),
        })));
        let _ = a.update(live(Live::Event(ChatEvent::Created {
            message: msg(7, "ana", 0, "nova"),
        })));
        assert_eq!(chat(&mut a).timeline.messages.len(), 1);
        assert!(chat(&mut a).texts.contains_key(&7));
        let _ = a.update(live(Live::Event(ChatEvent::Deleted { message_id: 7 })));
        assert!(chat(&mut a).timeline.messages.is_empty());
        assert!(chat(&mut a).texts.is_empty());
        let _ = a.update(live(Live::Lost));
        assert!(chat(&mut a).lost && !chat(&mut a).live);
        let _ = a.update(live(Live::Connected));
        assert!(!chat(&mut a).lost);
    }

    #[test]
    fn campo_corta_no_limite_e_texto_da_mensagem_nao_edita() {
        let mut a = app();
        let _ = a.update(App::Chat(1, Msg::Open));
        let c = chat(&mut a);
        c.edit(Action::Edit(text_editor::Edit::Paste(std::sync::Arc::new(
            "a".repeat(5000),
        ))));
        assert_eq!(c.draft.text().len(), logic::MAX_TEXTO);
        let page = Page {
            messages: vec![msg(1, "ana", 0, "texto fixo")],
            has_more: false,
        };
        let _ = c.update(
            Msg::Loaded(Ok(Window::first(page))),
            &Client::new("https://a.b", None),
        );
        let cliente = Client::new("https://a.b", None);
        let _ = c.update(Msg::Select(1, Action::SelectAll), &cliente);
        let _ = c.update(
            Msg::Select(1, Action::Edit(text_editor::Edit::Delete)),
            &cliente,
        );
        assert_eq!(c.texts[&1].text(), "texto fixo");
        assert_eq!(c.texts[&1].selection().as_deref(), Some("texto fixo"));
    }

    /// Mensagens de exemplo pros prints: blocos do mesmo autor, outro autor, texto longo.
    pub(super) fn conversa() -> Vec<Message> {
        vec![
            msg(1, "Ana", 0, "alguém vai jogar hoje?"),
            msg(2, "Ana", 1, "tô pensando em umas 21h"),
            msg(3, "Bruno", 2, "bora, mas só depois da janta"),
            msg(
                4,
                "Bruno",
                3,
                "e alguém lembra de trazer a lista dos mods? da última vez demorou uns 40 \
                 minutos pra todo mundo conseguir entrar no servidor e metade desistiu antes",
            ),
            msg(5, "Opedro", 20, "eu levo\ncom a versão nova do modpack"),
            msg(6, "Opedro", 21, "👍"),
        ]
    }

    /// Gera `snapshots/chat-*.png` sem abrir janela: `cargo test -- --ignored prints_do_chat`.
    /// Rodar sozinho: o `prints_das_telas` apaga a pasta ao começar.
    #[test]
    #[ignore]
    fn prints_do_chat() {
        use iced::{Settings, Size};
        use iced_test::simulator::Simulator;

        fn print(a: &super::super::App, nome: &str) {
            print_largura(a, nome, 1200.0);
        }
        fn print_largura(a: &super::super::App, nome: &str, largura: f32) {
            let settings = Settings {
                fonts: theme::FONTS.map(Into::into).to_vec(),
                default_font: theme::BODY,
                ..Settings::default()
            };
            let mut ui = Simulator::with_size(settings, Size::new(largura, 760.0), a.view());
            let print = ui.snapshot(&a.theme()).unwrap();
            assert!(
                print
                    .matches_image(format!("snapshots/chat-{nome}.png"))
                    .unwrap()
            );
        }
        let cliente = Client::new("https://a.b", None);

        let mut a = app();
        let _ = a.update(App::Chat(1, Msg::Open));
        print(&a, "carregando");
        let vazio = Page {
            messages: Vec::new(),
            has_more: false,
        };
        let _ = a.update(App::Chat(1, Msg::Loaded(Ok(Window::first(vazio)))));
        print(&a, "vazio");

        let page = Page {
            messages: conversa(),
            has_more: true,
        };
        let _ = a.update(App::Chat(1, Msg::Loaded(Ok(Window::first(page)))));
        let _ = a.update(App::Chat(1, Msg::Hover(2, true)));
        print(&a, "mensagens");
        // Própria mensagem com o mouse em cima, e a confirmação de apagar.
        main(&mut a).user.id = "Opedro".len() as i64;
        let _ = a.update(App::Chat(1, Msg::Hover(5, true)));
        print(&a, "apagar");
        let _ = a.update(App::Chat(1, Msg::AskDelete(5)));
        print(&a, "apagar-confirma");
        let _ = a.update(App::Chat(1, Msg::CancelDelete));
        let _ = a.update(App::Chat(1, Msg::Hover(2, true)));

        let c = chat(&mut a);
        for ch in "mensagem nova".chars() {
            c.edit(Action::Edit(text_editor::Edit::Insert(ch)));
        }
        let _ = c.update(Msg::Send, &cliente);
        c.loading_more = true;
        print(&a, "enviando");
        let c = chat(&mut a);
        let _ = c.update(Msg::Sent(Err(Error::Offline)), &cliente);
        c.lost = true;
        print(&a, "erro");

        // Carga que falhou com a lista vazia: botão de tentar de novo.
        let mut a = app();
        let _ = a.update(App::Chat(1, Msg::Open));
        let _ = chat(&mut a).update(Msg::Loaded(Err(Error::Offline)), &cliente);
        print(&a, "erro-carga");

        // Anexos: imagem pronta, imagem baixando, vídeo e arquivo.
        let mut a = app();
        let _ = a.update(App::Chat(1, Msg::Open));
        let com = |id, author, minute, content, attachment| Message {
            attachment: Some(attachment),
            ..msg(id, author, minute, content)
        };
        let mut lista = conversa()[..3].to_vec();
        lista.extend([
            com(
                10,
                "Ana",
                30,
                "print da partida",
                anexo("image", "partida.png", 210_000),
            ),
            com(
                11,
                "Bruno",
                31,
                "",
                anexo("video", "gameplay.mp4", 48_300_000),
            ),
            com(12, "Bruno", 31, "", anexo("file", "modpack.zip", 3_400_000)),
            com(13, "Opedro", 32, "", anexo("image", "foto.jpg", 90_000)),
        ]);
        let page = Page {
            messages: lista,
            has_more: false,
        };
        let _ = a.update(App::Chat(1, Msg::Loaded(Ok(Window::first(page)))));
        let (w, h) = (640, 360);
        let pixels: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let (x, y) = (i % w, i / w);
                [(x * 255 / w) as u8, 60, (y * 255 / h) as u8, 255]
            })
            .collect();
        let _ = a.update(App::Chat(
            1,
            Msg::Image(10, Some((image::Handle::from_rgba(w, h, pixels), w, h))),
        ));
        let _ = a.update(App::Chat(1, Msg::OpenFile(12)));
        print(&a, "anexos");

        let c = chat(&mut a);
        c.upload = Upload::Sending {
            name: "clipe.mp4".into(),
            sent: 42,
            total: 100,
        };
        print(&a, "anexo-enviando");
        let c = chat(&mut a);
        c.upload = Upload::Ready(Uploaded {
            path: "x.mp4".into(),
            name: "clipe.mp4".into(),
            mime: "video/mp4".into(),
            kind: "video".into(),
            size: 31_000_000,
        });
        print(&a, "anexo-pronto");

        // `@` com a lista aberta: quem começa com o texto primeiro, a segunda linha marcada.
        let mut a = app();
        let _ = a.update(App::Chat(1, Msg::Open));
        let page = Page {
            messages: conversa(),
            has_more: false,
        };
        let _ = a.update(App::Chat(1, Msg::Loaded(Ok(Window::first(page)))));
        let c = chat(&mut a);
        let todos = ["Opedro", "Ana", "Mariana", "Joana", "Bruno", "Zé da Silva"];
        let todos: Vec<Member> = todos.iter().zip(1..).map(|(n, i)| membro(i, n)).collect();
        c.set_members(&todos, "Opedro");
        digita(c, "oi @an");
        c.pick = 1;
        print(&a, "arroba");
        let c = chat(&mut a);
        c.draft = text_editor::Content::new();
        digita(c, "falou @");
        print(&a, "arroba-todos");

        // Menções com pílula: no meio, no começo, no fim, com espaço no nome, em texto que
        // quebra linha, e a janela estreita.
        let mut a = app();
        let _ = a.update(App::Chat(1, Msg::Open));
        let lista = vec![
            msg(1, "Ana", 0, "@Opedro olha isso aqui"),
            msg(
                2,
                "Bruno",
                1,
                "fala @Ana e @Zé da Silva, vê se alguém mais vai, valeu @Bruno",
            ),
            msg(
                3,
                "Ana",
                2,
                "@Opedro @Mariana alguém lembra de trazer a lista dos mods? da última vez demorou \
                 uns 40 minutos pra todo mundo conseguir entrar no servidor e metade desistiu \
                 antes, então @Zé da Silva confere isso antes das 21h por favor, e depois avisa \
                 o @Bruno e a @Ana",
            ),
            msg(
                4,
                "Bruno",
                3,
                "@Fulano não existe, a@Ana é e-mail, @Anabela também não\nmas @Ana\ne @Opedro",
            ),
            msg(5, "Ana", 4, "@Ana @Bruno @Mariana @Opedro todo mundo junto"),
        ];
        let page = Page {
            messages: lista,
            has_more: false,
        };
        let _ = a.update(App::Chat(1, Msg::Loaded(Ok(Window::first(page)))));
        let todos = ["Opedro", "Ana", "Mariana", "Bruno", "Zé da Silva"];
        let todos: Vec<Member> = todos.iter().zip(1..).map(|(n, i)| membro(i, n)).collect();
        chat(&mut a).set_members(&todos, "Opedro");
        print(&a, "mencoes");
        print_largura(&a, "mencoes-estreito", 640.0);
        print_largura(&a, "mencoes-estreito2", 560.0);
        // Menções no campo de digitar: sublinhadas por baixo do texto roxo.
        digita(chat(&mut a), "@Ana e @Zé da Silva oi");
        print(&a, "mencoes-campo");
        print_largura(&a, "mencoes-campo-estreito", 560.0);

        // Links: botões embaixo do texto, que segue selecionável.
        let mut a = app();
        let _ = a.update(App::Chat(1, Msg::Open));
        let lista = vec![
            msg(
                1,
                "Ana",
                0,
                "olha isso: https://github.com/opedrou/concord-client/releases.",
            ),
            msg(
                2,
                "Bruno",
                1,
                "dois (https://example.com/a?b=1) e http://www.exemplo.org:8080/x e \
                 https://um-dominio-bem-comprido-pra-testar-a-quebra.example.com/caminho \
                 https://quarto.dev https://quinto.dev",
            ),
        ];
        let page = Page {
            messages: lista,
            has_more: false,
        };
        let _ = a.update(App::Chat(1, Msg::Loaded(Ok(Window::first(page)))));
        print(&a, "links");
        print_largura(&a, "links-estreito", 900.0);

        // Datas relativas no cabeçalho, e a lixeira na mensagem sob o mouse.
        let mut a = app();
        let _ = a.update(App::Chat(1, Msg::Open));
        // Meio-dia de hoje e de ontem, pra o print não mudar com a hora de gerar.
        let meio_dia = chrono::Local::now()
            .date_naive()
            .and_hms_opt(12, 0, 0)
            .and_then(|d| d.and_local_timezone(chrono::Local).earliest())
            .unwrap()
            .timestamp_millis();
        let em = |id, autor, atras_ms, texto| Message {
            created_at: meio_dia - atras_ms,
            ..msg(id, autor, 0, texto)
        };
        let dia = 24 * 3_600_000;
        let lista = vec![
            em(1, "Ana", 2 * dia, "faz uns dias"),
            em(2, "Bruno", dia, "ontem a gente falou disso"),
            em(3, "Opedro", 0, "e agora é hoje"),
        ];
        let page = Page {
            messages: lista,
            has_more: false,
        };
        let _ = a.update(App::Chat(1, Msg::Loaded(Ok(Window::first(page)))));
        let _ = a.update(App::Chat(1, Msg::Hover(3, true)));
        print(&a, "datas");

        // "Novas mensagens" quando chegou mensagem com a lista rolada pra cima.
        let c = chat(&mut a);
        c.unread = true;
        print(&a, "novas");
    }

    #[test]
    fn novas_mensagens_so_avisam_com_a_lista_rolada_pra_cima() {
        use crate::api::ChatEvent::Created;
        let mut a = app();
        let _ = a.update(App::Chat(1, Msg::Open));
        let cliente = Client::new("https://a.b", None);
        let c = chat(&mut a);
        let page = Page {
            messages: vec![msg(1, "ana", 0, "a"), msg(2, "ana", 1, "b")],
            has_more: false,
        };
        let _ = c.update(Msg::Loaded(Ok(Window::first(page))), &cliente);
        let chega = |c: &mut Chat, id| {
            let message = msg(id, "ana", id, "x");
            let _ = c.update(Msg::Live(Live::Event(Created { message })), &cliente);
        };
        // No fim, a tela desce sozinha: sem aviso.
        chega(c, 3);
        assert!(!c.unread);
        // Rolou pra cima: avisa, e uma mensagem que já estava não conta.
        let _ = c.update(Msg::Scrolled(false), &cliente);
        chega(c, 3);
        assert!(!c.unread);
        chega(c, 4);
        assert!(c.unread);
        // Voltou ao fim rolando: some.
        let _ = c.update(Msg::Scrolled(true), &cliente);
        assert!(!c.unread);
        // O botão desce e também apaga o aviso.
        let _ = c.update(Msg::Scrolled(false), &cliente);
        chega(c, 5);
        assert!(c.unread);
        let _ = c.update(Msg::JumpToNew, &cliente);
        assert!(!c.unread && c.at_bottom);
        // Mandar a própria mensagem com a lista rolada também desce, sem aviso.
        let _ = c.update(Msg::Scrolled(false), &cliente);
        let _ = c.update(Msg::Sent(Ok(msg(6, "opedro", 6, "y"))), &cliente);
        assert!(!c.unread && c.at_bottom);
    }

    #[test]
    fn arquivo_solto_anexa_so_com_o_chat_aberto_e_o_campo_livre() {
        use iced::{Event, event, window};
        let solto = |p: &str| Event::Window(window::Event::FileDropped(p.into()));
        let ignora = event::Status::Ignored;
        // A janela traduz o evento do sistema pra mensagem do app.
        let msg = super::super::focus(solto("/tmp/x/a.png"), ignora, window::Id::unique());
        assert!(matches!(msg, Some(App::FileDropped(p)) if p.ends_with("a.png")));

        let mut a = app();
        // Sem chat aberto, nada acontece.
        let _ = a.update(App::FileDropped("/tmp/x/a.png".into()));
        assert!(main(&mut a).chat.is_none());
        let _ = a.update(App::Chat(1, Msg::Open));
        let _ = a.update(App::FileDropped("/tmp/x/a.png".into()));
        let c = chat(&mut a);
        assert!(matches!(&c.upload, Upload::Sending { name, .. } if name == "a.png"));
        // Segundo arquivo com o primeiro subindo: um anexo por mensagem, o primeiro segue.
        let _ = a.update(App::FileDropped("/tmp/x/b.png".into()));
        let c = chat(&mut a);
        assert!(matches!(&c.upload, Upload::Sending { name, .. } if name == "a.png"));
        assert_eq!(c.error.as_deref(), Some("Só um anexo por mensagem."));
    }

    #[test]
    fn ctrl_v_do_campo_passa_pelo_msg_paste() {
        use iced::keyboard::{
            Modifiers,
            key::{Code, Physical},
        };
        let colar = |modifiers| KeyPress {
            key: Key::Character("v".into()),
            modified_key: Key::Character("v".into()),
            physical_key: Physical::Code(Code::KeyV),
            modifiers,
            text: None,
            status: text_editor::Status::Focused { is_hovered: false },
        };
        let ctrl = if cfg!(target_os = "macos") {
            Modifiers::LOGO
        } else {
            Modifiers::CTRL
        };
        assert!(matches!(
            enter_sends(colar(ctrl), 1),
            Some(Binding::Custom(App::Chat(1, Msg::Paste)))
        ));
        // `v` sozinho não é colar.
        assert!(!matches!(
            enter_sends(colar(Modifiers::empty()), 1),
            Some(Binding::Custom(_))
        ));
        // Colar texto: entra no campo como antes.
        let mut a = app();
        let _ = a.update(App::Chat(1, Msg::Open));
        let cliente = Client::new("https://a.b", None);
        let c = chat(&mut a);
        let _ = c.update(Msg::PasteText(Some("oi colado".into())), &cliente);
        assert_eq!(c.draft.text(), "oi colado");
        let _ = c.update(Msg::PasteText(None), &cliente);
        assert_eq!(c.draft.text(), "oi colado");
        // Imagem colada com um anexo já pronto: erro, e o arquivo temporário vai embora.
        let tmp = std::env::temp_dir().join("concord-teste-colado.png");
        std::fs::write(&tmp, b"x").unwrap();
        c.upload = Upload::Ready(Uploaded {
            path: "x.png".into(),
            name: "x.png".into(),
            mime: "image/png".into(),
            kind: "image".into(),
            size: 1,
        });
        let _ = c.update(Msg::Pasted(Some(tmp.clone())), &cliente);
        assert!(!tmp.exists());
        assert_eq!(c.error.as_deref(), Some("Só um anexo por mensagem."));
        assert!(matches!(c.upload, Upload::Ready(_)));
    }

    #[test]
    fn tentar_de_novo_limpa_o_erro_e_busca_outra_vez() {
        let mut a = app();
        let _ = a.update(App::Chat(1, Msg::Open));
        let cliente = Client::new("https://a.b", None);
        let c = chat(&mut a);
        let _ = c.update(Msg::Loaded(Err(Error::Server(500))), &cliente);
        assert!(c.error.is_some() && !c.loaded);
        let _ = c.update(Msg::Retry, &cliente);
        assert!(c.error.is_none());
    }

    #[test]
    fn data_do_grupo_diz_hoje_e_ontem() {
        use chrono::NaiveDate;
        let dia = |m, d| NaiveDate::from_ymd_opt(2026, m, d).unwrap();
        let hoje = dia(11, 19);
        let as_19_13 = |d: NaiveDate| d.and_hms_opt(19, 13, 0).unwrap();
        assert_eq!(relative(as_19_13(hoje), hoje), "Hoje 19:13");
        assert_eq!(relative(as_19_13(dia(11, 18)), hoje), "Ontem 19:13");
        assert_eq!(relative(as_19_13(dia(11, 17)), hoje), "17/11/2026 19:13");
        // Virada de mês e de ano.
        assert_eq!(relative(as_19_13(dia(10, 31)), dia(11, 1)), "Ontem 19:13");
        let ano = NaiveDate::from_ymd_opt(2025, 12, 31).unwrap();
        let novo = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        assert_eq!(relative(as_19_13(ano), novo), "Ontem 19:13");
        // Mensagem "do futuro" (relógio da máquina atrasado) mostra a data, não "Hoje".
        assert_eq!(relative(as_19_13(dia(11, 20)), hoje), "20/11/2026 19:13");
    }

    #[test]
    fn mencoes_seguem_a_regra_do_servidor() {
        let nomes: Vec<String> = ["Ana", "Ana Maria", "Zé", "ana", "Jo-ão"]
            .map(String::from)
            .to_vec();
        fn marcas<'a>(t: &'a str, nomes: &[String]) -> Vec<&'a str> {
            mention_ranges(t, nomes)
                .into_iter()
                .map(|r| &t[r])
                .collect()
        }
        let acha = |t| marcas(t, &nomes);
        // Mais longo primeiro, e o nome com espaço ou hífen.
        assert_eq!(acha("oi @Ana Maria e @Jo-ão"), ["@Ana Maria", "@Jo-ão"]);
        // Começo e fim do texto, várias menções.
        assert_eq!(acha("@Ana @Ana"), ["@Ana", "@Ana"]);
        assert_eq!(acha("@Ana"), ["@Ana"]);
        // Acento, com letra de fronteira depois.
        assert_eq!(acha("fala @Zé, vem"), ["@Zé"]);
        assert!(acha("@Zéca").is_empty());
        // Fronteira: letra, número ou `_` depois não marca, pontuação marca.
        assert!(acha("@Ana2 @Ana_ @Anabela").is_empty());
        assert_eq!(acha("@Ana! (@Ana)"), ["@Ana", "@Ana"]);
        // `@` colado numa palavra é e-mail.
        assert!(acha("a@Ana x@Ana 1@Ana").is_empty());
        // Nome que não existe, e maiúscula diferente é outro nome.
        assert!(acha("@Fulano @ @@").is_empty());
        assert_eq!(acha("@ANA @ana"), ["@ana"]);
        // Faixa em bytes certa depois de acento.
        let t = "é @Zé";
        assert_eq!(marcas(t, &nomes), ["@Zé"]);
        assert_eq!(mention_ranges(t, &nomes)[0], 3..7);
        assert!(mention_ranges("@Ana", &[]).is_empty());
    }

    /// Anexo como o servidor manda.
    fn anexo(kind: &str, name: &str, size: u64) -> Attachment {
        serde_json::from_value(serde_json::json!({
            "url": format!("/api/attachments/1?v=a.{}", &name[name.len() - 3..]),
            "name": name,
            "mime": "x",
            "kind": kind,
            "size": size,
        }))
        .unwrap()
    }

    #[test]
    fn anexo_sobe_fica_pronto_e_vai_com_a_mensagem() {
        let mut a = app();
        let _ = a.update(App::Chat(1, Msg::Open));
        let cliente = Client::new("https://a.b", None);
        let c = chat(&mut a);
        let _ = c.update(Msg::Attach, &cliente);
        assert!(matches!(c.upload, Upload::Picking));
        // Segundo clique com o seletor aberto não abre outro.
        let _ = c.update(Msg::Attach, &cliente);
        let _ = c.update(Msg::Picked(None), &cliente);
        assert!(matches!(c.upload, Upload::Idle));
        let _ = c.update(Msg::Attach, &cliente);
        let _ = c.update(Msg::Picked(Some("/tmp/x/foto.png".into())), &cliente);
        let _ = c.update(Msg::Progress(5, 10), &cliente);
        assert!(matches!(
            &c.upload,
            Upload::Sending { name, sent: 5, total: 10 } if name == "foto.png"
        ));
        // Subindo, o Enter não manda.
        let _ = c.update(Msg::Send, &cliente);
        assert!(!c.sending);
        let pronto = Uploaded {
            path: "a.png".into(),
            name: "foto.png".into(),
            mime: "image/png".into(),
            kind: "image".into(),
            size: 10,
        };
        let _ = c.update(Msg::Uploaded(Ok(pronto)), &cliente);
        // Só o anexo, sem texto, já manda.
        let _ = c.update(Msg::Send, &cliente);
        assert!(c.sending);
        let _ = c.update(Msg::Sent(Ok(msg(9, "Opedro", 0, ""))), &cliente);
        assert!(matches!(c.upload, Upload::Idle));

        let _ = c.update(Msg::Attach, &cliente);
        let _ = c.update(Msg::Picked(Some("/tmp/x/grande.mp4".into())), &cliente);
        let erro = "O arquivo passa de 95 MB.".to_owned();
        let _ = c.update(Msg::Uploaded(Err(erro.clone())), &cliente);
        assert!(matches!(c.upload, Upload::Idle));
        assert_eq!(c.error, Some(erro));
    }

    #[test]
    fn imagem_baixa_uma_vez_e_some_com_a_mensagem() {
        let mut a = app();
        let _ = a.update(App::Chat(1, Msg::Open));
        let cliente = Client::new("https://a.b", None);
        let c = chat(&mut a);
        let foto = Message {
            attachment: Some(anexo("image", "a.png", 100)),
            ..msg(4, "ana", 0, "")
        };
        let gigante = Message {
            attachment: Some(anexo("image", "b.png", MAX_IMAGEM + 1)),
            ..msg(5, "ana", 0, "")
        };
        let page = Page {
            messages: vec![foto, gigante],
            has_more: false,
        };
        let _ = c.update(Msg::Loaded(Ok(Window::first(page))), &cliente);
        assert!(matches!(c.images.get(&4), Some(Picture::Loading)));
        // Grande demais nem baixa: fica como cartão.
        assert!(!c.images.contains_key(&5));
        let _ = c.update(Msg::Image(4, None), &cliente);
        assert!(matches!(c.images.get(&4), Some(Picture::Failed)));
        let _ = c.update(
            Msg::Live(Live::Event(crate::api::ChatEvent::Deleted {
                message_id: 4,
            })),
            &cliente,
        );
        assert!(c.images.is_empty());
    }

    #[test]
    fn apaga_a_propria_ou_qualquer_uma_se_for_admin() {
        let mut user = User {
            id: 3,
            username: "bia".into(),
            is_admin: false,
            avatar_url: None,
        };
        let minha = msg(1, "bia", 0, "x");
        let outra = msg(2, "anabela", 0, "x");
        let removido = Message {
            author_id: None,
            ..msg(3, "Usuário removido", 0, "x")
        };
        assert!(can_delete(&user, &minha));
        assert!(!can_delete(&user, &outra));
        assert!(!can_delete(&user, &removido));
        user.is_admin = true;
        assert!(can_delete(&user, &outra) && can_delete(&user, &removido));
    }

    #[test]
    fn apagar_pergunta_antes_e_sai_da_tela() {
        let mut a = app();
        let _ = a.update(App::Chat(1, Msg::Open));
        let cliente = Client::new("https://a.b", None);
        let c = chat(&mut a);
        let page = Page {
            messages: vec![msg(1, "ana", 0, "a"), msg(2, "ana", 1, "b")],
            has_more: false,
        };
        let _ = c.update(Msg::Loaded(Ok(Window::first(page))), &cliente);
        let _ = c.update(Msg::AskDelete(1), &cliente);
        assert_eq!(c.confirm, Some(1));
        let _ = c.update(Msg::Delete(1), &cliente);
        assert_eq!(c.confirm, None);
        let _ = c.update(Msg::Deleted(1, Ok(())), &cliente);
        assert_eq!(c.timeline.messages.len(), 1);
        assert!(!c.texts.contains_key(&1));
        let _ = c.update(Msg::Deleted(2, Err(Error::Server(403))), &cliente);
        assert_eq!(c.timeline.messages.len(), 1);
        assert!(c.error.as_deref().is_some_and(|e| e.contains("admin")));
        // Já apagada por outro caminho: sai igual.
        let _ = c.update(Msg::Deleted(2, Err(Error::Server(404))), &cliente);
        assert!(c.timeline.messages.is_empty());
    }
}
