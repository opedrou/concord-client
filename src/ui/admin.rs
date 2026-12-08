//! Aba Admin das configurações, só pra admin: usuários, canais e o webhook do "Chamar pessoas".
//! Mesmo comportamento do painel do site (`app/admin`). Quem decide é o servidor; a tela só
//! confere o que poupa uma ida (nome vazio, senha curta).
use iced::widget::{Column, Row, button, column, text, text_input, toggler};
use iced::{Alignment, Element, Length, Task, Theme};

use super::theme::{self, fg, fg2, green, red};
use super::{Main, Msg as App};
use crate::api::{AdminUser, Channel, ChannelKind, WebhookState};

/// Mesmo mínimo do servidor (`PASSWORD_MIN_LENGTH`).
const SENHA_MIN: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Field {
    NewUser,
    NewPass,
    NewChannel,
    /// Senha nova ou nome novo, de quem está em edição.
    Edit,
    HookUrl,
}

/// O que apagar, na pergunta de confirmação.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Target {
    User(i64),
    Channel(i64),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Edit {
    Reset(i64, String),
    Rename(i64, String),
    Delete(Target),
}

#[derive(Clone, Debug)]
pub enum Msg {
    /// Abriu a aba: busca usuários, canais e o webhook.
    Load,
    Users(Result<Vec<AdminUser>, String>),
    Channels(Result<Vec<Channel>, String>),
    Hook(Result<WebhookState, String>),
    Field(Field, String),
    NewAdmin(bool),
    NewText(bool),
    CreateUser,
    Created(Result<(), String>),
    ToggleAdmin(i64, bool),
    ResetStart(i64),
    RenameStart(i64),
    /// Salva a edição aberta (senha ou nome).
    EditSave,
    Ask(Target),
    Cancel,
    Confirm,
    CreateChannel,
    Move(usize, i8),
    /// Fim de uma ação sobre usuário ou canal.
    UserDone(Result<(), String>),
    ChannelDone(Result<(), String>),
    HookSave,
    HookRemove,
    HookSaved(Result<WebhookState, String>),
    HookTest,
    Tested(Result<(bool, String), String>),
    GenSecret,
    Secret(Result<String, String>),
}

#[derive(Debug, Default)]
pub struct State {
    pub(super) users: Option<Result<Vec<AdminUser>, String>>,
    pub(super) hook: Option<Result<WebhookState, String>>,
    pub(super) new_user: String,
    pub(super) new_pass: String,
    pub(super) new_admin: bool,
    pub(super) new_channel: String,
    /// Canal novo é de texto; o padrão é voz, como no site.
    pub(super) new_text: bool,
    pub(super) hook_url: String,
    pub(super) edit: Option<Edit>,
    /// Segredo recém-gerado: o servidor só mostra uma vez, então fica só na memória.
    pub(super) secret: Option<String>,
    /// Resultado do último "Salvar" ou "Testar" do webhook.
    pub(super) note: Option<(bool, String)>,
    pub(super) users_error: Option<String>,
    pub(super) channels_error: Option<String>,
    pub(super) hook_error: Option<String>,
}

pub fn action(msg: &Msg) -> Option<String> {
    Some(
        match msg {
            Msg::CreateUser => "criou um usuário",
            Msg::ToggleAdmin(..) => "mudou o admin de um usuário",
            Msg::Confirm => "confirmou apagar no painel admin",
            Msg::CreateChannel => "criou um canal",
            Msg::Move(..) => "moveu um canal",
            Msg::HookSave => "salvou o webhook",
            Msg::HookRemove => "removeu o webhook",
            Msg::HookTest => "testou o webhook",
            Msg::GenSecret => "gerou o segredo do webhook",
            _ => return None,
        }
        .to_owned(),
    )
}

/// Ids dos canais depois de mover o da posição `at` uma casa pra cima (`-1`) ou pra baixo.
/// `None` na ponta da lista.
pub fn moved(ids: &[i64], at: usize, dir: i8) -> Option<Vec<i64>> {
    let to = at
        .checked_add_signed(dir.into())
        .filter(|&t| t < ids.len())?;
    let mut out = ids.to_vec();
    out.swap(at, to);
    Some(out)
}

/// A frase que o formulário mostra antes de ir ao servidor.
fn password_problem(password: &str) -> Option<String> {
    (password.chars().count() < SENHA_MIN)
        .then(|| format!("A senha precisa ter pelo menos {SENHA_MIN} caracteres."))
}

fn go(f: impl Future<Output = Msg> + Send + 'static) -> Task<App> {
    Task::future(async move { App::Admin(f.await) })
}

fn load_users(c: &crate::api::Client) -> Task<App> {
    let c = c.clone();
    Task::future(async move { App::Admin(Msg::Users(c.admin_users().await)) })
}

fn load_channels(c: &crate::api::Client) -> Task<App> {
    let c = c.clone();
    Task::future(async move {
        let list = c.channels().await;
        App::Admin(Msg::Channels(
            list.map_err(|_| "Não foi possível atualizar os canais.".to_owned()),
        ))
    })
}

fn load_hook(c: &crate::api::Client) -> Task<App> {
    let c = c.clone();
    Task::future(async move { App::Admin(Msg::Hook(c.webhook().await)) })
}

pub fn update(m: &mut Main, msg: Msg) -> Task<App> {
    let client = m.client.clone();
    let me = m.user.id;
    let s = &mut m.admin;
    match msg {
        Msg::Load => {
            *s = State::default();
            Task::batch([
                load_users(&client),
                load_channels(&client),
                load_hook(&client),
            ])
        }
        Msg::Users(r) => {
            s.users = Some(r);
            Task::none()
        }
        Msg::Channels(Ok(list)) => {
            m.channels = list;
            Task::none()
        }
        Msg::Channels(Err(e)) => {
            s.channels_error = Some(e);
            Task::none()
        }
        Msg::Hook(r) => {
            s.hook = Some(r);
            Task::none()
        }
        Msg::Field(field, value) => {
            match (field, &mut s.edit) {
                (Field::NewUser, _) => s.new_user = value,
                (Field::NewPass, _) => s.new_pass = value,
                (Field::NewChannel, _) => s.new_channel = value,
                (Field::HookUrl, _) => s.hook_url = value,
                (Field::Edit, Some(Edit::Reset(_, v) | Edit::Rename(_, v))) => *v = value,
                (Field::Edit, _) => {}
            }
            Task::none()
        }
        Msg::NewAdmin(on) => {
            s.new_admin = on;
            Task::none()
        }
        Msg::NewText(on) => {
            s.new_text = on;
            Task::none()
        }
        Msg::CreateUser => {
            s.users_error = None;
            let name = s.new_user.trim().to_owned();
            if name.is_empty() {
                s.users_error = Some("Informe um nome de usuário.".into());
                return Task::none();
            }
            if let Some(p) = password_problem(&s.new_pass) {
                s.users_error = Some(p);
                return Task::none();
            }
            let (pass, admin) = (s.new_pass.clone(), s.new_admin);
            go(async move { Msg::Created(client.create_user(&name, &pass, admin).await) })
        }
        Msg::Created(Ok(())) => {
            (s.new_user, s.new_pass, s.new_admin) = (String::new(), String::new(), false);
            load_users(&client)
        }
        Msg::Created(Err(e)) | Msg::UserDone(Err(e)) => {
            s.users_error = Some(e);
            Task::none()
        }
        Msg::UserDone(Ok(())) => {
            s.edit = None;
            load_users(&client)
        }
        Msg::ChannelDone(Ok(())) => {
            s.edit = None;
            load_channels(&client)
        }
        Msg::ChannelDone(Err(e)) => {
            s.channels_error = Some(e);
            Task::none()
        }
        Msg::ToggleAdmin(id, on) => {
            s.users_error = None;
            go(async move { Msg::UserDone(client.patch_user(id, None, Some(on)).await) })
        }
        Msg::ResetStart(id) => {
            (s.edit, s.users_error) = (Some(Edit::Reset(id, String::new())), None);
            Task::none()
        }
        Msg::RenameStart(id) => {
            let name = m
                .channels
                .iter()
                .find(|c| c.id == id)
                .map(|c| c.name.clone());
            (s.edit, s.channels_error) = (name.map(|n| Edit::Rename(id, n)), None);
            Task::none()
        }
        Msg::EditSave => match s.edit.clone() {
            Some(Edit::Reset(id, pass)) => {
                if let Some(p) = password_problem(&pass) {
                    s.users_error = Some(p);
                    return Task::none();
                }
                s.users_error = None;
                go(async move { Msg::UserDone(client.patch_user(id, Some(&pass), None).await) })
            }
            Some(Edit::Rename(id, name)) => {
                let name = name.trim().to_owned();
                if name.is_empty() {
                    s.channels_error = Some("O nome não pode ficar vazio.".into());
                    return Task::none();
                }
                s.channels_error = None;
                go(async move { Msg::ChannelDone(client.rename_channel(id, &name).await) })
            }
            _ => Task::none(),
        },
        Msg::Ask(target) => {
            (s.edit, s.users_error, s.channels_error) = (Some(Edit::Delete(target)), None, None);
            Task::none()
        }
        Msg::Cancel => {
            s.edit = None;
            Task::none()
        }
        Msg::Confirm => match s.edit.take() {
            Some(Edit::Delete(Target::User(id))) if id != me => {
                go(async move { Msg::UserDone(client.delete_user(id).await) })
            }
            Some(Edit::Delete(Target::Channel(id))) => {
                go(async move { Msg::ChannelDone(client.delete_channel(id).await) })
            }
            _ => Task::none(),
        },
        Msg::CreateChannel => {
            s.channels_error = None;
            let name = s.new_channel.trim().to_owned();
            if name.is_empty() {
                s.channels_error = Some("Informe um nome para o canal.".into());
                return Task::none();
            }
            let kind = if s.new_text {
                ChannelKind::Text
            } else {
                ChannelKind::Voice
            };
            s.new_channel.clear();
            go(async move { Msg::ChannelDone(client.create_channel(&name, kind).await) })
        }
        Msg::Move(at, dir) => {
            let ids: Vec<i64> = m.channels.iter().map(|c| c.id).collect();
            let Some(order) = moved(&ids, at, dir) else {
                return Task::none();
            };
            s.channels_error = None;
            go(async move { Msg::ChannelDone(client.reorder_channels(&order).await) })
        }
        Msg::HookSave => {
            let url = s.hook_url.trim().to_owned();
            (s.hook_error, s.note) = (None, None);
            if url.is_empty() {
                s.hook_error = Some("Cole a URL do webhook.".into());
                return Task::none();
            }
            go(async move { Msg::HookSaved(client.set_webhook(Some(&url)).await) })
        }
        Msg::HookRemove => {
            (s.hook_error, s.note) = (None, None);
            go(async move { Msg::HookSaved(client.set_webhook(None).await) })
        }
        Msg::HookSaved(Ok(state)) => {
            s.hook = Some(Ok(state));
            s.hook_url.clear();
            s.note = Some((true, "Webhook salvo.".into()));
            Task::none()
        }
        Msg::HookSaved(Err(e)) | Msg::Secret(Err(e)) | Msg::Tested(Err(e)) => {
            s.hook_error = Some(e);
            Task::none()
        }
        Msg::HookTest => {
            (s.hook_error, s.note) = (None, None);
            go(async move { Msg::Tested(client.webhook_test().await) })
        }
        Msg::Tested(Ok(result)) => {
            s.note = Some(result);
            Task::none()
        }
        Msg::GenSecret => {
            (s.hook_error, s.secret, s.note) = (None, None, None);
            go(async move { Msg::Secret(client.webhook_secret().await) })
        }
        Msg::Secret(Ok(secret)) => {
            s.secret = Some(secret);
            if let Some(Ok(h)) = &mut s.hook {
                h.has_secret = true;
            }
            Task::none()
        }
    }
}

type Style = fn(&Theme, button::Status) -> button::Style;

fn small<'a>(label: &'a str, style: Style, msg: Msg) -> Element<'a, App> {
    button(text(label).size(13).font(theme::SEMIBOLD))
        .padding([5, 12])
        .style(style)
        .on_press(App::Admin(msg))
        .into()
}

fn heading(label: &str) -> Element<'_, App> {
    text(label).size(16).font(theme::SEMIBOLD).into()
}

fn hint(label: &str) -> Element<'_, App> {
    text(label).size(13).color(fg2()).into()
}

fn error(e: &Option<String>) -> Option<Element<'_, App>> {
    e.as_deref().map(|e| text(e).size(13).color(red()).into())
}

fn input<'a>(placeholder: &str, value: &str, field: Field, secure: bool) -> Element<'a, App> {
    text_input(placeholder, value)
        .on_input(move |v| App::Admin(Msg::Field(field, v)))
        .secure(secure)
        .size(14)
        .padding([9, 12])
        .style(theme::field)
        .into()
}

/// Botões que passam pra linha de baixo quando a janela é estreita, em vez de se sobrepor.
fn actions<'a>(items: Vec<Element<'a, App>>) -> Element<'a, App> {
    Row::with_children(items)
        .spacing(8)
        .align_y(Alignment::Center)
        .wrap()
        .vertical_spacing(6)
        .into()
}

fn badge(label: &str) -> Element<'_, App> {
    text(label).size(12).color(green()).into()
}

fn users_section<'a>(m: &'a Main) -> Element<'a, App> {
    let s = &m.admin;
    let form = column![
        heading("Novo usuário"),
        input("Usuário", &s.new_user, Field::NewUser, false),
        input(
            "Senha inicial (mínimo 12 caracteres)",
            &s.new_pass,
            Field::NewPass,
            true
        ),
        toggler(s.new_admin)
            .label("Administrador")
            .on_toggle(|b| App::Admin(Msg::NewAdmin(b)))
            .size(20)
            .text_size(14.4),
        row_of(small("Criar usuário", theme::primary, Msg::CreateUser)),
    ]
    .spacing(8);
    let list: Element<'a, App> = match &s.users {
        None => hint("Carregando usuários…"),
        Some(Err(e)) => column![
            text(e).size(14).color(red()),
            small("Tentar de novo", theme::outline, Msg::Load)
        ]
        .spacing(8)
        .into(),
        Some(Ok(list)) if list.is_empty() => hint("Nenhum usuário cadastrado."),
        Some(Ok(list)) => Column::with_children(list.iter().map(|u| user_row(m, u)))
            .spacing(12)
            .into(),
    };
    column![heading("Usuários"), form]
        .push(error(&s.users_error))
        .push(list)
        .spacing(12)
        .into()
}

fn row_of<'a>(item: Element<'a, App>) -> Element<'a, App> {
    actions(vec![item])
}

fn user_row<'a>(m: &'a Main, u: &'a AdminUser) -> Element<'a, App> {
    let s = &m.admin;
    let me = u.id == m.user.id;
    let mut name = Row::new()
        .push(text(&u.username).size(14).color(fg()))
        .spacing(8)
        .align_y(Alignment::Center);
    if u.is_admin {
        name = name.push(badge("admin"));
    }
    if me {
        name = name.push(text("você").size(12).color(fg2()));
    }
    // A própria conta não se rebaixa, não troca a senha por aqui nem se remove, como no site.
    if me {
        return name.into();
    }
    let line: Element<'a, App> = {
        match &s.edit {
            Some(Edit::Reset(id, pass)) if *id == u.id => column![
                input("Nova senha (mínimo 12 caracteres)", pass, Field::Edit, true),
                actions(vec![
                    small("Salvar", theme::primary, Msg::EditSave),
                    small("Cancelar", theme::ghost, Msg::Cancel),
                ]),
            ]
            .spacing(6)
            .into(),
            Some(Edit::Delete(Target::User(id))) if *id == u.id => actions(vec![
                text(format!("Remover {}?", u.username))
                    .size(13)
                    .color(fg2())
                    .into(),
                small("Remover", theme::danger, Msg::Confirm),
                small("Cancelar", theme::ghost, Msg::Cancel),
            ]),
            _ => actions(vec![
                small("Definir senha", theme::outline, Msg::ResetStart(u.id)),
                small(
                    if u.is_admin {
                        "Remover admin"
                    } else {
                        "Tornar admin"
                    },
                    theme::outline,
                    Msg::ToggleAdmin(u.id, !u.is_admin),
                ),
                small("Remover", theme::outline, Msg::Ask(Target::User(u.id))),
            ]),
        }
    };
    column![name, line].spacing(6).into()
}

fn channels_section<'a>(m: &'a Main) -> Element<'a, App> {
    let s = &m.admin;
    let kind = |label, text_kind: bool| {
        let style: Style = if s.new_text == text_kind {
            theme::primary
        } else {
            theme::outline
        };
        small(label, style, Msg::NewText(text_kind))
    };
    let form = column![
        heading("Novo canal"),
        input("Nome", &s.new_channel, Field::NewChannel, false),
        actions(vec![
            kind("Voz", false),
            kind("Texto", true),
            small("Criar canal", theme::primary, Msg::CreateChannel),
        ]),
    ]
    .spacing(8);
    let last = m.channels.len().saturating_sub(1);
    let list: Element<'a, App> = if m.channels.is_empty() {
        hint("Nenhum canal.")
    } else {
        Column::with_children(m.channels.iter().enumerate().map(|(i, c)| {
            let label = match c.kind {
                ChannelKind::Text => "texto",
                _ => "voz",
            };
            let head = Row::new()
                .push(text(&c.name).size(14).color(fg()))
                .push(text(label).size(12).color(fg2()))
                .spacing(8)
                .align_y(Alignment::Center);
            let line: Element<'a, App> = match &s.edit {
                Some(Edit::Rename(id, name)) if *id == c.id => column![
                    input("Nome", name, Field::Edit, false),
                    actions(vec![
                        small("Salvar", theme::primary, Msg::EditSave),
                        small("Cancelar", theme::ghost, Msg::Cancel),
                    ]),
                ]
                .spacing(6)
                .into(),
                Some(Edit::Delete(Target::Channel(id))) if *id == c.id => actions(vec![
                    text(format!("Apagar {}?", c.name))
                        .size(13)
                        .color(fg2())
                        .into(),
                    small("Apagar", theme::danger, Msg::Confirm),
                    small("Cancelar", theme::ghost, Msg::Cancel),
                ]),
                _ => {
                    let mut items = Vec::new();
                    if i > 0 {
                        items.push(small("Subir", theme::outline, Msg::Move(i, -1)));
                    }
                    if i < last {
                        items.push(small("Descer", theme::outline, Msg::Move(i, 1)));
                    }
                    items.push(small("Renomear", theme::outline, Msg::RenameStart(c.id)));
                    items.push(small(
                        "Apagar",
                        theme::outline,
                        Msg::Ask(Target::Channel(c.id)),
                    ));
                    actions(items)
                }
            };
            column![head, line].spacing(6).into()
        }))
        .spacing(12)
        .into()
    };
    column![heading("Canais"), form]
        .push(error(&s.channels_error))
        .push(list)
        .spacing(12)
        .into()
}

fn hook_section<'a>(m: &'a Main) -> Element<'a, App> {
    let s = &m.admin;
    let state = match &s.hook {
        None => hint("Carregando…"),
        Some(Err(e)) => column![
            text(e).size(14).color(red()),
            small("Tentar de novo", theme::outline, Msg::Load)
        ]
        .spacing(8)
        .into(),
        Some(Ok(h)) if h.configured => text(match &h.host {
            Some(host) => format!("Configurado — {host}"),
            None => "Configurado".to_owned(),
        })
        .size(14)
        .color(fg())
        .into(),
        Some(Ok(_)) => hint("Nenhum webhook configurado."),
    };
    let ready = matches!(&s.hook, Some(Ok(h)) if h.configured);
    let has_secret = matches!(&s.hook, Some(Ok(h)) if h.has_secret);
    let mut save = vec![small("Salvar", theme::primary, Msg::HookSave)];
    if ready {
        save.push(small("Remover", theme::outline, Msg::HookRemove));
        save.push(small("Testar", theme::outline, Msg::HookTest));
    }
    let note = s.note.as_ref().map(|(ok, msg)| {
        text(msg.as_str())
            .size(13)
            .color(if *ok { fg2() } else { red() })
    });
    let secret_box = s.secret.as_ref().map(|secret| {
        column![
            text("Copie agora: este valor não aparece de novo. Se perder, gere outro e atualize o destino.")
                .size(13)
                .color(red()),
            text(secret.as_str()).size(13).color(fg()),
        ]
        .spacing(4)
    });
    column![
        heading("Webhook de chamada"),
        hint(
            "Endereço https que o botão de chamar pessoas aciona (n8n, Home Assistant, script \
             próprio). Como a URL costuma trazer um token, ela nunca é mostrada de volta, só o destino."
        ),
        state,
        input(
            if ready {
                "Substituir pela URL (https://…)"
            } else {
                "URL do webhook (https://…)"
            },
            &s.hook_url,
            Field::HookUrl,
            false
        ),
        actions(save),
    ]
    .push(note)
    .push(error(&s.hook_error))
    .push(heading("Segredo de assinatura"))
    .push(hint(
        "Todo POST vai assinado com HMAC-SHA256 nos headers X-Concord-Timestamp e \
         X-Concord-Signature. Cole o segredo no destino pra ele conferir que a chamada veio daqui.",
    ))
    .push(hint(if has_secret {
        "Segredo configurado. Gerar de novo invalida o atual."
    } else {
        "Nenhum segredo. Gere um antes de testar."
    }))
    .push(row_of(small(
        if has_secret {
            "Gerar novo segredo"
        } else {
            "Gerar segredo"
        },
        theme::outline,
        Msg::GenSecret,
    )))
    .push(secret_box)
    .spacing(10)
    .into()
}

pub fn panel(m: &Main) -> Element<'_, App> {
    column![
        text("Admin").size(20).font(theme::DISPLAY),
        users_section(m),
        channels_section(m),
        hook_section(m),
    ]
    .spacing(28)
    .width(Length::Fill)
    .into()
}
