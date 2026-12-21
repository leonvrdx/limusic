//! Personal fork: Brazilian Portuguese lyric translation through the DeepSeek API, triggered only
//! by an explicit click on the lyrics footer's translate button.
//!
//! The API key lives in the `settings` table under [`API_KEY_SETTING`], which is deliberately
//! outside `UI_SETTINGS` and outside every allow list in `backup.rs`: the webview never reads it
//! back, a backup never carries it, and a restore cannot write it. Translations are cached in their
//! own `lyric_translations` table and are never written into `lyrics_cache`, so the lyric editor,
//! the source preview and community submissions only ever see what the provider sent.
//!
//! Nothing in this module runs on its own: no startup hook, no track-change hook, no lyrics fetch
//! hook. The only entry point that contacts the API is [`translate`], called from the
//! `translate_lyrics` command.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::Emitter;

use crate::state::AppState;

/// Fixed endpoint, model, language and prompt version for this simple fork. The cache key names
/// all of them, so changing any of them in a later build invalidates old translations.
pub const ENDPOINT: &str = "https://api.deepseek.com/chat/completions";
pub const MODEL: &str = "deepseek-flash";
pub const TARGET_LANGUAGE: &str = "pt-BR";
pub const PROMPT_VERSION: &str = "1";
pub const TEMPERATURE: f64 = 0.2;
pub const MAX_TOKENS: u32 = 8192;
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Settings row holding the key. Not in `UI_SETTINGS`, not in `backup.rs`.
pub const API_KEY_SETTING: &str = "deepseek_api_key";

/// Event carrying the translation the main lyrics view is currently showing (or `null` when
/// hidden/reset), so the mini player window can mirror it without calling the API itself.
pub const EVENT: &str = "lyric-translation";

pub const ERR_NO_LYRICS: &str = "Não há letra para traduzir.";
pub const ERR_NO_KEY: &str = "Chave do DeepSeek não configurada. Abra Configurações → Letras e salve sua chave para traduzir com IA.";
pub const ERR_INVALID_RESPONSE: &str =
    "O DeepSeek devolveu uma resposta inválida. Tente novamente.";

pub const SYSTEM_PROMPT: &str = r#"Você é um tradutor profissional de letras de música para português brasileiro (pt-BR).

Você receberá o título, o artista, o álbum (quando existirem) e as linhas da letra em JSON. Cada linha tem o índice original "i", o texto "text" e, quando houver, o campo "agent" (voz ou cantor daquela linha, útil para trocas de cantor e backing vocals). A letra inteira é o contexto: traduza todas as linhas em conjunto, não frase por frase isolada.

Regras:
- Use português brasileiro natural e adequado para letras de música.
- Priorize o sentido e a naturalidade antes da literalidade.
- Adapte gírias, expressões idiomáticas e referências culturais com naturalidade.
- Preserve o registro e a intenção de cada linha; palavrões devem ser preservados sem censura, com a mesma força do original.
- Preserve nomes próprios, marcas e títulos de obras.
- Mantenha repetições e refrões coerentes entre si: a mesma linha original recebe a mesma tradução, salvo se o contexto pedir diferente.
- Resolva ambiguidades pelo contexto da música inteira, inclusive pelo campo "agent".
- Se uma linha já estiver em português brasileiro, mantenha-a ou ajuste o mínimo necessário.
- Traduza cada índice "i" recebido exatamente uma vez; não crie, pule, repita nem renumere índices.
- Linhas compostas só de símbolos, interjeições ou vocalizações podem ser mantidas como estão, mas o campo "text" deve ser sempre uma string.
- Não adicione notas, comentários, transliterações, explicações nem qualquer texto fora do JSON.

Responda somente com JSON válido, sem markdown e sem texto fora do JSON, no formato exato:
{"translations":[{"i":0,"text":"tradução da linha 0"},{"i":2,"text":"tradução da linha 2"}]}
"#;

// --- wire types ---------------------------------------------------------------------------------

/// One lyric line as the UI hands it to the translation command. Only what the model and the
/// source fallback need: timing, words and everything else stay in the webview and are never
/// overwritten by a translation response.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TranslationLineInput {
    pub text: String,
    #[serde(default)]
    pub agent: Option<String>,
    /// The translation the lyrics source itself supplied, used only as the no-key fallback.
    #[serde(default)]
    pub translation: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TranslateRequest {
    pub video_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artists: String,
    #[serde(default)]
    pub album: Option<String>,
    pub lines: Vec<TranslationLineInput>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranslationItem {
    pub i: usize,
    pub text: String,
}

/// What `translate_lyrics` returns. `origin` is `"ai"` for DeepSeek (fresh or cached) and
/// `"source"` when no key is configured and the lyrics provider's own translation is shown instead.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TranslationOutput {
    pub origin: String,
    pub fingerprint: String,
    pub translations: Vec<TranslationItem>,
}

/// The translation currently shown for a song, as the mini player reads it back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranslationDisplay {
    pub video_id: String,
    pub fingerprint: String,
    pub origin: String,
    pub translations: Vec<TranslationItem>,
}

/// Payload of the `lyric-translation` event. `null` means nothing is shown.
#[derive(Debug, Clone, Serialize)]
struct DisplayEvent {
    video_id: String,
    fingerprint: String,
    origin: String,
    translations: Vec<TranslationItem>,
    visible: bool,
}

#[derive(Debug, Clone)]
struct ActiveTranslation {
    display: TranslationDisplay,
    visible: bool,
}

impl ActiveTranslation {
    fn event(&self) -> DisplayEvent {
        DisplayEvent {
            video_id: self.display.video_id.clone(),
            fingerprint: self.display.fingerprint.clone(),
            origin: self.display.origin.clone(),
            translations: self.display.translations.clone(),
            visible: self.visible,
        }
    }
}

/// In-memory mirror of what the main lyrics view is currently showing. Never persisted: a fresh
/// launch, a song change or a lyrics change leaves nothing visible to restore.
static ACTIVE: Mutex<Option<ActiveTranslation>> = Mutex::new(None);

// --- hashing and cache key ----------------------------------------------------------------------

fn hash_str(hasher: &mut Sha256, value: &str) {
    hasher.update((value.len() as u64).to_be_bytes());
    hasher.update(value.as_bytes());
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Stable SHA-256 fingerprint of the exact lyric version: every line's text and singer (`agent`),
/// in order, including empty lines so indices stay part of the identity. Unlike `DefaultHasher`,
/// this is stable across Rust versions and processes, which a persisted cache key requires.
pub fn lyrics_fingerprint(lines: &[TranslationLineInput]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"limusic-lyrics-fingerprint-v1\0");
    hasher.update((lines.len() as u64).to_be_bytes());
    for (index, line) in lines.iter().enumerate() {
        hasher.update((index as u64).to_be_bytes());
        hash_str(&mut hasher, &line.text);
        match line.agent.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
            Some(agent) => {
                hasher.update([1u8]);
                hash_str(&mut hasher, agent);
            }
            None => hasher.update([0u8]),
        }
    }
    hex(&hasher.finalize())
}

/// Cache key: `video_id`, the lyric fingerprint, target language, model and prompt version.
pub fn cache_key(video_id: &str, fingerprint: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"limusic-lyric-translation-key-v1\0");
    hash_str(&mut hasher, TARGET_LANGUAGE);
    hash_str(&mut hasher, MODEL);
    hash_str(&mut hasher, PROMPT_VERSION);
    hash_str(&mut hasher, video_id);
    hash_str(&mut hasher, fingerprint);
    hex(&hasher.finalize())
}

// --- prompt -------------------------------------------------------------------------------------

/// One numbered line as sent to the model. `i` is the line's index in the full original lyric,
/// so skipping empty/instrumental lines never shifts the correspondence.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PromptLine<'a> {
    pub i: usize,
    pub text: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<&'a str>,
}

/// Non-empty lines only, keeping their original indices. Empty or instrumental (empty-text) lines
/// stay out of the prompt; every other line keeps its exact index in `lines`.
pub fn prompt_lines(lines: &[TranslationLineInput]) -> Vec<PromptLine<'_>> {
    lines
        .iter()
        .enumerate()
        .filter(|(_, line)| !line.text.trim().is_empty())
        .map(|(i, line)| PromptLine {
            i,
            text: line.text.as_str(),
            agent: line.agent.as_deref().map(str::trim).filter(|a| !a.is_empty()),
        })
        .collect()
}

fn user_prompt(title: &str, artists: &str, album: Option<&str>, sent: &[PromptLine<'_>]) -> String {
    let mut out = String::new();
    if !title.trim().is_empty() {
        out.push_str(&format!("Título: {}\n", title.trim()));
    }
    if !artists.trim().is_empty() {
        out.push_str(&format!("Artista(s): {}\n", artists.trim()));
    }
    if let Some(album) = album.map(str::trim).filter(|a| !a.is_empty()) {
        out.push_str(&format!("Álbum: {album}\n"));
    }
    out.push_str(&format!("Idioma de destino: {TARGET_LANGUAGE}\n"));
    out.push_str(
        "Traduza todas as linhas abaixo usando a música inteira como contexto. As linhas estão em JSON; \"i\" é o índice original da linha e \"agent\", quando presente, indica o cantor ou a voz:\n",
    );
    out.push_str(&serde_json::to_string(sent).unwrap_or_else(|_| "[]".to_owned()));
    out
}

fn request_body(messages: &[Value]) -> Value {
    json!({
        "model": MODEL,
        "messages": messages,
        "temperature": TEMPERATURE,
        "max_tokens": MAX_TOKENS,
        "stream": false,
        // `thinking` is part of the official OpenAI-format Chat Completions API for deepseek-flash;
        // non-thinking mode makes `temperature` take effect and keeps the reply fast.
        "thinking": { "type": "disabled" },
        "response_format": { "type": "json_object" }
    })
}

// --- response parsing ---------------------------------------------------------------------------

fn alphanumeric(original: &str) -> bool {
    original.chars().any(char::is_alphanumeric)
}

/// The model is asked for bare JSON; tolerate a ```json fence if one ever slips through.
fn json_payload(content: &str) -> &str {
    let trimmed = content.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let rest = rest.strip_prefix("json").or_else(|| rest.strip_prefix("JSON")).unwrap_or(rest);
        let rest = rest.trim_start_matches(|c| c == '\r' || c == '\n');
        return rest.trim_end().strip_suffix("```").unwrap_or(rest).trim();
    }
    trimmed
}

/// Parses and validates the model's JSON against the exact set of indices sent. Rejects malformed
/// JSON, non-string fields, duplicates, extras, missing indices and empty translations for lines
/// that contain letters or digits. Error strings are internal only; the UI gets friendly text.
pub fn parse_reply(content: &str, sent: &[PromptLine<'_>]) -> Result<Vec<TranslationItem>, String> {
    let expected: BTreeMap<usize, &str> = sent.iter().map(|line| (line.i, line.text)).collect();
    if expected.is_empty() {
        return Err("no lines".into());
    }
    let value: Value =
        serde_json::from_str(json_payload(content)).map_err(|_| "malformed JSON".to_string())?;
    let object = value.as_object().ok_or_else(|| "root is not an object".to_string())?;
    if object.keys().any(|key| key.as_str() != "translations") {
        return Err("unexpected top-level key".into());
    }
    let items = object
        .get("translations")
        .and_then(Value::as_array)
        .ok_or_else(|| "translations is not an array".to_string())?;
    let mut found: BTreeMap<usize, String> = BTreeMap::new();
    for item in items {
        let item = item.as_object().ok_or_else(|| "item is not an object".to_string())?;
        let index = item
            .get("i")
            .and_then(Value::as_u64)
            .ok_or_else(|| "index is not an integer".to_string())?;
        let index = usize::try_from(index).map_err(|_| "index out of range".to_string())?;
        let text = item
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| "text is not a string".to_string())?;
        if !expected.contains_key(&index) {
            return Err(format!("unexpected index {index}"));
        }
        if found.contains_key(&index) {
            return Err(format!("duplicate index {index}"));
        }
        found.insert(index, text.trim().to_owned());
    }
    if found.len() != expected.len() {
        return Err("missing index".into());
    }
    let mut out = Vec::with_capacity(expected.len());
    for (index, original) in expected {
        let text = found.remove(&index).ok_or_else(|| format!("missing index {index}"))?;
        if alphanumeric(original) && text.is_empty() {
            return Err(format!("empty translation for index {index}"));
        }
        out.push(TranslationItem { i: index, text });
    }
    Ok(out)
}

// --- HTTP ---------------------------------------------------------------------------------------

#[derive(Debug, PartialEq)]
enum ChatError {
    Timeout,
    Network,
    Status(u16),
    Invalid,
}

fn chat_error_message(err: &ChatError) -> String {
    match err {
        ChatError::Timeout => "Tempo esgotado ao falar com o DeepSeek. Tente novamente.".into(),
        ChatError::Network => {
            "Não foi possível conectar ao DeepSeek. Verifique sua internet e tente novamente."
                .into()
        }
        ChatError::Invalid => ERR_INVALID_RESPONSE.into(),
        ChatError::Status(401) | ChatError::Status(403) => {
            "Chave do DeepSeek recusada. Confira a chave em Configurações → Letras.".into()
        }
        ChatError::Status(402) => {
            "Saldo insuficiente na conta DeepSeek. Recarregue e tente novamente.".into()
        }
        ChatError::Status(429) => {
            "Limite de uso ou cota do DeepSeek atingido. Tente novamente mais tarde.".into()
        }
        ChatError::Status(400) | ChatError::Status(404) | ChatError::Status(422) => {
            "O DeepSeek recusou a requisição. Tente novamente mais tarde.".into()
        }
        ChatError::Status(code) if *code >= 500 => {
            "O DeepSeek está indisponível no momento. Tente novamente mais tarde.".into()
        }
        ChatError::Status(code) => {
            format!("Falha ao falar com o DeepSeek (HTTP {code}). Tente novamente.")
        }
    }
}

/// Sends one chat completion and returns the assistant's raw `content`. Status errors, transport
/// failures and unreadable envelopes are classified without ever exposing the response body or the
/// request headers (which carry the key).
async fn call_deepseek(
    endpoint: &str,
    api_key: &str,
    body: &Value,
    timeout: Duration,
) -> Result<String, ChatError> {
    let response = crate::http::client()
        .post(endpoint)
        .timeout(timeout)
        .bearer_auth(api_key)
        .json(body)
        .send()
        .await
        .map_err(|e| if e.is_timeout() { ChatError::Timeout } else { ChatError::Network })?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(ChatError::Status(status));
    }
    let text = response.text().await.map_err(|e| {
        if e.is_timeout() {
            ChatError::Timeout
        } else {
            ChatError::Network
        }
    })?;
    let value: Value = serde_json::from_str(&text).map_err(|_| ChatError::Invalid)?;
    let choice = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .ok_or(ChatError::Invalid)?;
    let finish = choice.get("finish_reason").and_then(Value::as_str).unwrap_or("");
    if finish == "length" || finish == "content_filter" {
        return Err(ChatError::Invalid);
    }
    choice
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(ChatError::Invalid)
}

fn add_format_correction(
    messages: &mut Vec<Value>,
    previous: Option<&str>,
    sent: &[PromptLine<'_>],
) {
    if let Some(content) = previous.filter(|content| !content.trim().is_empty()) {
        messages.push(json!({"role": "assistant", "content": content}));
    }
    let indices: Vec<usize> = sent.iter().map(|line| line.i).collect();
    messages.push(json!({
        "role": "user",
        "content": format!(
            "A resposta anterior não seguiu o formato exigido. Corrija e responda somente com JSON no formato {{\"translations\":[{{\"i\":0,\"text\":\"...\"}}]}}, com exatamente um item para cada um destes índices, sem repetir, faltar nem incluir outros: {:?}. Nenhuma explicação fora do JSON.",
            indices
        )
    }));
}

/// Core translation call against any endpoint (the tests point it at a local stand-in server).
/// One request; if the reply is malformed or misaligned, at most one corrective retry. HTTP,
/// authentication, quota and transport errors are never retried.
async fn translate_with(
    endpoint: &str,
    api_key: &str,
    req: &TranslateRequest,
    timeout: Duration,
) -> Result<Vec<TranslationItem>, String> {
    let sent = prompt_lines(&req.lines);
    if sent.is_empty() {
        return Err(ERR_NO_LYRICS.to_owned());
    }
    let user = user_prompt(&req.title, &req.artists, req.album.as_deref(), &sent);
    let mut messages = vec![
        json!({"role": "system", "content": SYSTEM_PROMPT}),
        json!({"role": "user", "content": user}),
    ];
    for attempt in 0..2 {
        let body = request_body(&messages);
        let content = match call_deepseek(endpoint, api_key, &body, timeout).await {
            Ok(content) => content,
            Err(ChatError::Invalid) if attempt == 0 => {
                add_format_correction(&mut messages, None, &sent);
                continue;
            }
            Err(ChatError::Invalid) => return Err(ERR_INVALID_RESPONSE.to_owned()),
            Err(e) => return Err(chat_error_message(&e)),
        };
        match parse_reply(&content, &sent) {
            Ok(items) => return Ok(items),
            Err(_) if attempt == 0 => add_format_correction(&mut messages, Some(&content), &sent),
            Err(_) => return Err(ERR_INVALID_RESPONSE.to_owned()),
        }
    }
    Err(ERR_INVALID_RESPONSE.to_owned())
}

// --- cache and fallback -------------------------------------------------------------------------

fn cached_translation(
    state: &AppState,
    req: &TranslateRequest,
    key: &str,
) -> Option<Vec<TranslationItem>> {
    let raw = state.db.get_lyric_translation(&req.video_id, key)?;
    let items: Vec<TranslationItem> = serde_json::from_str(&raw).ok()?;
    let sent = prompt_lines(&req.lines);
    let content = serde_json::to_string(&json!({ "translations": items })).ok()?;
    parse_reply(&content, &sent).ok()
}

/// The lyrics provider's own translation, line by line, used only when no key is configured and no
/// AI cache exists. It is not guaranteed to be pt-BR.
fn source_translations(lines: &[TranslationLineInput]) -> Vec<TranslationItem> {
    lines
        .iter()
        .enumerate()
        .filter(|(_, line)| !line.text.trim().is_empty())
        .filter_map(|(i, line)| {
            let text = line.translation.as_deref().map(str::trim).filter(|t| !t.is_empty())?;
            Some(TranslationItem { i, text: text.to_owned() })
        })
        .collect()
}

/// Entry point for the `translate_lyrics` command. Order: valid AI cache first (even without a
/// key), then DeepSeek when a key is configured, then the source translation as fallback when
/// there is no key. Only the DeepSeek branch touches the network.
pub async fn translate(
    state: &AppState,
    req: TranslateRequest,
) -> Result<TranslationOutput, String> {
    let sent = prompt_lines(&req.lines);
    if sent.is_empty() {
        return Err(ERR_NO_LYRICS.to_owned());
    }
    let fingerprint = lyrics_fingerprint(&req.lines);
    let key = cache_key(&req.video_id, &fingerprint);
    if let Some(items) = cached_translation(state, &req, &key) {
        return Ok(TranslationOutput { origin: "ai".into(), fingerprint, translations: items });
    }
    let api_key = state
        .db
        .get_setting(API_KEY_SETTING)
        .map(|key| key.trim().to_owned())
        .filter(|key| !key.is_empty());
    let Some(api_key) = api_key else {
        let source = source_translations(&req.lines);
        if source.is_empty() {
            return Err(ERR_NO_KEY.to_owned());
        }
        return Ok(TranslationOutput {
            origin: "source".into(),
            fingerprint,
            translations: source,
        });
    };
    let items = translate_with(ENDPOINT, &api_key, &req, REQUEST_TIMEOUT).await?;
    if let Ok(json) = serde_json::to_string(&items) {
        state.db.put_lyric_translation(&req.video_id, &key, &json, crate::db::now_secs());
    }
    Ok(TranslationOutput { origin: "ai".into(), fingerprint, translations: items })
}

// --- API key ------------------------------------------------------------------------------------

/// Whether a non-empty DeepSeek key is stored. The key itself never leaves the backend.
pub fn key_configured(db: &crate::db::Db) -> bool {
    db.get_setting(API_KEY_SETTING).map(|key| !key.trim().is_empty()).unwrap_or(false)
}

/// Stores the key in `settings`. Never logs or returns it.
pub fn save_key(db: &crate::db::Db, key: &str) -> Result<(), String> {
    let key = key.trim();
    if key.is_empty() {
        return Err("Informe a chave da API do DeepSeek.".into());
    }
    if key.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("A chave do DeepSeek contém caracteres inválidos.".into());
    }
    db.try_set_setting(API_KEY_SETTING, key).map_err(|_| "Não foi possível salvar a chave.".into())
}

pub fn clear_key(db: &crate::db::Db) {
    db.delete_setting(API_KEY_SETTING);
}

// --- active display (main window -> mini player mirror) -----------------------------------------

fn store_active(next: Option<ActiveTranslation>) {
    let mut guard = ACTIVE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = next;
}

fn emit_active(app: &tauri::AppHandle) {
    let payload = {
        let guard = ACTIVE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.as_ref().map(ActiveTranslation::event)
    };
    let _ = app.emit(EVENT, payload);
}

/// Called by the main lyrics view after it shows a translation (AI or source fallback).
pub fn show_display(app: &tauri::AppHandle, display: TranslationDisplay) {
    store_active(Some(ActiveTranslation { display, visible: true }));
    emit_active(app);
}

/// Hides the current translation while keeping it around, so showing it again needs no API call.
pub fn hide_display(app: &tauri::AppHandle, video_id: &str, fingerprint: &str) {
    {
        let mut guard = ACTIVE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(active) = guard.as_mut() {
            if active.display.video_id == video_id && active.display.fingerprint == fingerprint {
                active.visible = false;
            }
        }
    }
    emit_active(app);
}

/// Drops the active display entirely: song change, lyrics change or a fresh prepare. Emits `null`
/// so the mini player hides at once.
pub fn reset_display(app: &tauri::AppHandle) {
    store_active(None);
    emit_active(app);
}

/// What the mini player should show for `video_id`'s current lyric lines, if anything. The lines
/// are fingerprinted on the backend so a stale translation never lands on changed lyrics.
pub fn active_for(video_id: &str, lines: &[TranslationLineInput]) -> Option<TranslationDisplay> {
    let fingerprint = lyrics_fingerprint(lines);
    let guard = ACTIVE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let active = guard.as_ref()?;
    if !active.visible
        || active.display.video_id != video_id
        || active.display.fingerprint != fingerprint
    {
        return None;
    }
    Some(active.display.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, agent: Option<&str>, translation: Option<&str>) -> TranslationLineInput {
        TranslationLineInput {
            text: text.into(),
            agent: agent.map(str::to_owned),
            translation: translation.map(str::to_owned),
        }
    }

    fn request(lines: Vec<TranslationLineInput>) -> TranslateRequest {
        TranslateRequest {
            video_id: "vid123".into(),
            title: "Song".into(),
            artists: "Artist".into(),
            album: Some("Album".into()),
            lines,
        }
    }

    #[test]
    fn prompt_lines_skip_empty_lines_without_losing_original_indices() {
        let lines = vec![
            line("", None, None),
            line("Hello", None, None),
            line("   ", Some("v1"), None),
            line("World", Some(" v2 "), None),
            line("", Some("v2"), None),
        ];
        let sent = prompt_lines(&lines);
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].i, 1);
        assert_eq!(sent[0].text, "Hello");
        assert_eq!(sent[0].agent, None);
        assert_eq!(sent[1].i, 3);
        assert_eq!(sent[1].text, "World");
        assert_eq!(sent[1].agent, Some("v2"));
        let json = serde_json::to_value(&sent).unwrap();
        assert_eq!(json[0], json!({"i": 1, "text": "Hello"}));
        assert_eq!(json[1], json!({"i": 3, "text": "World", "agent": "v2"}));
    }

    #[test]
    fn user_prompt_carries_metadata_and_numbered_lines() {
        let lines = vec![line("", None, None), line("Hello", Some("v1"), None)];
        let sent = prompt_lines(&lines);
        let prompt = user_prompt("Song", "Artist", Some("Album"), &sent);
        assert!(prompt.contains("Título: Song"));
        assert!(prompt.contains("Artista(s): Artist"));
        assert!(prompt.contains("Álbum: Album"));
        assert!(prompt.contains("pt-BR"));
        assert!(prompt.contains(r#"[{"i":1,"text":"Hello","agent":"v1"}]"#));
        // Without an album the line is left out entirely.
        let prompt = user_prompt("Song", "Artist", None, &sent);
        assert!(!prompt.contains("Álbum:"));
    }

    #[test]
    fn parse_accepts_valid_json_in_any_order_and_ignores_a_fence() {
        let lines =
            vec![line("Hello", None, None), line("", None, None), line("World", None, None)];
        let sent = prompt_lines(&lines);
        let content = r#"{"translations":[{"i":2,"text":"Mundo"},{"i":0,"text":"Olá"}]}"#;
        let items = parse_reply(content, &sent).unwrap();
        assert_eq!(
            items,
            vec![
                TranslationItem { i: 0, text: "Olá".into() },
                TranslationItem { i: 2, text: "Mundo".into() }
            ]
        );
        let fenced = format!("```json\n{content}\n```");
        assert_eq!(parse_reply(&fenced, &sent).unwrap(), items);
        // A symbol-only line may come back empty.
        let symbol = vec![line("♪", None, None)];
        let sent = prompt_lines(&symbol);
        let items = parse_reply(r#"{"translations":[{"i":0,"text":""}]}"#, &sent).unwrap();
        assert_eq!(items[0].text, "");
    }

    #[test]
    fn parse_rejects_missing_extra_duplicate_and_malformed_replies() {
        let lines =
            vec![line("Hello", None, None), line("", None, None), line("World", None, None)];
        let sent = prompt_lines(&lines);
        let bad = [
            // missing index 2
            r#"{"translations":[{"i":0,"text":"Olá"}]}"#,
            // extra index 1 (never sent)
            r#"{"translations":[{"i":0,"text":"Olá"},{"i":1,"text":"Extra"},{"i":2,"text":"Mundo"}]}"#,
            // duplicate index 0
            r#"{"translations":[{"i":0,"text":"Olá"},{"i":0,"text":"Oi"},{"i":2,"text":"Mundo"}]}"#,
            // malformed JSON
            r#"{"translations":[{"i":0,"text":"Olá"}"#,
            // index as string instead of number
            r#"{"translations":[{"i":"0","text":"Olá"},{"i":2,"text":"Mundo"}]}"#,
            // text as number instead of string
            r#"{"translations":[{"i":0,"text":5},{"i":2,"text":"Mundo"}]}"#,
            // empty translation for a line with words
            r#"{"translations":[{"i":0,"text":"   "},{"i":2,"text":"Mundo"}]}"#,
            // extra top-level key
            r#"{"translations":[{"i":0,"text":"Olá"},{"i":2,"text":"Mundo"}],"note":"x"}"#,
            // blank content (JSON mode can answer spaces)
            "   ",
        ];
        for content in bad {
            assert!(parse_reply(content, &sent).is_err(), "should reject: {content}");
        }
    }

    #[test]
    fn fingerprint_and_cache_key_change_with_text_agent_or_video() {
        let base = vec![line("Hello", None, None), line("World", Some("v1"), None)];
        let same = base.clone();
        let changed_text = vec![line("Hello!", None, None), line("World", Some("v1"), None)];
        let changed_agent = vec![line("Hello", None, None), line("World", Some("v2"), None)];
        let added_agent = vec![line("Hello", None, None), line("World", None, None)];

        let fp = lyrics_fingerprint(&base);
        assert_eq!(fp.len(), 64);
        assert_eq!(fp, lyrics_fingerprint(&same), "same lyric, same fingerprint");
        assert_ne!(fp, lyrics_fingerprint(&changed_text));
        assert_ne!(fp, lyrics_fingerprint(&changed_agent));
        assert_ne!(fp, lyrics_fingerprint(&added_agent));
        assert_ne!(lyrics_fingerprint(&base), lyrics_fingerprint(&changed_text));

        let key = cache_key("vid123", &fp);
        assert_eq!(key, cache_key("vid123", &fp));
        assert_ne!(key, cache_key("other", &fp));
        assert_ne!(key, cache_key("vid123", &lyrics_fingerprint(&changed_text)));
        // Different lines that would concatenate to the same string still differ (length framing).
        let a = vec![line("ab", None, None), line("c", None, None)];
        let b = vec![line("a", None, None), line("bc", None, None)];
        assert_ne!(lyrics_fingerprint(&a), lyrics_fingerprint(&b));
    }

    #[test]
    fn key_is_never_exposed_in_settings_backup_or_restore() {
        let db = crate::db::Db::open(std::path::Path::new(":memory:")).unwrap();
        assert!(!key_configured(&db));
        save_key(&db, "  sk-test-not-a-real-key  ").unwrap();
        assert!(key_configured(&db));
        assert_eq!(db.get_setting(API_KEY_SETTING).as_deref(), Some("sk-test-not-a-real-key"));
        // Whitespace inside a key is rejected, an empty key too.
        assert!(save_key(&db, "   ").is_err());
        assert!(save_key(&db, "sk-bad key").is_err());

        // What `get_settings` can return: only UI_SETTINGS rows.
        let exposed: Vec<(String, String)> = db
            .all_settings()
            .into_iter()
            .filter(|(k, _)| crate::commands::UI_SETTINGS.contains(&k.as_str()))
            .collect();
        assert!(exposed
            .iter()
            .all(|(k, v)| k.as_str() != API_KEY_SETTING && !v.contains("sk-test-not-a-real-key")));
        assert!(!crate::commands::UI_SETTINGS.contains(&API_KEY_SETTING));

        // Backup export carries no trace of the key.
        let kinds: Vec<String> = ["settings", "playlists", "history", "connections", "credentials"]
            .iter()
            .map(|kind| (*kind).to_owned())
            .collect();
        let backup = crate::backup::export(&db, &kinds, std::collections::BTreeMap::new()).unwrap();
        let text = serde_json::to_string(&backup).unwrap();
        assert!(!text.contains("sk-test-not-a-real-key"));
        assert!(!text.contains(API_KEY_SETTING));

        // A hand-edited backup cannot inject the key through Settings or Credentials either.
        let target = crate::db::Db::open(std::path::Path::new(":memory:")).unwrap();
        let mut edited = backup;
        let injected = [(API_KEY_SETTING, "sk-injected")];
        for (key, value) in injected {
            edited.settings.as_mut().unwrap().values.insert(key.into(), value.into());
            edited.connections.as_mut().unwrap().insert(key.into(), value.into());
            edited.credentials.as_mut().unwrap().values.insert(key.into(), value.into());
        }
        crate::backup::restore(&target, &edited, &kinds).unwrap();
        assert_eq!(target.get_setting(API_KEY_SETTING), None);

        clear_key(&db);
        assert!(!key_configured(&db));
        assert_eq!(db.get_setting(API_KEY_SETTING), None);
    }

    #[test]
    fn translation_cache_is_per_song_and_key_and_never_touches_lyrics_cache() {
        let db = crate::db::Db::open(std::path::Path::new(":memory:")).unwrap();
        let cached = r#"[{"i":1,"text":"Olá"}]"#;
        assert!(db.get_lyric_translation("v1", "k1").is_none());
        db.put_lyric_translation("v1", "k1", cached, 10);
        assert_eq!(db.get_lyric_translation("v1", "k1").as_deref(), Some(cached));
        assert!(db.get_lyric_translation("v2", "k1").is_none());
        // A newer lyric version replaces the old row for this song.
        db.put_lyric_translation("v1", "k2", "[]", 11);
        assert!(db.get_lyric_translation("v1", "k1").is_none());
        assert_eq!(db.get_lyric_translation("v1", "k2").as_deref(), Some("[]"));
        // `lyrics_cache` stays empty: the AI translation is not a source lyric.
        assert!(db.get_lyrics("v1", 100, 100).is_none());
        db.clear_lyric_translations();
        assert!(db.get_lyric_translation("v1", "k2").is_none());
    }

    #[test]
    fn error_messages_are_short_portuguese_and_name_each_case() {
        assert!(chat_error_message(&ChatError::Status(401)).contains("recusada"));
        assert!(chat_error_message(&ChatError::Status(403)).contains("recusada"));
        assert!(chat_error_message(&ChatError::Status(402)).contains("Saldo"));
        assert!(chat_error_message(&ChatError::Status(429)).contains("Limite"));
        assert!(chat_error_message(&ChatError::Timeout).contains("Tempo esgotado"));
        assert!(chat_error_message(&ChatError::Network).contains("conectar"));
        assert!(chat_error_message(&ChatError::Invalid).contains("inválida"));
        assert!(chat_error_message(&ChatError::Status(400)).contains("recusou"));
        assert!(chat_error_message(&ChatError::Status(503)).contains("indisponível"));
        assert!(ERR_NO_KEY.contains("Configurações"));
        assert!(ERR_NO_KEY.contains("Letras"));
    }

    // --- HTTP tests against a local stand-in server (no real API, no real key) -----------------

    struct Reply {
        status: u16,
        body: String,
        delay: Option<Duration>,
    }

    fn ok_reply(content: &str) -> Reply {
        Reply {
            status: 200,
            body: json!({
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": content},
                    "finish_reason": "stop"
                }]
            })
            .to_string(),
            delay: None,
        }
    }

    async fn read_request(sock: &mut tokio::net::TcpStream) -> String {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        let mut header_end = None;
        let mut chunk = [0u8; 4096];
        while header_end.is_none() {
            let n = sock.read(&mut chunk).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
            }
        }
        let header_end = header_end.unwrap_or(buf.len());
        let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let length = head
            .lines()
            .find_map(|l| {
                let lower = l.to_ascii_lowercase();
                lower
                    .strip_prefix("content-length:")
                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
            })
            .unwrap_or(0);
        while buf.len() < header_end + length {
            let n = sock.read(&mut chunk).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        String::from_utf8_lossy(&buf).to_string()
    }

    async fn stand_in(replies: Vec<Reply>) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let mut seen = Vec::new();
            for reply in replies {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                seen.push(read_request(&mut sock).await);
                if let Some(delay) = reply.delay {
                    tokio::time::sleep(delay).await;
                }
                let response = format!(
                    "HTTP/1.1 {} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    reply.status,
                    reply.body.len(),
                    reply.body
                );
                let _ = sock.write_all(response.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
            seen
        });
        (format!("http://{addr}/chat/completions"), task)
    }

    fn test_request() -> TranslateRequest {
        request(vec![
            line("Hello", None, None),
            line("", None, None),
            line("World", Some("v1"), None),
        ])
    }

    #[tokio::test]
    async fn http_success_sends_official_payload_and_parses_reply() {
        let (url, task) = stand_in(vec![ok_reply(
            r#"{"translations":[{"i":0,"text":"Olá"},{"i":2,"text":"Mundo"}]}"#,
        )])
        .await;
        let items =
            translate_with(&url, "sk-test-not-real", &test_request(), Duration::from_secs(5))
                .await
                .unwrap();
        assert_eq!(
            items,
            vec![
                TranslationItem { i: 0, text: "Olá".into() },
                TranslationItem { i: 2, text: "Mundo".into() }
            ]
        );
        let seen = task.await.unwrap();
        assert_eq!(seen.len(), 1);
        let req = &seen[0];
        let head = req.split("\r\n\r\n").next().unwrap().to_ascii_lowercase();
        assert!(head.starts_with("post /chat/completions "), "{head}");
        assert!(head.contains("authorization: bearer sk-test-not-real"), "{head}");
        let body: Value = serde_json::from_str(req.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(body["model"], "deepseek-flash");
        assert_eq!(body["temperature"], 0.2);
        assert_eq!(body["stream"], false);
        assert_eq!(body["thinking"]["type"], "disabled");
        assert_eq!(body["response_format"]["type"], "json_object");
        assert!(body["max_tokens"].as_u64().unwrap() > 0);
        let system = body["messages"][0]["content"].as_str().unwrap();
        assert!(system.to_lowercase().contains("json"));
        assert!(system.contains("português brasileiro"));
        let user = body["messages"][1]["content"].as_str().unwrap();
        assert!(user.contains(r#""i":0"#));
        assert!(user.contains(r#""i":2"#));
        assert!(user.contains(r#""agent":"v1""#));
        assert!(user.contains("Título: Song"));
    }

    #[tokio::test]
    async fn http_auth_error_is_friendly_and_never_retried() {
        let body = r#"{"error":{"message":"Authentication Fails, Your api key is invalid","type":"authentication_error"}}"#;
        let (url, task) =
            stand_in(vec![Reply { status: 401, body: body.into(), delay: None }]).await;
        let err = translate_with(&url, "sk-test-not-real", &test_request(), Duration::from_secs(5))
            .await
            .unwrap_err();
        assert!(err.contains("recusada"), "{err}");
        assert!(!err.contains("sk-test-not-real"));
        assert!(!err.contains("Authentication Fails"), "raw body must not leak");
        assert_eq!(task.await.unwrap().len(), 1, "401 must not be retried");
    }

    #[tokio::test]
    async fn http_quota_and_invalid_request_are_not_retried() {
        for (status, expected) in [(402, "Saldo"), (429, "Limite"), (400, "recusou")] {
            let (url, task) = stand_in(vec![Reply {
                status,
                body: r#"{"error":{"message":"raw provider body"}}"#.into(),
                delay: None,
            }])
            .await;
            let err =
                translate_with(&url, "sk-test-not-real", &test_request(), Duration::from_secs(5))
                    .await
                    .unwrap_err();
            assert!(err.contains(expected), "{status}: {err}");
            assert!(!err.contains("raw provider body"));
            assert_eq!(task.await.unwrap().len(), 1, "{status} must not be retried");
        }
    }

    #[tokio::test]
    async fn http_timeout_and_network_failure_are_friendly() {
        let (url, _task) = stand_in(vec![Reply {
            status: 200,
            body: "{}".into(),
            delay: Some(Duration::from_millis(600)),
        }])
        .await;
        let err =
            translate_with(&url, "sk-test-not-real", &test_request(), Duration::from_millis(80))
                .await
                .unwrap_err();
        assert!(err.contains("Tempo esgotado"), "{err}");

        // Bind then drop a listener so the port refuses connections. The generous timeout only
        // keeps this test from hanging: Windows can take over two seconds to report a refused
        // loopback connection, and the assertion below still requires the friendly network error
        // (not a timeout).
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let url = format!("http://{addr}/chat/completions");
        let err =
            translate_with(&url, "sk-test-not-real", &test_request(), Duration::from_secs(10))
                .await
                .unwrap_err();
        assert!(err.contains("conectar"), "{err}");
        assert!(!err.contains("sk-test-not-real"));
    }

    #[tokio::test]
    async fn misaligned_reply_gets_exactly_one_corrective_retry() {
        let good = r#"{"translations":[{"i":0,"text":"Olá"},{"i":2,"text":"Mundo"}]}"#;
        // Missing index 2 on the first answer, valid on the second.
        let (url, task) =
            stand_in(vec![ok_reply(r#"{"translations":[{"i":0,"text":"Olá"}]}"#), ok_reply(good)])
                .await;
        let items =
            translate_with(&url, "sk-test-not-real", &test_request(), Duration::from_secs(5))
                .await
                .unwrap();
        assert_eq!(items.len(), 2);
        let seen = task.await.unwrap();
        assert_eq!(seen.len(), 2);
        let second: Value =
            serde_json::from_str(seen[1].split("\r\n\r\n").nth(1).unwrap()).unwrap();
        let messages = second["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 4, "system, user, bad assistant reply, correction request");
        let correction = messages[3]["content"].as_str().unwrap();
        assert!(correction.contains("Corrija"), "{correction}");

        // Two bad answers in a row fail with the friendly invalid-response message; never a third call.
        let (url, task) = stand_in(vec![
            ok_reply(r#"{"translations":[{"i":0,"text":"Olá"},{"i":1,"text":"Extra"}]}"#),
            ok_reply("not json at all"),
        ])
        .await;
        let err = translate_with(&url, "sk-test-not-real", &test_request(), Duration::from_secs(5))
            .await
            .unwrap_err();
        assert_eq!(err, ERR_INVALID_RESPONSE);
        let seen = task.await.unwrap();
        assert_eq!(seen.len(), 2, "no more than one retry");
    }

    #[test]
    fn source_fallback_uses_provider_translations_only() {
        let lines = vec![
            line("", None, None),
            line("Hello", None, Some(" Olá ")),
            line("World", None, None),
            line("Again", None, Some("")),
            line("More", None, Some("Mais")),
        ];
        let items = source_translations(&lines);
        assert_eq!(
            items,
            vec![
                TranslationItem { i: 1, text: "Olá".into() },
                TranslationItem { i: 4, text: "Mais".into() }
            ]
        );
        // Source fallback never invents lines when the provider has no translations.
        assert!(source_translations(&[line("Hello", None, None)]).is_empty());
    }

    #[test]
    fn active_display_is_in_memory_scoped_and_hidden_on_reset() {
        // One test owns the global ACTIVE state; it starts and ends empty.
        let lines =
            vec![line("Hello", None, None), line("", None, None), line("World", None, None)];
        let fp = lyrics_fingerprint(&lines);
        let display = TranslationDisplay {
            video_id: "v-active".into(),
            fingerprint: fp.clone(),
            origin: "ai".into(),
            translations: vec![TranslationItem { i: 0, text: "Olá".into() }],
        };
        // Without an AppHandle the emit cannot run; exercise the storage helpers directly.
        store_active(Some(ActiveTranslation { display: display.clone(), visible: true }));
        assert_eq!(active_for("v-active", &lines), Some(display.clone()));
        assert_eq!(active_for("other", &lines), None, "other song");
        let mut changed = lines.clone();
        changed[0].text = "Hello!".into();
        assert_eq!(active_for("v-active", &changed), None, "changed lyrics fingerprint");
        store_active(Some(ActiveTranslation { display: display.clone(), visible: false }));
        assert_eq!(active_for("v-active", &lines), None, "hidden");
        store_active(None);
        assert_eq!(active_for("v-active", &lines), None);
        // Empty/blank-only lyrics never reach the model.
        assert_eq!(prompt_lines(&[line("", None, None), line("   ", None, None)]).len(), 0);
    }
}
