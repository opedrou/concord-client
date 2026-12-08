//! Chat da call: painel sobre o palco com as mensagens da sala, do site e de outros apps. Só
//! vale enquanto a call dura, como o do site. O protocolo fica em `crate::talk`.
use iced::widget::operation;
use iced::widget::text::Wrapping;
use iced::widget::{Column, button, column, container, row, scrollable, space, text, text_input};
use iced::{Alignment, Element, Length, Task};

use super::chat::clock;
use super::sidebar::{CLOSE, icon};
use super::stage::floating;
use super::theme::{self, edge, fg, fg2, fg3};
use super::voice::ActiveCall;
use super::{Main, Msg as App, avatar};
use crate::talk::Line;

const WIDTH: f32 = 340.0;
/// Alto da lista de mensagens: de cinco a sete linhas, depois rola.
const LIST: f32 = 260.0;
const INPUT: &str = "call-chat-campo";
/// A lista guarda as últimas; a call longa não cresce sem fim.
const KEEP: usize = 300;
/// Mesmo autor dentro disso fica sob o mesmo nome, como no chat de texto.
const JOIN_MS: i64 = 5 * 60 * 1000;

#[derive(Clone, Debug)]
pub enum Msg {
    /// Botão da barra: abre o painel ou fecha, se já está aberto.
    Open,
    Draft(String),
    Send,
    /// Mensagem da sala, pela id da call que a trouxe.
    Heard(u64, Line),
}

#[derive(Debug, Default)]
pub struct Talk {
    pub open: bool,
    lines: Vec<Line>,
    draft: String,
    /// Mensagens que chegaram com o painel fechado.
    pub unread: u32,
}

impl Talk {
    /// Entra na lista; a mesma mensagem (id e autor) duas vezes não conta.
    fn push(&mut self, line: Line) -> bool {
        if self
            .lines
            .iter()
            .any(|l| l.id == line.id && l.identity == line.identity)
        {
            return false;
        }
        self.lines.push(line);
        if self.lines.len() > KEEP {
            self.lines.remove(0);
        }
        true
    }

    #[cfg(test)]
    pub fn draft(&self) -> &str {
        &self.draft
    }

    /// Tira o rascunho do campo e põe a própria linha na lista, que não volta pela sala.
    /// Devolve o id e o texto (até 4000, como o chat de texto) pra mandar. `None`: vazio.
    fn submit(&mut self, me: String) -> Option<(String, String)> {
        let text = crate::chat::cut(self.draft.trim());
        if text.is_empty() {
            return None;
        }
        self.draft.clear();
        let id = uuid::Uuid::new_v4().to_string();
        self.push(Line {
            id: id.clone(),
            identity: String::new(),
            from: me,
            at: chrono::Utc::now().timestamp_millis(),
            text: text.clone(),
            mine: true,
        });
        Some((id, text))
    }
}

pub fn action(msg: &Msg) -> Option<String> {
    match msg {
        Msg::Open => Some("clicou no chat da call".into()),
        Msg::Send => Some("mandou mensagem no chat da call".into()),
        _ => None,
    }
}

pub fn update(m: &mut Main, msg: Msg) -> Task<App> {
    let me = m.user.username.clone();
    let Some(call) = m.call.as_mut() else {
        return Task::none();
    };
    match msg {
        Msg::Open => {
            if std::mem::take(&mut call.talk.open) {
                return Task::none();
            }
            // Um painel por vez.
            (call.volume_panel, call.share_panel, call.share_menu) = (None, false, false);
            call.people = None;
            call.board.open = false;
            call.talk.open = true;
            call.talk.unread = 0;
            operation::focus(INPUT)
        }
        Msg::Draft(text) => {
            call.talk.draft = text;
            Task::none()
        }
        Msg::Send => {
            // Sem a sala (ainda conectando) o texto fica no campo.
            if let Some(c) = &call.call
                && let Some((id, text)) = call.talk.submit(me)
            {
                c.send_chat(id, text);
            }
            Task::none()
        }
        Msg::Heard(from, line) => {
            if from == call.id && call.talk.push(line) && !call.talk.open {
                call.talk.unread += 1;
            }
            Task::none()
        }
    }
}

/// Painel aberto, ou nada.
pub fn card<'a>(m: &'a Main, call: &'a ActiveCall) -> Option<Element<'a, App>> {
    let talk = &call.talk;
    if !talk.open {
        return None;
    }
    let close = button(container(icon(CLOSE, 16.0, fg2())).center(28))
        .padding(0)
        .style(theme::ghost)
        .on_press(App::CloseVolume);
    let head = row![
        text("Chat da call")
            .size(14.4)
            .font(theme::SEMIBOLD)
            .width(Length::Fill),
        close
    ]
    .align_y(Alignment::Center);

    let body: Element<'a, App> = if talk.lines.is_empty() {
        container(
            text("Ninguém escreveu ainda. As mensagens somem quando a call acaba.")
                .size(13)
                .color(fg2()),
        )
        .height(LIST)
        .into()
    } else {
        scrollable(lines(m, &talk.lines))
            .anchor_bottom()
            .height(LIST)
            .style(theme::thin_scroll)
            .into()
    };
    let field = text_input("Escreva uma mensagem", &talk.draft)
        .id(INPUT)
        .size(14)
        .padding([9, 12])
        .style(theme::field)
        .on_input(|s| App::Talk(Msg::Draft(s)))
        .on_submit(App::Talk(Msg::Send));
    let send = button(text("Enviar").size(13).font(theme::SEMIBOLD))
        .padding([8, 14])
        .style(theme::primary)
        .on_press_maybe(
            (!talk.draft.trim().is_empty() && call.call.is_some()).then_some(App::Talk(Msg::Send)),
        );
    Some(
        container(
            column![
                head,
                body,
                row![field, send].spacing(8).align_y(Alignment::Center)
            ]
            .spacing(10),
        )
        .width(WIDTH)
        .padding(14)
        .style(floating(edge()))
        .into(),
    )
}

/// Mensagens em ordem, com o nome e a hora quando muda a pessoa ou passam 5 minutos.
fn lines<'a>(m: &'a Main, list: &'a [Line]) -> Element<'a, App> {
    let mut col = Column::new().spacing(2).width(Length::Fill);
    for (i, line) in list.iter().enumerate() {
        let starts = starts_group(list, i);
        let text_line = text(&line.text)
            .size(14)
            .color(fg())
            .wrapping(Wrapping::WordOrGlyph);
        let face: Element<'a, App> = if starts {
            avatar::view(&line.from, m.avatar(&line.from), 28.0)
        } else {
            space().width(28).into()
        };
        let main: Element<'a, App> = if starts {
            column![
                row![
                    text(&line.from)
                        .size(13.5)
                        .font(theme::SEMIBOLD)
                        .color(fg()),
                    text(clock(line.at)).size(11.5).color(fg3()),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                text_line
            ]
            .spacing(1)
            .into()
        } else {
            text_line.into()
        };
        if starts && i > 0 {
            col = col.push(space().height(8));
        }
        col = col.push(
            row![face, container(main).width(Length::Fill)]
                .spacing(10)
                .padding([0, 6]),
        );
    }
    col.into()
}

/// A linha `i` abre um bloco: é a primeira, ou muda o autor, ou passou o tempo do bloco.
fn starts_group(list: &[Line], i: usize) -> bool {
    let Some(prev) = i.checked_sub(1).map(|p| &list[p]) else {
        return true;
    };
    let line = &list[i];
    prev.from != line.from || line.at - prev.at > JOIN_MS
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn line(id: &str, from: &str, at: i64) -> Line {
        Line {
            id: id.into(),
            identity: format!("{from}__x"),
            from: from.into(),
            at,
            text: format!("texto {id}"),
            mine: false,
        }
    }

    #[test]
    fn mesma_mensagem_nao_entra_duas_vezes_e_a_lista_tem_teto() {
        let mut t = Talk::default();
        assert!(t.push(line("a", "Ana", 1)));
        assert!(!t.push(line("a", "Ana", 1)), "stream e JSON antigo");
        assert!(t.push(line("a", "Bia", 1)), "id igual de outra pessoa");
        for i in 0..KEEP + 20 {
            t.push(line(&format!("n{i}"), "Caio", 2));
        }
        assert_eq!(t.lines.len(), KEEP);
        assert_eq!(t.lines.last().unwrap().id, format!("n{}", KEEP + 19));
    }

    #[test]
    fn enviar_limpa_o_campo_poe_a_propria_linha_e_ignora_vazio() {
        let mut t = Talk {
            draft: "   ".into(),
            ..Talk::default()
        };
        assert_eq!(t.submit("Eu".into()), None);
        t.draft = "  oi, pessoal  ".into();
        let (id, text) = t.submit("Eu".into()).unwrap();
        assert_eq!(text, "oi, pessoal");
        assert!(t.draft.is_empty());
        let own = t.lines.last().unwrap();
        assert!(own.mine && own.id == id && own.from == "Eu" && own.text == text);
        t.draft = "a".repeat(5000);
        assert_eq!(
            t.submit("Eu".into()).unwrap().1.len(),
            crate::chat::MAX_TEXTO
        );
    }

    #[test]
    fn bloco_novo_quando_muda_a_pessoa_ou_passam_cinco_minutos() {
        let l = vec![
            line("1", "Ana", 0),
            line("2", "Ana", 60_000),
            line("3", "Bia", 61_000),
            line("4", "Bia", 61_000 + JOIN_MS + 1),
        ];
        let got: Vec<_> = (0..4).map(|i| starts_group(&l, i)).collect();
        assert_eq!(got, [true, false, true, true]);
    }
}
