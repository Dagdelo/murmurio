//! One whisper.cpp model, decoding one clip at a time.
use std::ffi::{CStr, c_char, c_void};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};

use whisper_rs::whisper_rs_sys::{ggml_log_level, ggml_log_level_GGML_LOG_LEVEL_DEBUG as DEBUG};
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState};

use crate::capture::Res;
use crate::words::{self, Token, Word};

/// whisper.cpp falls back to the CPU without an error, and its log is the only place that says so.
static CUDA_STARTED: AtomicBool = AtomicBool::new(false);

/// The shortest clip whisper.cpp 1.8.3 decodes (11 mel frames, 112.5 ms). It returns no text and no error below this,
/// and reads out of bounds under 201 samples.
const MIN_SAMPLES: usize = 1800;

/// Called from C, so it must never panic.
unsafe extern "C" fn on_log(level: ggml_log_level, text: *const c_char, _: *mut c_void) {
    // Debug lines can hold transcript text, which must not reach a log.
    if text.is_null() || level == DEBUG {
        return;
    }
    let line = unsafe { CStr::from_ptr(text) };
    let bytes = line.to_bytes();
    if bytes.starts_with(b"whisper_backend_init_gpu: using CUDA") {
        CUDA_STARTED.store(true, Ordering::Relaxed);
    } else if bytes.starts_with(b"whisper_backend_init_gpu: failed to initialize") {
        CUDA_STARTED.store(false, Ordering::Relaxed);
    }
    let _ = std::io::stderr().write_all(bytes);
}

pub struct Decoder {
    ctx: WhisperContext,
    state: WhisperState,
}

impl Decoder {
    /// With `gpu`, fails unless CUDA really started.
    pub fn load(model: &str, gpu: bool) -> Res<Self> {
        unsafe { whisper_rs::set_log_callback(Some(on_log), std::ptr::null_mut()) };
        let mut params = WhisperContextParameters::default();
        params.use_gpu(gpu).flash_attn(true);
        let ctx = WhisperContext::new_with_params(model, params)?;
        // The state starts the backend that does the decoding.
        CUDA_STARTED.store(false, Ordering::Relaxed);
        let state = ctx.create_state()?;
        if gpu && !CUDA_STARTED.load(Ordering::Relaxed) {
            return Err("CUDA didn't start; use --cpu to decode on the CPU".into());
        }
        Ok(Self { ctx, state })
    }

    /// `audio` is 16 kHz mono. `lang` is a whisper code such as "pt", or None to detect it.
    pub fn decode(&mut self, audio: &[f32], lang: Option<&str>) -> Res<Vec<Word>> {
        if audio.len() < MIN_SAMPLES {
            return Err(format!("audio has {} samples, whisper needs {MIN_SAMPLES}", audio.len()).into());
        }
        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        params.set_language(lang);
        params.set_token_timestamps(true);
        params.set_no_context(true);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);
        params.set_print_special(false);
        self.state.full(params, audio)?;

        let first_special = self.ctx.token_eot();
        let segments: Vec<_> = (0..self.state.full_n_segments()).filter_map(|s| self.state.get_segment(s)).collect();
        // Joined across segments, because a word can continue in the next one.
        let mut tokens = Vec::new();
        for segment in &segments {
            for i in 0..segment.n_tokens() {
                let Some(token) = segment.get_token(i) else { continue };
                if token.token_id() < first_special {
                    let d = token.token_data();
                    tokens.push(Token { bytes: token.to_bytes()?, p: d.p, start: d.t0, end: d.t1 });
                }
            }
        }
        Ok(words::join(tokens))
    }
}
