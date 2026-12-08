//! Testes da aba Admin. Ficam dentro de `ui::tests` pra usar os mesmos apoios.
use super::*;
use crate::api::{AdminUser, WebhookState};
use admin::{Edit, Field, Target};
use iced_test::selector::Candidate;

fn admin_app() -> App {
    let mut a = voice_app();
    let _ = a.update(Msg::OpenSettings(Tab::Admin));
    a
}

fn adm(a: &mut App, msg: admin::Msg) {
    let _ = a.update(Msg::Admin(msg));
}

fn gente() -> Vec<AdminUser> {
    let u = |id, username: &str, is_admin| AdminUser {
        id,
        username: username.into(),
        is_admin,
    };
    vec![u(1, "Opedro", true), u(2, "Beatriz", false)]
}

fn state(a: &mut App) -> &mut admin::State {
    &mut main_of(a).admin
}

#[test]
fn aba_admin_so_abre_pra_admin() {
    let mut a = voice_app();
    main_of(&mut a).user.is_admin = false;
    let _ = a.update(Msg::OpenSettings(Tab::Admin));
    assert_eq!(main_of(&mut a).settings, None, "não-admin não abre");
    adm(&mut a, admin::Msg::Field(Field::NewUser, "x".into()));
    assert!(state(&mut a).new_user.is_empty(), "nem manda mensagem");
    main_of(&mut a).user.is_admin = true;
    let _ = a.update(Msg::OpenSettings(Tab::Admin));
    assert_eq!(main_of(&mut a).settings, Some(Tab::Admin));
}

#[test]
fn item_admin_no_menu_so_pra_admin() {
    let tem = |a: &mut App| {
        main_of(a).settings = Some(Tab::Account);
        let mut ui = simulador(a);
        ui.find("Admin").is_ok()
    };
    let mut a = voice_app();
    assert!(tem(&mut a));
    main_of(&mut a).user.is_admin = false;
    assert!(!tem(&mut a));
}

#[test]
fn criar_usuario_confere_nome_e_senha_antes_de_ir_ao_servidor() {
    let mut a = admin_app();
    adm(&mut a, admin::Msg::CreateUser);
    assert_eq!(
        state(&mut a).users_error.as_deref(),
        Some("Informe um nome de usuário.")
    );
    adm(&mut a, admin::Msg::Field(Field::NewUser, " ana ".into()));
    adm(&mut a, admin::Msg::Field(Field::NewPass, "curta".into()));
    adm(&mut a, admin::Msg::CreateUser);
    assert_eq!(
        state(&mut a).users_error.as_deref(),
        Some("A senha precisa ter pelo menos 12 caracteres.")
    );
    assert_eq!(state(&mut a).new_pass, "curta", "o campo fica pra corrigir");
}

#[test]
fn usuario_criado_limpa_o_formulario_e_erro_do_servidor_aparece() {
    let mut a = admin_app();
    adm(&mut a, admin::Msg::Field(Field::NewUser, "ana".into()));
    adm(
        &mut a,
        admin::Msg::Field(Field::NewPass, "uma senha bem grande".into()),
    );
    adm(&mut a, admin::Msg::NewAdmin(true));
    let erro = "Já existe um usuário com esse nome.".to_owned();
    adm(&mut a, admin::Msg::Created(Err(erro)));
    assert_eq!(state(&mut a).new_user, "ana", "erro mantém o digitado");
    assert!(state(&mut a).users_error.is_some());
    adm(&mut a, admin::Msg::Created(Ok(())));
    let s = state(&mut a);
    assert!(s.new_user.is_empty() && s.new_pass.is_empty() && !s.new_admin);
}

#[test]
fn apagar_pergunta_antes_e_a_propria_conta_nao_apaga() {
    let mut a = admin_app();
    adm(&mut a, admin::Msg::Users(Ok(gente())));
    adm(&mut a, admin::Msg::Ask(Target::User(2)));
    assert_eq!(state(&mut a).edit, Some(Edit::Delete(Target::User(2))));
    adm(&mut a, admin::Msg::Cancel);
    assert_eq!(state(&mut a).edit, None);
    // Mesmo que a mensagem chegue, a conta de quem está logado não sai daqui.
    adm(&mut a, admin::Msg::Ask(Target::User(1)));
    let task = a.update(Msg::Admin(admin::Msg::Confirm));
    assert_eq!(state(&mut a).edit, None, "a pergunta fecha");
    drop(task);
}

#[test]
fn reset_de_senha_confere_o_tamanho() {
    let mut a = admin_app();
    adm(&mut a, admin::Msg::ResetStart(2));
    adm(&mut a, admin::Msg::Field(Field::Edit, "123".into()));
    adm(&mut a, admin::Msg::EditSave);
    assert!(state(&mut a).users_error.is_some());
    assert_eq!(state(&mut a).edit, Some(Edit::Reset(2, "123".into())));
}

#[test]
fn renomear_traz_o_nome_atual_e_nao_aceita_vazio() {
    let mut a = admin_app();
    adm(&mut a, admin::Msg::RenameStart(2));
    assert_eq!(state(&mut a).edit, Some(Edit::Rename(2, "Call".into())));
    adm(&mut a, admin::Msg::Field(Field::Edit, "  ".into()));
    adm(&mut a, admin::Msg::EditSave);
    assert_eq!(
        state(&mut a).channels_error.as_deref(),
        Some("O nome não pode ficar vazio.")
    );
}

#[test]
fn sidebar_reflete_a_lista_nova_de_canais() {
    let mut a = admin_app();
    main_of(&mut a).settings = None;
    let nova = vec![
        canal(3, "Jogando", ChannelKind::Voice),
        canal(4, "Novo", ChannelKind::Text),
    ];
    adm(&mut a, admin::Msg::Channels(Ok(nova.clone())));
    assert_eq!(main_of(&mut a).channels, nova);
    let mut ui = simulador(&a);
    assert!(ui.find("Novo").is_ok(), "o canal novo aparece na tela");
}

#[test]
fn mover_troca_com_o_vizinho_e_para_nas_pontas() {
    assert_eq!(admin::moved(&[1, 2, 3], 0, 1), Some(vec![2, 1, 3]));
    assert_eq!(admin::moved(&[1, 2, 3], 2, -1), Some(vec![1, 3, 2]));
    assert_eq!(admin::moved(&[1, 2, 3], 0, -1), None);
    assert_eq!(admin::moved(&[1, 2, 3], 2, 1), None);
}

#[test]
fn segredo_novo_aparece_e_marca_que_tem() {
    let mut a = admin_app();
    adm(&mut a, admin::Msg::Hook(Ok(WebhookState::default())));
    adm(&mut a, admin::Msg::Secret(Ok("abc123segredo".into())));
    assert!(matches!(
        &state(&mut a).hook,
        Some(Ok(h)) if h.has_secret
    ));
    let mut ui = simulador(&a);
    assert!(
        ui.find("abc123segredo").is_ok(),
        "o segredo aparece na tela"
    );
}

#[test]
fn salvar_webhook_sem_url_pede_a_url() {
    let mut a = admin_app();
    adm(&mut a, admin::Msg::HookSave);
    assert_eq!(
        state(&mut a).hook_error.as_deref(),
        Some("Cole a URL do webhook.")
    );
}

/// Janela estreita: os botões quebram de linha em vez de se sobrepor.
#[test]
fn botoes_do_admin_nao_se_sobrepoem_em_janela_estreita() {
    let mut a = admin_app();
    adm(&mut a, admin::Msg::Users(Ok(gente())));
    let settings = iced::Settings {
        fonts: theme::FONTS.map(Into::into).to_vec(),
        default_font: theme::BODY,
        ..iced::Settings::default()
    };
    let mut ui = iced_test::simulator::Simulator::with_size(
        settings,
        iced::Size::new(520.0, 760.0),
        a.view(),
    );
    let mut achar = |texto: &'static str| {
        ui.find(move |c: Candidate<'_>| match c {
            Candidate::Text {
                content, bounds, ..
            } if content == texto => Some(bounds),
            _ => None,
        })
        .unwrap_or_else(|_| panic!("sem o texto {texto}"))
    };
    let caixas: Vec<_> = [
        "Definir senha",
        "Tornar admin",
        "Remover",
        "Descer",
        "Renomear",
    ]
    .into_iter()
    .map(|t| (t, achar(t)))
    .collect();
    for (i, (ta, ra)) in caixas.iter().enumerate() {
        for (tb, rb) in &caixas[i + 1..] {
            assert!(
                ra.intersection(rb).is_none(),
                "{ta} {ra:?} cobre {tb} {rb:?}"
            );
        }
    }
}

/// Prints da aba Admin, chamados por `prints_das_telas` (precisa da pasta `snapshots/`).
pub(super) fn prints() {
    fn print(a: &App, nome: &str, size: iced::Size) {
        print_scrolled(a, nome, size, 0.0);
    }
    fn print_scrolled(a: &App, nome: &str, size: iced::Size, lines: f32) {
        let settings = iced::Settings {
            fonts: theme::FONTS.map(Into::into).to_vec(),
            default_font: theme::BODY,
            ..iced::Settings::default()
        };
        let mut ui = iced_test::simulator::Simulator::with_size(settings, size, a.view());
        if lines > 0.0 {
            ui.point_at(iced::Point::new(
                size.width / 2.0 + 100.0,
                size.height / 2.0,
            ));
            let _ = ui.simulate([iced::Event::Mouse(iced::mouse::Event::WheelScrolled {
                delta: iced::mouse::ScrollDelta::Lines { x: 0.0, y: -lines },
            })]);
        }
        let print = ui.snapshot(&a.theme()).unwrap();
        assert!(
            print
                .matches_image(format!("snapshots/{nome}.png"))
                .unwrap()
        );
    }
    let grande = iced::Size::new(1200.0, 1500.0);
    let estreita = iced::Size::new(540.0, 1700.0);
    let mut a = admin_app();
    let mut gente = gente();
    gente.push(AdminUser {
        id: 3,
        username: "Carlos Eduardo com nome bem comprido".into(),
        is_admin: true,
    });
    adm(&mut a, admin::Msg::Users(Ok(gente)));
    adm(
        &mut a,
        admin::Msg::Hook(Ok(WebhookState {
            configured: true,
            host: Some("hook.exemplo.com".into()),
            has_secret: true,
        })),
    );
    print(&a, "config-admin", grande);
    print(&a, "config-admin-estreita", estreita);
    let janela = iced::Size::new(540.0, 700.0);
    print_scrolled(&a, "config-admin-canais", janela, 12.0);
    print_scrolled(&a, "config-admin-webhook", janela, 30.0);
    // Resetando senha, apagando, renomeando, com erro e com o segredo novo.
    adm(&mut a, admin::Msg::ResetStart(2));
    adm(&mut a, admin::Msg::Field(Field::Edit, "curta".into()));
    adm(&mut a, admin::Msg::EditSave);
    let segredo = "9f2c0e5a7b1d4c3e8a6f0b2d4e6a8c1f".to_owned();
    adm(&mut a, admin::Msg::Secret(Ok(segredo)));
    print(&a, "config-admin-senha", estreita);
    adm(&mut a, admin::Msg::Ask(Target::User(3)));
    let erro = "Essa ação deixaria o sistema sem nenhum administrador. Promova outra pessoa antes.";
    adm(&mut a, admin::Msg::UserDone(Err(erro.into())));
    print(&a, "config-admin-apagar", estreita);
    adm(&mut a, admin::Msg::RenameStart(2));
    print(&a, "config-admin-renomear", estreita);
    adm(&mut a, admin::Msg::Ask(Target::Channel(3)));
    print(&a, "config-admin-apagar-canal", estreita);
}
