//! Chat da call, o mesmo do site (`Chat` do LiveKit): text stream no tópico `lk.chat`, uma
//! mensagem por stream, com o id do stream. O tópico antigo `lk-chat-topic` leva um JSON
//! `{id, timestamp, message, ignoreLegacy}`; o site marca `ignoreLegacy` quando o servidor já
//! entrega o stream, e então essa cópia é descartada, senão a mensagem apareceria duas vezes.
//! As mensagens vivem só enquanto a call.
use futures_util::{Stream, StreamExt};
use livekit::data_stream::api::{StreamReader, TextStreamReader};
use serde::Deserialize;

pub const TOPIC: &str = "lk.chat";
pub const LEGACY_TOPIC: &str = "lk-chat-topic";
/// Passou disso o stream é descartado: vem de outra pessoa, e o chat é de frases.
const MAX_BYTES: usize = 64 * 1024;

/// Uma mensagem na tela.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// Id do stream, igual nos dois lados. Com a identity de quem mandou, é a chave.
    pub id: String,
    pub identity: String,
    /// O nome de quem mandou.
    pub from: String,
    /// Hora do envio, em ms desde 1970.
    pub at: i64,
    pub text: String,
    /// Foi esta instalação que mandou.
    pub mine: bool,
}

/// Lê o stream inteiro, até [`MAX_BYTES`]. `None`: vazio, grande demais ou com erro.
async fn collect<E>(mut chunks: impl Stream<Item = Result<String, E>> + Unpin) -> Option<String> {
    let mut text = String::new();
    while let Some(chunk) = chunks.next().await {
        text.push_str(&chunk.ok()?);
        if text.len() > MAX_BYTES {
            return None;
        }
    }
    Some(text).filter(|t| !t.trim().is_empty())
}

/// Mensagem de um text stream em [`TOPIC`], de quem tem essa `identity` e esse `from`.
pub async fn read(reader: TextStreamReader, identity: &str, from: &str) -> Option<Line> {
    let (id, at) = {
        let info = reader.info();
        (info.id.clone(), info.timestamp.timestamp_millis())
    };
    let text = collect(reader).await?;
    Some(Line {
        id,
        identity: identity.to_owned(),
        from: from.to_owned(),
        at,
        text,
        mine: false,
    })
}

/// Mensagem do tópico antigo. `None` se não é JSON de chat ou se o site marcou pra ignorar.
pub fn legacy(payload: &[u8], identity: &str, from: &str) -> Option<Line> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Body {
        id: Option<String>,
        timestamp: Option<i64>,
        message: String,
        #[serde(default)]
        ignore_legacy: bool,
    }
    let body: Body = serde_json::from_slice(payload).ok()?;
    if body.ignore_legacy || body.message.trim().is_empty() {
        return None;
    }
    let at = body.timestamp.unwrap_or_default();
    Some(Line {
        id: body.id.unwrap_or_else(|| at.to_string()),
        identity: identity.to_owned(),
        from: from.to_owned(),
        at,
        text: body.message,
        mine: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;

    #[test]
    fn json_antigo_vira_linha_e_ignore_legacy_some() {
        let ok = br#"{"id":"abc","timestamp":1700000000000,"message":"oi"}"#;
        let line = legacy(ok, "ana__x", "Ana").unwrap();
        assert_eq!(
            (
                line.id.as_str(),
                line.at,
                line.text.as_str(),
                line.from.as_str()
            ),
            ("abc", 1_700_000_000_000, "oi", "Ana")
        );
        let dobrada = br#"{"id":"abc","timestamp":1,"message":"oi","ignoreLegacy":true}"#;
        assert_eq!(legacy(dobrada, "ana__x", "Ana"), None, "o stream já trouxe");
        let aberta = br#"{"id":"abc","timestamp":1,"message":"oi","ignoreLegacy":false}"#;
        assert!(legacy(aberta, "a", "A").is_some());
        assert_eq!(legacy(b"nada", "a", "A"), None);
        assert_eq!(legacy(br#"{"message":"  "}"#, "a", "A"), None);
    }

    #[test]
    fn stream_junta_pedacos_e_barra_vazio_erro_e_gigante() {
        let pedacos = |v: Vec<Result<&str, ()>>| {
            collect(futures_util::stream::iter(
                v.into_iter().map(|r| r.map(str::to_owned)),
            ))
            .now_or_never()
            .unwrap()
        };
        assert_eq!(pedacos(vec![Ok("ol"), Ok("á")]).as_deref(), Some("olá"));
        assert_eq!(pedacos(vec![Ok("  ")]), None);
        assert_eq!(pedacos(vec![Ok("a"), Err(())]), None);
        let grande = "x".repeat(MAX_BYTES + 1);
        let g = collect(futures_util::stream::iter([Ok::<_, ()>(grande)]))
            .now_or_never()
            .unwrap();
        assert_eq!(g, None);
    }
}
