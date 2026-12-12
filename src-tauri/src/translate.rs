//! Subtitle translation. Other engines (DeepL, local models) can implement `Translator`.
//!
//! - `GoogleTranslate`: official Cloud Translation v2, needs an API key.
//! - `GoogleTranslateFree`: the keyless `translate.googleapis.com` endpoint used by
//!   browser extensions. Unofficial and rate-limited; fine for personal use only.
//! - `Gemini`: Google Gemini via the Generative Language API, needs an API key. Subtitles are
//!   split into evenly sized chunks by total length; rate limits and server errors are retried.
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
/// Upper bound for the text of one request, and for the cues in it.
const GEMINI_CHUNK_CHARS: usize = 8_000;
const GEMINI_MAX_CUES: usize = 250;
const GEMINI_ATTEMPTS: u32 = 3;

impl Gemini {
    pub fn new(api_key: String) -> Self {
        Self { client: Client::new(), api_key }
    }

    /// One request; the model must return a JSON array with one string per input line.
    async fn translate_chunk(&self, chunk: &[String], target: &str) -> Result<Vec<String>> {
        let prompt = format!(
            "Translate these movie subtitle lines into the language with ISO 639-1 code \"{target}\". \
             The input is a JSON array of {} strings. Return a JSON array of exactly {} strings: \
             the translation of each line, in the same order. Keep the meaning and tone natural for \
             spoken dialogue, keep line breaks (\\n) and formatting, never merge or split lines, \
             and do not add comments.\n\n{}",
            chunk.len(),
            chunk.len(),
            serde_json::to_string(chunk)?
        );
        let url = format!("https://generativelanguage.googleapis.com/v1beta/models/{GEMINI_MODEL}:generateContent");
        let mut last_err = msg("Gemini failed");
        for attempt in 0..GEMINI_ATTEMPTS {
            if attempt > 0 {
                tokio::time::sleep(std::time::Duration::from_secs(2u64 << attempt)).await;
            }
            let resp = self
                .client
                .post(&url)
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
            let status = resp.status();
            if !status.is_success() {
                let body = resp.text().await.unwrap_or_default();
                last_err = msg(format!("Gemini failed ({status}): {}", body.chars().take(300).collect::<String>()));
                // Only rate limits and server errors are worth retrying.
                if status.as_u16() == 429 || status.is_server_error() {
                    continue;
                }
                return Err(last_err);
            }
            let body: serde_json::Value = resp.json().await?;
            let text = body["candidates"][0]["content"]["parts"][0]["text"].as_str().unwrap_or_default();
            match serde_json::from_str::<Vec<String>>(text) {
                Ok(lines) if lines.len() == chunk.len() => return Ok(lines),
                Ok(lines) => {
                    last_err = msg(format!("Gemini returned {} lines instead of {}", lines.len(), chunk.len()))
                }
                Err(_) => last_err = msg("Gemini returned an unexpected response"),
            }
        }
        Err(last_err)
    }
}

#[async_trait]
impl Translator for Gemini {
    async fn translate(&self, texts: &[String], target: &str) -> Result<Vec<String>> {
        let mut out = Vec::with_capacity(texts.len());
        for chunk in balanced_chunks(texts, GEMINI_CHUNK_CHARS, GEMINI_MAX_CUES) {
            out.extend(self.translate_chunk(chunk, target).await?);
        }
        Ok(out)
    }
}

/// Splits `texts` into the fewest chunks that respect both limits, then evens them out:
/// the chunk count comes from the total length, so a short file is a single request.
fn balanced_chunks(texts: &[String], max_chars: usize, max_cues: usize) -> Vec<&[String]> {
    let total: usize = texts.iter().map(|t| t.len()).sum();
    let count = total.div_ceil(max_chars).max(texts.len().div_ceil(max_cues)).max(1);
    // Slightly under the even share so rounding never pushes us past `count` chunks by much.
    let per_chunk_chars = total.div_ceil(count).max(1);
    let per_chunk_cues = texts.len().div_ceil(count).max(1);
    batches_with(texts, per_chunk_cues, per_chunk_chars)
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

    #[test]
    fn chunk_count_follows_text_length() {
        let short: Vec<String> = (0..10).map(|_| "x".repeat(100)).collect();
        assert_eq!(balanced_chunks(&short, 8_000, 250).len(), 1);

        // 40k chars -> 5 chunks of ~8k.
        let long: Vec<String> = (0..400).map(|_| "x".repeat(100)).collect();
        let chunks = balanced_chunks(&long, 8_000, 250);
        assert!(chunks.len() >= 5 && chunks.len() <= 6, "{}", chunks.len());
        assert_eq!(chunks.iter().map(|c| c.len()).sum::<usize>(), 400);
        assert!(chunks.iter().all(|c| c.iter().map(|t| t.len()).sum::<usize>() <= 8_000));

        // Many tiny cues are bounded by the cue limit.
        let tiny: Vec<String> = (0..600).map(|_| "x".into()).collect();
        assert_eq!(balanced_chunks(&tiny, 8_000, 250).len(), 3);
        assert!(balanced_chunks(&[], 8_000, 250).is_empty());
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
