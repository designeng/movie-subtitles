//! Subtitle translation. Other engines (DeepL, local models) can implement `Translator`.
//!
//! - `GoogleTranslate`: official Cloud Translation v2, needs an API key.
//! - `GoogleTranslateFree`: the keyless `translate.googleapis.com` endpoint used by
//!   browser extensions. Unofficial and rate-limited; fine for personal use only.
//! - `Gemini`: Google Gemini via the Generative Language API, needs an API key.
//! - `MyMemory`: keyless api.mymemory.translated.net, small daily quota; used as a
//!   fallback when the free Google endpoint is blocked (see `WithFallback`).

use async_trait::async_trait;
use reqwest::Client;
use serde::Deserialize;
use serde_json::json;

use crate::error::{msg, Result};

#[async_trait]
pub trait Translator: Send + Sync {
    /// Translates each text into `target` (ISO 639-1), preserving order.
    async fn translate(&self, texts: &[String], target: &str) -> Result<Vec<String>>;
}

pub struct GoogleTranslate {
    client: Client,
    api_key: String,
}

/// API limits: 128 segments per request; keep the payload well under 30k chars.
const MAX_SEGMENTS: usize = 128;
const MAX_CHARS: usize = 20_000;

impl GoogleTranslate {
    pub fn new(api_key: String) -> Self {
        Self { client: Client::new(), api_key }
    }

    async fn translate_batch(&self, batch: &[String], target: &str) -> Result<Vec<String>> {
        let resp = self
            .client
            .post("https://translation.googleapis.com/language/translate/v2")
            .query(&[("key", &self.api_key)])
            .json(&json!({ "q": batch, "target": target, "format": "text" }))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(msg(format!(
                "Google Translate failed ({}): {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            )));
        }
        let body: Response = resp.json().await?;
        let out: Vec<String> = body.data.translations.into_iter().map(|t| t.translated_text).collect();
        if out.len() != batch.len() {
            return Err(msg("Google Translate returned an unexpected number of lines"));
        }
        Ok(out)
    }
}

#[async_trait]
impl Translator for GoogleTranslate {
    async fn translate(&self, texts: &[String], target: &str) -> Result<Vec<String>> {
        let mut out = Vec::with_capacity(texts.len());
        for batch in batches(texts) {
            out.extend(self.translate_batch(batch, target).await?);
        }
        Ok(out)
    }
}

pub struct GoogleTranslateFree {
    client: Client,
}

/// Text goes in the query string, so keep URLs short; the endpoint also
/// throttles large or rapid requests.
const FREE_MAX_CHARS: usize = 1_500;
const FREE_DELAY: std::time::Duration = std::time::Duration::from_millis(250);

impl GoogleTranslateFree {
    pub fn new() -> Self {
        // Requires the platform TLS stack (reqwest `native-tls`): Google answers
        // rustls connections to this endpoint with a 429 bot check.
        let client = Client::builder()
            .user_agent(concat!("MovieSubtitles/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_default();
        Self { client }
    }

    /// Translates newline-separated text, returning the translated text.
    async fn translate_text(&self, text: &str, target: &str) -> Result<String> {
        let resp = self
            .client
            .get("https://translate.googleapis.com/translate_a/single")
            .query(&[("client", "gtx"), ("sl", "auto"), ("tl", target), ("dt", "t"), ("q", text)])
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(msg(format!(
                "Free Google Translate failed ({status}). It may be rate-limited; try again later \
                 or add an API key in Settings.\n{}",
                body.chars().take(300).collect::<String>()
            )));
        }
        // Response: [[["translated", "original", ...], ...], ...]
        let body: serde_json::Value = resp.json().await?;
        let segments = body[0].as_array().ok_or_else(|| msg("Unexpected Google Translate response"))?;
        Ok(segments.iter().filter_map(|seg| seg[0].as_str()).collect())
    }
}

#[async_trait]
impl Translator for GoogleTranslateFree {
    async fn translate(&self, texts: &[String], target: &str) -> Result<Vec<String>> {
        // One cue per line: inner line breaks become spaces.
        let lines: Vec<String> = texts.iter().map(|t| t.replace('\n', " ")).collect();
        let mut out = Vec::with_capacity(lines.len());
        for (i, batch) in batches_with(&lines, MAX_SEGMENTS, FREE_MAX_CHARS).into_iter().enumerate() {
            if i > 0 {
                tokio::time::sleep(FREE_DELAY).await;
            }
            let translated = self.translate_text(&batch.join("\n"), target).await?;
            let parts: Vec<String> = translated.split('\n').map(|l| l.trim().to_string()).collect();
            if parts.len() == batch.len() {
                out.extend(parts);
            } else {
                // Line structure got lost; fall back to one request per cue.
                for line in batch {
                    tokio::time::sleep(FREE_DELAY).await;
                    out.push(self.translate_text(line, target).await?.trim().to_string());
                }
            }
        }
        Ok(out)
    }
}

pub struct Gemini {
    client: Client,
    api_key: String,
}

const GEMINI_MODEL: &str = "gemini-2.5-flash";
const GEMINI_MAX_SEGMENTS: usize = 80;
const GEMINI_MAX_CHARS: usize = 6_000;

impl Gemini {
    pub fn new(api_key: String) -> Self {
        Self { client: Client::new(), api_key }
    }

    async fn translate_batch(&self, batch: &[String], target: &str) -> Result<Vec<String>> {
        let prompt = format!(
            "Translate these movie subtitle lines into the language with ISO 639-1 code \"{target}\". \
             Keep the meaning, tone and speaker style natural for spoken dialogue. Do not merge or split lines. \
             Return a JSON array of exactly {} strings, in the same order as the input array.\n\n{}",
            batch.len(),
            serde_json::to_string(batch)?
        );
        let url = format!("https://generativelanguage.googleapis.com/v1beta/models/{GEMINI_MODEL}:generateContent");
        let resp = self
            .client
            .post(url)
            .header("x-goog-api-key", &self.api_key)
            .json(&json!({
                "contents": [{ "parts": [{ "text": prompt }] }],
                "generationConfig": {
                    "temperature": 0.2,
                    "responseMimeType": "application/json",
                    "responseSchema": { "type": "ARRAY", "items": { "type": "STRING" } },
                    "thinkingConfig": { "thinkingBudget": 0 }
                }
            }))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(msg(format!(
                "Gemini failed ({}): {}",
                resp.status(),
                resp.text().await.unwrap_or_default().chars().take(300).collect::<String>()
            )));
        }
        let body: serde_json::Value = resp.json().await?;
        let text = body["candidates"][0]["content"]["parts"][0]["text"]
            .as_str()
            .ok_or_else(|| msg("Gemini returned an empty response"))?;
        let out: Vec<String> = serde_json::from_str(text).map_err(|_| msg("Gemini returned malformed JSON"))?;
        if out.len() != batch.len() {
            return Err(msg("Gemini returned an unexpected number of lines"));
        }
        Ok(out)
    }
}

#[async_trait]
impl Translator for Gemini {
    async fn translate(&self, texts: &[String], target: &str) -> Result<Vec<String>> {
        let mut out = Vec::with_capacity(texts.len());
        for batch in batches_with(texts, GEMINI_MAX_SEGMENTS, GEMINI_MAX_CHARS) {
            // One retry: the model occasionally drops or merges a line.
            let lines = match self.translate_batch(batch, target).await {
                Ok(lines) => lines,
                Err(_) => self.translate_batch(batch, target).await?,
            };
            out.extend(lines);
        }
        Ok(out)
    }
}

pub struct MyMemory {
    client: Client,
    /// Optional; MyMemory raises the daily quota for requests that include one.
    email: String,
}

/// The API rejects `q` longer than 500 bytes.
const MYMEMORY_MAX_BYTES: usize = 500;
const MYMEMORY_DELAY: std::time::Duration = std::time::Duration::from_millis(150);

impl MyMemory {
    pub fn new(email: String) -> Self {
        let client = Client::builder()
            .user_agent(concat!("MovieSubtitles/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_default();
        Self { client, email }
    }

    async fn translate_text(&self, text: &str, target: &str) -> Result<String> {
        let langpair = format!("Autodetect|{target}");
        let mut request = self
            .client
            .get("https://api.mymemory.translated.net/get")
            .query(&[("q", text), ("langpair", langpair.as_str())]);
        if !self.email.is_empty() {
            request = request.query(&[("de", self.email.as_str())]);
        }
        let resp = request.send().await?;
        let status = resp.status();
        let body: serde_json::Value = resp.json().await.map_err(|_| msg(format!("MyMemory failed ({status})")))?;
        // `responseStatus` is a number on success but may be a string on errors.
        let code = match &body["responseStatus"] {
            serde_json::Value::Number(n) => n.as_u64().unwrap_or(0),
            serde_json::Value::String(s) => s.parse().unwrap_or(0),
            _ => 0,
        };
        let translated = body["responseData"]["translatedText"].as_str().unwrap_or_default();
        if !status.is_success() || code != 200 || translated.is_empty() {
            let details = body["responseDetails"].as_str().unwrap_or(translated);
            return Err(msg(format!("MyMemory failed ({status}, {code}): {details}")));
        }
        Ok(translated.to_string())
    }
}

#[async_trait]
impl Translator for MyMemory {
    async fn translate(&self, texts: &[String], target: &str) -> Result<Vec<String>> {
        let mut out = Vec::with_capacity(texts.len());
        for (i, text) in texts.iter().enumerate() {
            let line = text.replace('\n', " ");
            if line.trim().is_empty() || line.len() > MYMEMORY_MAX_BYTES {
                // Nothing to translate, or too long for the API: keep as is.
                out.push(line);
                continue;
            }
            if i > 0 {
                tokio::time::sleep(MYMEMORY_DELAY).await;
            }
            out.push(self.translate_text(&line, target).await?.trim().to_string());
        }
        Ok(out)
    }
}

/// Tries `primary`; if it fails (e.g. blocked or rate-limited), retries with `fallback`.
pub struct WithFallback {
    pub primary: Box<dyn Translator>,
    pub fallback: Box<dyn Translator>,
}

#[async_trait]
impl Translator for WithFallback {
    async fn translate(&self, texts: &[String], target: &str) -> Result<Vec<String>> {
        match self.primary.translate(texts, target).await {
            Ok(lines) => Ok(lines),
            Err(primary_err) => self.fallback.translate(texts, target).await.map_err(|fallback_err| {
                msg(format!("{primary_err}\n\nFallback translator also failed: {fallback_err}"))
            }),
        }
    }
}

fn batches(texts: &[String]) -> Vec<&[String]> {
    batches_with(texts, MAX_SEGMENTS, MAX_CHARS)
}

fn batches_with(texts: &[String], max_segments: usize, max_chars: usize) -> Vec<&[String]> {
    let mut result = Vec::new();
    let (mut start, mut chars) = (0, 0);
    for (i, text) in texts.iter().enumerate() {
        if i > start && (i - start == max_segments || chars + text.len() > max_chars) {
            result.push(&texts[start..i]);
            (start, chars) = (i, 0);
        }
        chars += text.len();
    }
    if start < texts.len() {
        result.push(&texts[start..]);
    }
    result
}

#[derive(Deserialize)]
struct Response {
    data: Data,
}

#[derive(Deserialize)]
struct Data {
    translations: Vec<Translation>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Translation {
    translated_text: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_by_count_and_size() {
        let texts: Vec<String> = (0..300).map(|_| "x".repeat(10)).collect();
        let sizes: Vec<usize> = batches(&texts).iter().map(|b| b.len()).collect();
        assert_eq!(sizes, [128, 128, 44]);

        let big: Vec<String> = (0..5).map(|_| "x".repeat(8_000)).collect();
        let sizes: Vec<usize> = batches(&big).iter().map(|b| b.len()).collect();
        assert_eq!(sizes, [2, 2, 1]);
        assert!(batches(&[]).is_empty());
    }

    /// Hits the real endpoint: `cargo test -- --ignored free_translate`.
    #[tokio::test]
    #[ignore]
    async fn free_translate_keeps_line_alignment() {
        let texts: Vec<String> = ["Where are you going?", "I don't know.\nMaybe home.", "Wait!", "OK."]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let out = GoogleTranslateFree::new().translate(&texts, "ru").await.unwrap();
        println!("{out:?}");
        assert_eq!(out.len(), texts.len());
        assert!(out.iter().all(|l| !l.is_empty()));
    }
}
