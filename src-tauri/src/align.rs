//! Aligns subtitles to a video's audio: speech is detected with the WebRTC voice
//! activity detector, then `alass` finds the shifts (also piecewise ones, e.g. after
//! cut commercials) that make the subtitle timing match the speech best.
//!
//! The detector only tells speech from non-speech, so the subtitle language does not
//! matter. `alass-core` is GPL-3.0, which is why the app is GPL-3.0 too.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

use alass_core::{NoProgressHandler, TimeDelta, TimePoint, TimeSpan};

use crate::error::{msg, Result};
use crate::subtitles::format::Cue;

const SAMPLE_RATE: usize = 16_000;
/// The detector accepts 10, 20 or 30 ms frames.
const FRAME_MS: i64 = 30;
const FRAME_BYTES: usize = SAMPLE_RATE * FRAME_MS as usize / 1000 * 2;
/// Speech separated by a pause shorter than this is one span: subtitles stay on screen through breaths.
const MAX_GAP_MS: i64 = 300;
/// Shorter bursts are clicks and noise, not speech.
const MIN_SPEECH_MS: i64 = 90;
/// How expensive a change of the shift is (alass recommends 4..20); higher means fewer splits.
const SPLIT_PENALTY: f64 = 7.0;

/// Spans of speech in the video's first audio track. Blocking: call from a worker thread.
pub fn speech_spans(ffmpeg: &Path, video: &Path) -> Result<Vec<TimeSpan>> {
    let mut child = Command::new(ffmpeg)
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(video)
        .args(["-vn", "-map", "0:a:0", "-ac", "1", "-ar", "16000", "-f", "s16le", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stderr = child.stderr.take().expect("piped");
    // Drained on its own thread so a chatty ffmpeg can't block on a full pipe.
    let log = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });

    let mut vad = webrtc_vad::Vad::new_with_rate_and_mode(
        webrtc_vad::SampleRate::Rate16kHz,
        webrtc_vad::VadMode::Aggressive,
    );
    let mut stdout = std::io::BufReader::with_capacity(1 << 20, child.stdout.take().expect("piped"));
    let mut bytes = [0u8; FRAME_BYTES];
    let mut samples = [0i16; FRAME_BYTES / 2];
    let mut flags = Vec::new();
    while stdout.read_exact(&mut bytes).is_ok() {
        for (i, s) in samples.iter_mut().enumerate() {
            *s = i16::from_le_bytes([bytes[2 * i], bytes[2 * i + 1]]);
        }
        flags.push(vad.is_voice_segment(&samples).unwrap_or(false));
    }

    let status = child.wait()?;
    let log = log.join().unwrap_or_default();
    if !status.success() {
        let tail: Vec<_> = log.lines().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
        return Err(msg(format!("ffmpeg could not read the audio: {}", tail.join("\n"))));
    }
    let spans = spans_from_flags(&flags);
    if spans.is_empty() {
        return Err(msg("No speech found in the video's audio"));
    }
    Ok(spans)
}

/// Turns per-frame speech flags into smoothed millisecond spans.
fn spans_from_flags(flags: &[bool]) -> Vec<TimeSpan> {
    let mut runs: Vec<(i64, i64)> = Vec::new();
    let mut start = None;
    for (i, &voiced) in flags.iter().chain(std::iter::once(&false)).enumerate() {
        let t = i as i64 * FRAME_MS;
        match (voiced, start) {
            (true, None) => start = Some(t),
            (false, Some(s)) => {
                match runs.last_mut() {
                    Some(last) if s - last.1 < MAX_GAP_MS => last.1 = t,
                    _ => runs.push((s, t)),
                }
                start = None;
            }
            _ => {}
        }
    }
    runs.into_iter()
        .filter(|(s, e)| e - s >= MIN_SPEECH_MS)
        .map(|(s, e)| TimeSpan::new(TimePoint::from(s), TimePoint::from(e)))
        .collect()
}

/// Returns `cues` shifted to best match the `speech` spans.
pub fn align_cues(speech: &[TimeSpan], cues: &[Cue]) -> Vec<Cue> {
    let spans: Vec<TimeSpan> = cues
        .iter()
        .map(|c| {
            let end = c.end_ms.max(c.start_ms + 1);
            TimeSpan::new(TimePoint::from(c.start_ms), TimePoint::from(end))
        })
        .collect();
    let (deltas, _score) = alass_core::align(
        speech,
        &spans,
        SPLIT_PENALTY,
        Some(1.0),
        alass_core::standard_scoring,
        NoProgressHandler,
    );
    cues.iter()
        .zip(deltas)
        .map(|(c, d): (&Cue, TimeDelta)| {
            let d = d.as_i64();
            Cue { start_ms: (c.start_ms + d).max(0), end_ms: (c.end_ms + d).max(0), text: c.text.clone() }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(s: i64, e: i64) -> TimeSpan {
        TimeSpan::new(TimePoint::from(s), TimePoint::from(e))
    }

    fn cue(s: i64, e: i64) -> Cue {
        Cue { start_ms: s, end_ms: e, text: format!("{s}") }
    }

    #[test]
    fn merges_short_pauses_and_drops_clicks() {
        // 30 ms frames: speech 0..120, 150 ms pause, speech again, an isolated click, long silence.
        let mut flags = vec![true; 4];
        flags.extend([false; 5]);
        flags.extend([true; 4]);
        flags.extend([false; 20]);
        flags.push(true);
        flags.extend([false; 3]);
        let spans = spans_from_flags(&flags);
        assert_eq!(spans, vec![span(0, 390)]);
    }

    #[test]
    fn finds_a_constant_shift() {
        let speech: Vec<_> = (0..40).map(|i| span(10_000 + i * 5_000, 10_000 + i * 5_000 + 2_000 + (i % 3) * 700)).collect();
        // Same lines, 3.2 s too early.
        let cues: Vec<_> = speech.iter().map(|s| cue(s.start().as_i64() - 3_200, s.end().as_i64() - 3_200)).collect();
        let fixed = align_cues(&speech, &cues);
        for (f, s) in fixed.iter().zip(&speech) {
            assert!((f.start_ms - s.start().as_i64()).abs() <= 50, "{} vs {}", f.start_ms, s.start().as_i64());
        }
    }

    #[test]
    fn finds_a_piecewise_shift() {
        let speech: Vec<_> = (0..60).map(|i| span(10_000 + i * 5_000, 10_000 + i * 5_000 + 2_000 + (i % 4) * 500)).collect();
        // First half 2 s early, second half 6 s late (content was cut in between).
        let cues: Vec<_> = speech
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let d = if i < 30 { -2_000 } else { 6_000 };
                cue(s.start().as_i64() + d, s.end().as_i64() + d)
            })
            .collect();
        let fixed = align_cues(&speech, &cues);
        let errs: Vec<i64> = fixed.iter().zip(&speech).map(|(f, s)| f.start_ms - s.start().as_i64()).collect();
        assert!(errs.iter().all(|e| e.abs() <= 50), "errors: {errs:?}");
    }
}
