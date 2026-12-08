//! Configurações › Perfil: trocar a foto e a senha da própria conta, como `/profile` do site.
use std::path::{Path, PathBuf};

use iced::widget::{button, column, row, text, text_input};
use iced::{Alignment, Element, Length, Task};

use super::avatar;
use super::screens::{EYE, EYE_OFF};
use super::sidebar::{icon, tipped};
use super::theme::{self, fg2, green, red};
use super::{Main, Msg as App};
use crate::api::{Error, PasswordError, Secret};
use crate::session;

/// Lado maior da foto antes de subir, como o site.
const LADO: u32 = 512;
/// Teto do arquivo escolhido, antes de decodificar. O servidor limita o JPEG final a 5 MB.
const MAX_ORIGINAL: u64 = 30 * 1024 * 1024;
const FORMATS: crate::chat::Filter = ("Imagem", &["*.jpg", "*.jpeg", "*.png", "*.webp", "*.gif"]);

#[derive(Clone, Debug)]
pub enum Msg {
    /// "Trocar foto": abre o seletor de arquivo.
    PickPhoto,
    Picked(Option<PathBuf>),
    /// Caminho novo do avatar, ou o erro já em português.
    Photo(Result<String, String>),
    Current(Secret),
    New(Secret),
    Confirm(Secret),
    Show,
    Submit,
    /// Cookie novo da sessão, se o servidor mandou.
    Changed(Result<Option<Secret>, PasswordError>),
}

#[derive(Debug, Default)]
pub struct Profile {
    /// Escolhendo ou subindo a foto.
    photo_busy: bool,
    photo_error: Option<String>,
    photo_done: bool,
    current: Secret,
    new: Secret,
    confirm: Secret,
    show: bool,
    busy: bool,
    error: Option<String>,
    done: bool,
}

#[cfg(test)]
impl Profile {
    pub fn photo_error(&self) -> Option<&str> {
        self.photo_error.as_deref()
    }
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
    pub fn is_done(&self) -> bool {
        self.done
    }
    pub fn is_blank(&self) -> bool {
        self.current.0.is_empty() && self.new.0.is_empty() && self.confirm.0.is_empty()
    }
}

pub fn action(msg: &Msg) -> Option<String> {
    match msg {
        Msg::PickPhoto => Some("clicou em trocar foto".into()),
        Msg::Submit => Some("clicou em trocar senha".into()),
        _ => None,
    }
}

/// Foto pronta pra subir: JPEG de até [`LADO`] e a cor dominante, `#rrggbb`.
fn prepare(path: &Path) -> Result<(Vec<u8>, String), String> {
    let unreadable = || "Não foi possível ler o arquivo.".to_owned();
    if std::fs::metadata(path).map_err(|_| unreadable())?.len() > MAX_ORIGINAL {
        return Err("A foto passa de 30 MB.".into());
    }
    let bytes = std::fs::read(path).map_err(|_| unreadable())?;
    let bad = || "Não foi possível abrir a imagem. Use JPG, PNG, WebP ou GIF.".to_owned();
    let jpeg = crate::chat::jpeg(&bytes, LADO).ok_or_else(bad)?;
    let rgba = image::load_from_memory(&jpeg)
        .map_err(|_| bad())?
        .to_rgba8();
    let color = dominant_color(&rgba).ok_or_else(bad)?;
    Ok((jpeg, color))
}

fn photo_error(e: Error) -> String {
    match e {
        Error::Unsupported => "Formato não aceito: use JPG, PNG, WebP ou GIF.".into(),
        Error::Server(413) => "A foto passa de 5 MB.".into(),
        Error::Offline => "Sem conexão com o servidor. Tente de novo.".into(),
        Error::Unauthorized => "Sua sessão expirou. Entre de novo.".into(),
        _ => "Não foi possível trocar a foto. Tente de novo.".into(),
    }
}

pub fn update(m: &mut Main, msg: Msg) -> Task<App> {
    let client = m.client.clone();
    let p = &mut m.profile;
    match msg {
        Msg::PickPhoto => {
            if p.photo_busy {
                return Task::none();
            }
            (p.photo_busy, p.photo_error, p.photo_done) = (true, None, false);
            Task::future(async {
                App::Profile(Msg::Picked(
                    crate::chat::pick_file("Escolher foto", Some(FORMATS)).await,
                ))
            })
        }
        Msg::Picked(None) => {
            p.photo_busy = false;
            Task::none()
        }
        Msg::Picked(Some(path)) => Task::future(async move {
            let sent = async {
                let prepared = tokio::task::spawn_blocking(move || prepare(&path))
                    .await
                    .map_err(|e| e.to_string())??;
                client
                    .upload_avatar(prepared.0, &prepared.1)
                    .await
                    .map_err(photo_error)
            };
            App::Profile(Msg::Photo(sent.await))
        }),
        Msg::Photo(Err(e)) => {
            (p.photo_busy, p.photo_error) = (false, Some(e));
            Task::none()
        }
        Msg::Photo(Ok(path)) => {
            (p.photo_busy, p.photo_done) = (false, true);
            m.user.avatar_url = Some(path.clone());
            m.avatar_paths.insert(m.user.username.clone(), path);
            // O caminho é novo: baixa a foto e ela troca na sidebar, nos tiles e nos membros.
            m.fetch_avatars()
        }
        Msg::Current(s) => {
            (p.current, p.done) = (s, false);
            Task::none()
        }
        Msg::New(s) => {
            (p.new, p.done) = (s, false);
            Task::none()
        }
        Msg::Confirm(s) => {
            (p.confirm, p.done) = (s, false);
            Task::none()
        }
        Msg::Show => {
            p.show = !p.show;
            Task::none()
        }
        Msg::Submit => {
            if p.busy {
                return Task::none();
            }
            p.done = false;
            if p.current.0.is_empty() || p.new.0.is_empty() || p.confirm.0.is_empty() {
                p.error = Some("Preencha os três campos.".into());
                return Task::none();
            }
            if p.new != p.confirm {
                p.error = Some("A confirmação não bate com a nova senha.".into());
                return Task::none();
            }
            (p.busy, p.error) = (true, None);
            let (current, new, confirm) = (p.current.clone(), p.new.clone(), p.confirm.clone());
            Task::future(async move {
                App::Profile(Msg::Changed(
                    client.change_password(&current, &new, &confirm).await,
                ))
            })
        }
        Msg::Changed(Err(e)) => {
            p.busy = false;
            p.error = Some(match e {
                PasswordError::Rejected(reason) => reason,
                PasswordError::Other(Error::Offline) => {
                    "Sem conexão com o servidor. Tente de novo.".into()
                }
                PasswordError::Other(Error::Unauthorized) => {
                    "Sua sessão expirou. Entre de novo.".into()
                }
                PasswordError::Other(_) => "Não foi possível trocar a senha. Tente de novo.".into(),
            });
            Task::none()
        }
        Msg::Changed(Ok(cookie)) => {
            *p = Profile {
                done: true,
                ..Profile::default()
            };
            // O servidor derrubou o cookie velho: o novo vale daqui pra frente e fica no cofre.
            let Some(cookie) = cookie else {
                return Task::none();
            };
            m.client = m.client.with_cookie(cookie.clone());
            Task::future(session::save(m.server.clone(), cookie)).map(App::VaultSaved)
        }
    }
}

/// Cor dominante da foto em `#rrggbb`, o mesmo cálculo do site: histograma de 8x8x8 baldes,
/// fora os pixels quase transparentes e, enquanto sobrar, os quase brancos e quase pretos.
/// Vence o balde mais cheio (o primeiro, no empate), e a cor é a média dos pixels dele.
pub fn dominant_color(img: &image::RgbaImage) -> Option<String> {
    #[derive(Clone, Copy, Default)]
    struct Bucket {
        count: u32,
        first: usize,
        sum: [u64; 3],
    }
    let img = if img.width().max(img.height()) > 64 {
        let (w, h) = (img.width(), img.height());
        let k = 64.0 / w.max(h) as f32;
        let size = |v: u32| ((v as f32 * k).round() as u32).max(1);
        image::imageops::resize(img, size(w), size(h), image::imageops::FilterType::Triangle)
    } else {
        img.clone()
    };
    let mut main = [Bucket::default(); 512];
    let mut fallback = [Bucket::default(); 512];
    for (at, px) in img.pixels().enumerate() {
        let [r, g, b, a] = px.0;
        if a < 128 {
            continue;
        }
        let luma = 0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b);
        let set = if !(24.0..=232.0).contains(&luma) {
            &mut fallback
        } else {
            &mut main
        };
        let key = usize::from(r / 32) * 64 + usize::from(g / 32) * 8 + usize::from(b / 32);
        let bucket = &mut set[key];
        if bucket.count == 0 {
            bucket.first = at;
        }
        bucket.count += 1;
        for (acc, c) in bucket.sum.iter_mut().zip([r, g, b]) {
            *acc += u64::from(c);
        }
    }
    let best = |set: &[Bucket; 512]| {
        set.iter()
            .filter(|b| b.count > 0)
            .max_by_key(|b| (b.count, std::cmp::Reverse(b.first)))
            .copied()
    };
    let win = best(&main).or_else(|| best(&fallback))?;
    let avg = |c: u64| (c as f64 / f64::from(win.count)).round() as u8;
    Some(format!(
        "#{:02x}{:02x}{:02x}",
        avg(win.sum[0]),
        avg(win.sum[1]),
        avg(win.sum[2])
    ))
}

/// A aba Perfil.
pub fn panel(m: &Main) -> Element<'_, App> {
    let p = &m.profile;
    let name = m.user.username.as_str();
    let small = |label: &'static str, msg: Option<App>| {
        button(text(label).size(14).font(theme::SEMIBOLD))
            .padding([9, 16])
            .style(theme::outline)
            .on_press_maybe(msg)
    };
    let note = |line: &str, color| text(line.to_owned()).size(13).color(color);

    let change = small(
        if p.photo_busy {
            "Enviando…"
        } else {
            "Trocar foto"
        },
        (!p.photo_busy).then_some(App::Profile(Msg::PickPhoto)),
    );
    let status = p
        .photo_error
        .as_deref()
        .map(|e| note(e, red()))
        .or_else(|| p.photo_done.then(|| note("Foto trocada.", green())));
    let photo = column![
        row![avatar::view(name, m.avatar(name), 72.0), change]
            .spacing(16)
            .align_y(Alignment::Center),
        text("JPG, PNG, WebP ou GIF. A foto é reduzida pra 512 px antes de subir.")
            .size(13)
            .color(fg2()),
    ]
    .push(status)
    .spacing(10);

    let field = |label: &'static str, value: &Secret, make: fn(Secret) -> Msg, last: bool| {
        let mut input = text_input("", &value.0)
            .size(15.2)
            .padding([9, 12])
            .secure(!p.show)
            .style(theme::field);
        if !p.busy {
            input = input.on_input(move |s| App::Profile(make(Secret(s))));
            if last {
                input = input.on_submit(App::Profile(Msg::Submit));
            }
        }
        column![text(label).size(14).color(fg2()), input].spacing(6)
    };
    let eye = button(icon(if p.show { EYE_OFF } else { EYE }, 18.0, fg2()))
        .padding(6)
        .style(theme::ghost)
        .on_press(App::Profile(Msg::Show));
    let eye = tipped(
        eye.into(),
        if p.show {
            "Esconder as senhas"
        } else {
            "Mostrar as senhas"
        },
    );
    let submit = button(
        text(if p.busy {
            "Trocando…"
        } else {
            "Trocar senha"
        })
        .size(14)
        .font(theme::SEMIBOLD),
    )
    .padding([9, 16])
    .style(theme::primary)
    .on_press_maybe((!p.busy).then_some(App::Profile(Msg::Submit)));
    let result = p
        .error
        .as_deref()
        .map(|e| note(e, red()))
        .or_else(|| p.done.then(|| note("Senha trocada.", green())));
    let password = column![
        row![
            text("Senha")
                .size(16)
                .font(theme::SEMIBOLD)
                .width(Length::Fill),
            eye
        ]
        .align_y(Alignment::Center),
        field("Senha atual", &p.current, Msg::Current, false),
        field("Nova senha", &p.new, Msg::New, false),
        field("Confirmar a nova senha", &p.confirm, Msg::Confirm, true),
        row![submit]
            .push(result)
            .spacing(12)
            .align_y(Alignment::Center),
    ]
    .spacing(10);

    column![
        text("Perfil").size(20).font(theme::DISPLAY),
        photo,
        password
    ]
    .spacing(24)
    .max_width(420)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    #[test]
    fn cor_dominante_como_o_site() {
        let hex = |img: &RgbaImage| dominant_color(img);
        // Vermelho domina, o fundo branco não conta.
        let mut img = RgbaImage::from_pixel(10, 10, Rgba([255, 255, 255, 255]));
        for x in 0..4 {
            for y in 0..10 {
                img.put_pixel(x, y, Rgba([200, 30, 40, 255]));
            }
        }
        assert_eq!(hex(&img).as_deref(), Some("#c81e28"));
        // Só branco: o histograma descartado serve, em vez de nada.
        let branco = RgbaImage::from_pixel(4, 4, Rgba([250, 250, 250, 255]));
        assert_eq!(hex(&branco).as_deref(), Some("#fafafa"));
        // Transparente demais não é cor.
        assert_eq!(hex(&RgbaImage::from_pixel(4, 4, Rgba([9, 9, 9, 0]))), None);
        // Empate: o balde que apareceu primeiro.
        let mut dois = RgbaImage::from_pixel(2, 1, Rgba([0, 200, 0, 255]));
        dois.put_pixel(1, 0, Rgba([0, 0, 200, 255]));
        assert_eq!(hex(&dois).as_deref(), Some("#00c800"));
        // Grande é reduzida a 64 antes de contar, e a média do balde fica exata.
        assert_eq!(
            hex(&RgbaImage::from_pixel(640, 320, Rgba([10, 120, 250, 255]))).as_deref(),
            Some("#0a78fa")
        );
    }

    #[test]
    fn foto_sai_em_512_jpeg_com_a_cor() {
        let dir = std::env::temp_dir().join(format!("concord-foto-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let grande = dir.join("grande.png");
        RgbaImage::from_pixel(2048, 1024, Rgba([200, 30, 40, 255]))
            .save(&grande)
            .unwrap();
        let (jpeg, cor) = prepare(&grande).unwrap();
        let out = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((out.width(), out.height()), (512, 256));
        assert!(jpeg.starts_with(&[0xff, 0xd8]));
        assert!(cor.starts_with('#') && cor.len() == 7);
        let texto = dir.join("nota.txt");
        std::fs::write(&texto, "oi").unwrap();
        assert!(prepare(&texto).unwrap_err().contains("abrir a imagem"));
        assert!(prepare(&dir.join("nao-existe.png")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Foto e senha contra o site local, numa conta de teste criada e apagada aqui pela API
    /// de admin. Uso, com o `npm run dev` do site:
    /// `CONCORD_URL=... CONCORD_USER=... CONCORD_PASS=... cargo test bancada_perfil -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "precisa do site local e de uma conta admin"]
    async fn bancada_perfil() {
        use crate::api::Client;
        let var = |n: &str| std::env::var(n).unwrap_or_else(|_| panic!("faltou {n}"));
        let base = var("CONCORD_URL");
        let admin_cookie = Client::new(&base, None)
            .login(&var("CONCORD_USER"), &Secret(var("CONCORD_PASS")))
            .await
            .expect("login do admin");
        let http = reqwest::Client::new();
        let cookie_header = |c: &Secret| c.0.clone();
        let nome = format!(
            "bancada-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        );
        let senha = Secret(format!("{}-Zq81!kt", uuid::Uuid::new_v4().simple()));
        let criado: serde_json::Value = http
            .post(format!("{base}/api/users"))
            .header("cookie", cookie_header(&admin_cookie))
            .json(&serde_json::json!({"username": nome, "password": senha.0, "isAdmin": false}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let id = criado["id"].as_i64().expect("conta de teste criada");
        let me = |c: &Secret| {
            let http = http.clone();
            let url = format!("{base}/api/auth/me");
            let cookie = cookie_header(c);
            async move {
                http.get(url)
                    .header("cookie", cookie)
                    .send()
                    .await
                    .unwrap()
                    .json::<serde_json::Value>()
                    .await
                    .unwrap()
            }
        };
        let resultado = async {
            let cookie = Client::new(&base, None)
                .login(&nome, &senha)
                .await
                .expect("login da conta de teste");
            let client = Client::new(&base, Some(cookie.clone()));

            // Foto: vermelha com fundo branco, 1200x800, escolhida como um arquivo do disco.
            let dir = std::env::temp_dir().join(format!("concord-bancada-{id}"));
            std::fs::create_dir_all(&dir).unwrap();
            let arquivo = dir.join("foto.png");
            let mut img = RgbaImage::from_pixel(1200, 800, Rgba([255, 255, 255, 255]));
            for x in 0..700 {
                for y in 0..800 {
                    img.put_pixel(x, y, Rgba([200, 30, 40, 255]));
                }
            }
            img.save(&arquivo).unwrap();
            let (jpeg, cor) = prepare(&arquivo).unwrap();
            let caminho = client
                .upload_avatar(jpeg, &cor)
                .await
                .expect("subir a foto");
            let baixada = client.avatar(&caminho).await.expect("baixar a foto");
            let baixada = image::load_from_memory(&baixada).unwrap();
            println!(
                "PERFIL foto: {caminho}, cor {cor}, volta {}x{}",
                baixada.width(),
                baixada.height()
            );
            assert_eq!((baixada.width(), baixada.height()), (512, 341));
            let dados = me(&cookie).await;
            assert_eq!(
                dados["avatarColor"],
                cor.as_str(),
                "o servidor guardou a cor"
            );
            assert_eq!(dados["avatarUrl"], caminho.as_str());
            std::fs::remove_dir_all(&dir).unwrap();
            // Arquivo que não é imagem: o servidor recusa pelo formato.
            assert_eq!(
                client.upload_avatar(b"nada".to_vec(), "#aabbcc").await,
                Err(Error::Unsupported)
            );

            // Senha: cada erro do servidor vira a frase, e a troca certa devolve o cookie novo.
            let nova = Secret(format!("{}-Nv72?pw", uuid::Uuid::new_v4().simple()));
            let rej = |e| match e {
                PasswordError::Rejected(m) => m,
                outro => panic!("{outro:?}"),
            };
            let errada = client
                .change_password(&Secret("errada".into()), &nova, &nova)
                .await
                .unwrap_err();
            assert_eq!(rej(errada), "Senha atual incorreta.");
            let fraca = client
                .change_password(&senha, &Secret("curta".into()), &Secret("curta".into()))
                .await
                .unwrap_err();
            println!("PERFIL senha curta: {}", rej(fraca));
            let diferente = client
                .change_password(&senha, &nova, &Secret("outra".into()))
                .await
                .unwrap_err();
            assert_eq!(rej(diferente), "A confirmação não bate com a nova senha.");
            let novo_cookie = client
                .change_password(&senha, &nova, &nova)
                .await
                .expect("trocou")
                .expect("o servidor reemite o cookie");
            // O cookie velho morreu; o novo vale, e o login com a senha nova também.
            assert_eq!(client.me().await, Err(Error::Unauthorized));
            let vivo = client.with_cookie(novo_cookie);
            assert_eq!(vivo.me().await.unwrap().username, nome);
            Client::new(&base, None)
                .login(&nome, &nova)
                .await
                .expect("senha nova");
            assert_eq!(
                Client::new(&base, None).login(&nome, &senha).await,
                Err(Error::BadCredentials)
            );
            println!("PERFIL senha: erros traduzidos, cookie velho morreu, novo vale");
        }
        .await;
        // A conta de teste sai de qualquer jeito.
        let apagou = http
            .delete(format!("{base}/api/users/{id}"))
            .header("cookie", cookie_header(&admin_cookie))
            .send()
            .await
            .unwrap();
        assert!(
            apagou.status().is_success(),
            "apagar a conta de teste: {}",
            apagou.status()
        );
        println!("PERFIL conta de teste apagada");
        resultado
    }
}
