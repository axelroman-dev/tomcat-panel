//! Alertas por webhook (Slack, Teams o JSON propio) y por Telegram. Las URL de los webhooks y el
//! token del bot son secretos: no aparecen en ningún mensaje de error ni en el historial.

use crate::alerts::{Telegram, Webhook, WebhookKind};
use serde_json::{json, Value};
use std::time::Duration;

/// Una alerta, lista para cualquier canal.
pub struct Message<'a> {
    /// down, start, deploy, disk, cert o test.
    pub event: &'a str,
    pub instance: &'a str,
    pub title: &'a str,
    pub body: &'a str,
}

/// Telegram corta en 4096 caracteres; se deja margen para el título.
const TELEGRAM_MAX: usize = 3900;

/// Lo que se manda a cada tipo de webhook.
pub fn webhook_payload(kind: WebhookKind, m: &Message, host: &str, time: &str) -> Value {
    match kind {
        WebhookKind::Slack => json!({ "text": format!("*{}*\n{}", m.title, m.body) }),
        // Workflows espera una Adaptive Card dentro de un mensaje; la 1.4 es la que todos muestran.
        WebhookKind::Teams => json!({
            "type": "message",
            "attachments": [{
                "contentType": "application/vnd.microsoft.card.adaptive",
                "contentUrl": null,
                "content": {
                    "$schema": "http://adaptivecards.io/schemas/adaptive-card.json",
                    "type": "AdaptiveCard",
                    "version": "1.4",
                    "body": teams_blocks(m),
                },
            }],
        }),
        WebhookKind::Json => json!({
            "source": "tomcat-panel",
            "event": m.event,
            "instance": m.instance,
            "title": m.title,
            "text": m.body,
            "host": host,
            "time": time,
        }),
    }
}

/// Teams junta en un párrafo las líneas de un mismo TextBlock: va una por bloque, y una línea en
/// blanco se nota como más espacio antes del bloque siguiente.
fn teams_blocks(m: &Message) -> Vec<Value> {
    let mut blocks = vec![json!({ "type": "TextBlock", "text": m.title, "weight": "Bolder", "size": "Medium", "wrap": true })];
    let mut gap = true;
    for line in m.body.lines() {
        if line.trim().is_empty() {
            gap = true;
            continue;
        }
        blocks.push(json!({ "type": "TextBlock", "text": line, "wrap": true, "spacing": if gap { "Medium" } else { "None" } }));
        gap = false;
    }
    blocks
}

/// Texto plano, sin formato: así ningún carácter del log rompe el mensaje.
pub fn telegram_payload(chat_id: &str, m: &Message) -> Value {
    let mut text = format!("{}\n\n{}", m.title, m.body);
    if text.chars().count() > TELEGRAM_MAX {
        text = text.chars().take(TELEGRAM_MAX).collect::<String>() + "…";
    }
    json!({ "chat_id": chat_id, "text": text, "disable_web_page_preview": true })
}

/// El servidor y nada más, para el historial: hooks.slack.com, prod-12.westus.logic.azure.com…
pub fn shown_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split(['/', '?', '#']).next().unwrap_or("").rsplit('@').next().unwrap_or("").to_string()
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent("tomcat-panel")
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())
}

/// El error de red sin la URL, que lleva el token.
fn network(e: reqwest::Error) -> String {
    let e = e.without_url();
    if e.is_timeout() {
        "no respondió a tiempo".into()
    } else if e.is_connect() {
        format!("no se pudo conectar ({e}). Revisa que este equipo tenga salida a internet o al servidor del webhook")
    } else {
        e.to_string()
    }
}

/// Manda el mensaje al webhook. Devuelve a dónde fue, para el historial.
pub async fn send_webhook(w: &Webhook, m: &Message<'_>, host: &str, time: &str) -> Result<String, String> {
    let body = webhook_payload(w.kind, m, host, time).to_string();
    let r = client()?
        .post(&w.url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .map_err(|e| format!("El webhook {}", network(e)))?;
    let status = r.status();
    if status.is_success() {
        return Ok(format!("{} ({})", w.kind.label(), shown_host(&w.url)));
    }
    let text: String = r.text().await.unwrap_or_default().chars().take(300).collect();
    let hint = match status.as_u16() {
        401 | 403 => " La URL no es válida o ya no tiene permiso: cópiala otra vez.",
        404 | 410 => " La URL ya no existe: el webhook se borró o se regeneró.",
        400 if w.kind == WebhookKind::Teams => " Revisa que el flujo use el desencadenador «Al recibir una solicitud de webhook de Teams».",
        _ => "",
    };
    Err(format!("El webhook respondió {status}{}.{hint}", if text.trim().is_empty() { String::new() } else { format!(": {}", text.trim()) }))
}

/// Manda el mensaje por el bot de Telegram. Devuelve a dónde fue, para el historial.
pub async fn send_telegram(t: &Telegram, m: &Message<'_>) -> Result<String, String> {
    let url = format!("https://api.telegram.org/bot{}/sendMessage", t.token);
    let r = client()?
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(telegram_payload(&t.chat_id, m).to_string())
        .send()
        .await
        .map_err(|e| format!("Telegram {}", network(e)))?;
    let status = r.status();
    let answer = json_body(r).await;
    if status.is_success() && answer["ok"] == true {
        return Ok(format!("Telegram (chat {})", t.chat_id));
    }
    Err(explain_telegram(status.as_u16(), answer["description"].as_str().unwrap_or("")))
}

/// La respuesta de Telegram, con lo que hay que hacer.
pub fn explain_telegram(status: u16, description: &str) -> String {
    let lower = description.to_lowercase();
    let hint = if status == 401 || status == 404 {
        "El token no es válido: cópialo otra vez de @BotFather."
    } else if lower.contains("chat not found") {
        "No encuentra ese chat: revisa el número y que el bot esté en el grupo o canal."
    } else if lower.contains("blocked") {
        "Bloquearon al bot en ese chat: desbloquéalo y vuelve a probar."
    } else if lower.contains("initiate conversation") {
        "El bot no puede escribir primero: abre el chat con el bot y pulsa Iniciar."
    } else if lower.contains("not enough rights") || lower.contains("not a member") || lower.contains("kicked") {
        "El bot no puede escribir ahí: agrégalo al grupo o hazlo administrador del canal."
    } else {
        ""
    };
    let said = if description.is_empty() { format!("error {status}") } else { description.to_string() };
    format!("Telegram respondió: {said}. {hint}").trim_end().to_string()
}

/// El cuerpo como JSON si lo es, o vacío (reqwest va sin su función json).
async fn json_body(r: reqwest::Response) -> Value {
    let text = r.text().await.unwrap_or_default();
    serde_json::from_str(&text).unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg() -> Message<'static> {
        Message { event: "down", instance: "Prod", title: "Prod: Tomcat se detuvo", body: "Revisa *catalina.out*." }
    }

    #[test]
    fn formatos_de_webhook() {
        let slack = webhook_payload(WebhookKind::Slack, &msg(), "srv", "2026-12-27 10:00:00");
        assert_eq!(slack["text"], "*Prod: Tomcat se detuvo*\nRevisa *catalina.out*.");
        let teams = webhook_payload(WebhookKind::Teams, &msg(), "srv", "t");
        assert_eq!(teams["type"], "message");
        let card = &teams["attachments"][0];
        assert_eq!(card["contentType"], "application/vnd.microsoft.card.adaptive");
        assert_eq!(card["content"]["type"], "AdaptiveCard");
        assert_eq!(card["content"]["body"][0]["text"], "Prod: Tomcat se detuvo");
        assert_eq!(card["content"]["body"][1]["wrap"], true);
        // Una línea por bloque; la línea en blanco se vuelve espacio.
        let lines = Message { body: "Primera\nSegunda\n\nTercera", ..msg() };
        let body = webhook_payload(WebhookKind::Teams, &lines, "srv", "t")["attachments"][0]["content"]["body"].clone();
        let texts: Vec<(&str, &str)> = body.as_array().unwrap()[1..].iter().map(|b| (b["text"].as_str().unwrap(), b["spacing"].as_str().unwrap())).collect();
        assert_eq!(texts, [("Primera", "Medium"), ("Segunda", "None"), ("Tercera", "Medium")]);
        let raw = webhook_payload(WebhookKind::Json, &msg(), "srv", "t");
        assert_eq!((raw["event"].as_str(), raw["instance"].as_str(), raw["host"].as_str()), (Some("down"), Some("Prod"), Some("srv")));
    }

    #[test]
    fn telegram_en_texto_plano_y_cortado() {
        let p = telegram_payload("-100123", &msg());
        assert_eq!(p["chat_id"], "-100123");
        assert_eq!(p["text"], "Prod: Tomcat se detuvo\n\nRevisa *catalina.out*.");
        assert!(p.get("parse_mode").is_none());
        let long = "x".repeat(5000);
        let big = Message { body: &long, ..msg() };
        assert!(telegram_payload("1", &big)["text"].as_str().unwrap().chars().count() <= TELEGRAM_MAX + 1);
    }

    #[test]
    fn sin_secretos_en_lo_que_se_muestra() {
        assert_eq!(shown_host("https://hooks.slack.com/services/T000/B000/XXXX"), "hooks.slack.com");
        assert_eq!(shown_host("https://prod-12.westus.logic.azure.com:443/workflows/abc?sig=secreto"), "prod-12.westus.logic.azure.com:443");
        assert_eq!(shown_host("https://user:clave@ejemplo.com/x"), "ejemplo.com");
        assert!(explain_telegram(401, "Unauthorized").contains("token"));
        assert!(explain_telegram(400, "Bad Request: chat not found").contains("No encuentra ese chat"));
        assert!(explain_telegram(403, "Forbidden: bot was blocked by the user").contains("Bloquearon"));
        assert!(explain_telegram(403, "Forbidden: bot can't initiate conversation with a user").contains("Iniciar"));
    }
}
