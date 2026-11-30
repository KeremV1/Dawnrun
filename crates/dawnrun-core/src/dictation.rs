//! Offline voice dictation (Linux): microphone capture with cpal, speech-to-text with Whisper
//! (whisper.cpp through `whisper-rs`) and the one-time model download. Windows and macOS use the
//! system's own dictation instead, so this module is compiled on Linux only.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::i18n::{t, tf};

/// Whisper input rate.
pub const WHISPER_RATE: u32 = 16_000;
/// A recording stops growing after this many seconds.
pub const MAX_SECONDS: u32 = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelSize {
    Base,
    Small,
}

impl ModelSize {
    /// "base" | "small" (the settings value); anything else is `None`.
    pub fn parse(s: &str) -> Option<ModelSize> {
        match s {
            "base" => Some(ModelSize::Base),
            "small" => Some(ModelSize::Small),
            _ => None,
        }
    }
    pub fn file_name(self) -> &'static str {
        match self {
            ModelSize::Base => "ggml-base.bin",
            ModelSize::Small => "ggml-small.bin",
        }
    }
    /// Approximate download size for the UI.
    pub fn size_mb(self) -> u32 {
        match self {
            ModelSize::Base => 142,
            ModelSize::Small => 466,
        }
    }
    pub fn url(self) -> String {
        format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{}", self.file_name())
    }
    /// A file smaller than this is a broken download.
    fn min_bytes(self) -> u64 {
        u64::from(self.size_mb()) * 1_000_000 / 2
    }
}

/// `$XDG_DATA_HOME/dawnrun/whisper`, else `~/.local/share/dawnrun/whisper`.
pub fn model_dir() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("share")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("dawnrun").join("whisper")
}

pub fn model_path(size: ModelSize) -> PathBuf {
    model_dir().join(size.file_name())
}

pub fn is_downloaded(size: ModelSize) -> bool {
    std::fs::metadata(model_path(size)).map(|m| m.is_file() && m.len() >= size.min_bytes()).unwrap_or(false)
}

/// Downloads the model to `<file>.part`, then renames it into place. `progress(done, total)`; `total` is 0
/// when the server does not say.
pub fn download(size: ModelSize, mut progress: impl FnMut(u64, u64)) -> Result<PathBuf, String> {
    let dest = model_path(size);
    let part = dest.with_extension("bin.part");
    let result = download_to(&size.url(), &part, &mut progress).and_then(|_| std::fs::rename(&part, &dest).map_err(|e| e.to_string()));
    match result {
        Ok(()) => Ok(dest),
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            Err(tf("err.dictation_download", &[("err", &e)]))
        }
    }
}

fn download_to(url: &str, part: &Path, progress: &mut dyn FnMut(u64, u64)) -> Result<(), String> {
    if let Some(dir) = part.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let resp = ureq::get(url).call().map_err(|e| e.to_string())?;
    let total = resp.body().content_length().unwrap_or(0);
    let mut reader = resp.into_body().into_reader();
    let mut file = std::fs::File::create(part).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; 256 * 1024];
    let mut done = 0u64;
    let mut last = std::time::Instant::now();
    progress(0, total);
    loop {
        let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        done += n as u64;
        if last.elapsed().as_millis() >= 100 {
            progress(done, total);
            last = std::time::Instant::now();
        }
    }
    file.flush().map_err(|e| e.to_string())?;
    if total > 0 && done != total {
        return Err(format!("{done} / {total} bytes"));
    }
    progress(done, total.max(done));
    Ok(())
}

// ---------------------------------------------------------------- recording

/// Linear-interpolation resampling to [`WHISPER_RATE`].
pub fn resample_to_16k(input: &[f32], rate: u32) -> Vec<f32> {
    if rate == 0 || input.is_empty() {
        return Vec::new();
    }
    if rate == WHISPER_RATE {
        return input.to_vec();
    }
    let ratio = f64::from(rate) / f64::from(WHISPER_RATE);
    let out_len = (input.len() as f64 / ratio).floor() as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let idx = pos.floor() as usize;
        let frac = (pos - idx as f64) as f32;
        let a = input[idx];
        let b = input.get(idx + 1).copied().unwrap_or(a);
        out.push(a + (b - a) * frac);
    }
    out
}

/// A running microphone capture. The cpal stream lives on its own thread (it is not `Send`); this handle only
/// holds a stop channel and the shared sample buffer, so it can sit in a `Mutex` in application state.
pub struct Recorder {
    stop: Sender<()>,
    thread: Option<JoinHandle<()>>,
    samples: Arc<Mutex<Vec<f32>>>,
    rate: u32,
    started: std::time::Instant,
}

impl Recorder {
    /// Opens the default input device and starts capturing.
    pub fn start() -> Result<Recorder, String> {
        let samples = Arc::new(Mutex::new(Vec::<f32>::new()));
        let (stop_tx, stop_rx) = channel::<()>();
        let (ready_tx, ready_rx) = channel::<Result<u32, String>>();
        let buf = samples.clone();
        let thread = std::thread::Builder::new()
            .name("dawnrun-mic".into())
            .spawn(move || match open_stream(buf) {
                Ok((stream, rate)) => {
                    let _ = ready_tx.send(Ok(rate));
                    // Returns on a stop message or when the Recorder is dropped.
                    let _ = stop_rx.recv();
                    drop(stream);
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            })
            .map_err(|e| tf("err.dictation_stream", &[("err", &e.to_string())]))?;
        match ready_rx.recv() {
            Ok(Ok(rate)) => Ok(Recorder { stop: stop_tx, thread: Some(thread), samples, rate, started: std::time::Instant::now() }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err(tf("err.dictation_stream", &[("err", "microphone thread ended")])),
        }
    }

    /// Seconds recorded so far.
    pub fn elapsed_secs(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    /// Stops the capture and returns the audio as 16 kHz mono.
    pub fn stop(mut self) -> Vec<f32> {
        let _ = self.stop.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let raw = std::mem::take(&mut *self.samples.lock().unwrap_or_else(|p| p.into_inner()));
        resample_to_16k(&raw, self.rate)
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}

fn open_stream(buf: Arc<Mutex<Vec<f32>>>) -> Result<(cpal::Stream, u32), String> {
    let host = cpal::default_host();
    let device = host.default_input_device().ok_or_else(|| t("err.dictation_no_device"))?;
    let fail = |e: &dyn std::fmt::Display| tf("err.dictation_stream", &[("err", &e.to_string())]);
    let supported = device.default_input_config().map_err(|e| fail(&e))?;
    let rate = supported.sample_rate();
    let channels = usize::from(supported.channels()).max(1);
    let format = supported.sample_format();
    let config = supported.config();
    let cap = (rate as usize) * (MAX_SECONDS as usize);
    let full = Arc::new(AtomicBool::new(false));
    let err_fn = |e: cpal::StreamError| eprintln!("dictation: {e}");

    // Any sample format -> f32, interleaved channels -> mono.
    macro_rules! input {
        ($ty:ty, $to:expr) => {{
            let buf = buf.clone();
            let full = full.clone();
            device.build_input_stream(
                &config,
                move |data: &[$ty], _: &cpal::InputCallbackInfo| {
                    if full.load(Ordering::Relaxed) {
                        return;
                    }
                    let to: fn($ty) -> f32 = $to;
                    let mut b = buf.lock().unwrap_or_else(|p| p.into_inner());
                    for frame in data.chunks(channels) {
                        let sum: f32 = frame.iter().map(|&s| to(s)).sum();
                        b.push(sum / frame.len() as f32);
                    }
                    if b.len() >= cap {
                        b.truncate(cap);
                        full.store(true, Ordering::Relaxed);
                    }
                },
                err_fn,
                None,
            )
        }};
    }
    let stream = match format {
        cpal::SampleFormat::F32 => input!(f32, |s| s),
        cpal::SampleFormat::I16 => input!(i16, |s| f32::from(s) / 32768.0),
        cpal::SampleFormat::U16 => input!(u16, |s| (f32::from(s) - 32768.0) / 32768.0),
        cpal::SampleFormat::I32 => input!(i32, |s| s as f32 / 2_147_483_648.0),
        cpal::SampleFormat::F64 => input!(f64, |s| s as f32),
        other => return Err(fail(&format!("unsupported sample format {other:?}"))),
    }
    .map_err(|e| fail(&e))?;
    stream.play().map_err(|e| fail(&e))?;
    Ok((stream, rate))
}

// ---------------------------------------------------------------- transcription

/// Speech to text with Whisper: greedy decoding, language auto-detected, no translation.
/// Audio shorter than a third of a second yields an empty string.
pub fn transcribe(model: &Path, samples_16k: &[f32]) -> Result<String, String> {
    use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};
    if samples_16k.len() < (WHISPER_RATE / 3) as usize {
        return Ok(String::new());
    }
    if !model.is_file() {
        return Err(t("err.dictation_missing"));
    }
    let model_str = model.to_str().ok_or_else(|| t("err.dictation_missing"))?;
    let ctx = WhisperContext::new_with_params(model_str, WhisperContextParameters::default())
        .map_err(|e| tf("err.dictation_model", &[("err", &e.to_string())]))?;
    let mut state = ctx.create_state().map_err(|e| tf("err.dictation_transcribe", &[("err", &e.to_string())]))?;
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 8);
    let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    params.set_language(Some("auto"));
    params.set_translate(false);
    params.set_n_threads(threads as i32);
    params.set_print_special(false);
    params.set_print_progress(false);
    params.set_print_realtime(false);
    params.set_print_timestamps(false);
    params.set_no_timestamps(true);
    state.full(params, samples_16k).map_err(|e| tf("err.dictation_transcribe", &[("err", &e.to_string())]))?;
    let mut parts = Vec::new();
    for seg in state.as_iter() {
        let text = seg.to_str_lossy().map_err(|e| tf("err.dictation_transcribe", &[("err", &e.to_string())]))?;
        let text = text.trim();
        if !text.is_empty() {
            parts.push(text.to_string());
        }
    }
    Ok(parts.join(" ").trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_keeps_16k_and_scales_other_rates() {
        let a: Vec<f32> = (0..160).map(|i| i as f32).collect();
        assert_eq!(resample_to_16k(&a, 16_000), a);
        let b = resample_to_16k(&vec![0.5; 48_000], 48_000);
        assert_eq!(b.len(), 16_000);
        assert!(b.iter().all(|&x| (x - 0.5).abs() < 1e-6));
        let up = resample_to_16k(&[0.0, 1.0, 0.0, 1.0], 8_000);
        assert_eq!(up.len(), 8);
        assert!((up[1] - 0.5).abs() < 1e-6);
        assert!(resample_to_16k(&[], 44_100).is_empty());
        assert!(resample_to_16k(&[1.0], 0).is_empty());
    }

    #[test]
    fn model_names_and_paths() {
        assert_eq!(ModelSize::parse("base"), Some(ModelSize::Base));
        assert_eq!(ModelSize::parse("huge"), None);
        assert_eq!(ModelSize::Small.file_name(), "ggml-small.bin");
        assert!(ModelSize::Base.url().ends_with("/resolve/main/ggml-base.bin"));
        let p = model_path(ModelSize::Base);
        assert!(p.ends_with("dawnrun/whisper/ggml-base.bin"));
    }

    #[test]
    fn short_audio_is_empty_text() {
        assert_eq!(transcribe(Path::new("/nonexistent"), &[0.0; 100]).unwrap(), "");
    }

    #[test]
    fn recorder_start_never_panics() {
        // No microphone in CI or WSL: an error is fine, a panic is not.
        if let Ok(r) = Recorder::start() {
            let _ = r.stop();
        }
    }

    /// Parses a 16-bit PCM mono WAV (as whisper.cpp's samples are) into f32.
    fn wav_samples(bytes: &[u8]) -> Vec<f32> {
        assert_eq!(&bytes[0..4], b"RIFF");
        let mut pos = 12;
        while pos + 8 <= bytes.len() {
            let id = &bytes[pos..pos + 4];
            let len = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
            if id == b"data" {
                let end = (pos + 8 + len).min(bytes.len());
                let pcm = &bytes[pos + 8..end];
                return (0..pcm.len() / 2).map(|i| f32::from(i16::from_le_bytes([pcm[2 * i], pcm[2 * i + 1]])) / 32768.0).collect();
            }
            pos += 8 + len + (len & 1);
        }
        panic!("no data chunk");
    }

    #[test]
    #[ignore = "downloads the Whisper base model and a sample (network, slow)"]
    fn transcribes_the_jfk_sample() {
        if !is_downloaded(ModelSize::Base) {
            download(ModelSize::Base, |d, t| eprintln!("download {d}/{t}")).unwrap();
        }
        let resp = ureq::get("https://github.com/ggerganov/whisper.cpp/raw/master/samples/jfk.wav").call().unwrap();
        let mut bytes = Vec::new();
        resp.into_body().into_reader().read_to_end(&mut bytes).unwrap();
        let text = transcribe(&model_path(ModelSize::Base), &wav_samples(&bytes)).unwrap();
        println!("transcript: {text}");
        assert!(text.to_lowercase().contains("country"), "got: {text}");
    }
}
