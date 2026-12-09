//! WordFlow's transcribe.cpp helper: runs speech models published as
//! transcribe.cpp GGUF files, such as Cohere Transcribe 2.
//!
//! The app starts this program when one of those models is chosen, and talks to
//! it over stdin and stdout, one JSON object per line:
//!
//! - request: `{"model": "/path/model.gguf", "audio": "<base64>", "language": "en"}`,
//!   where `audio` is 16 kHz mono samples as little-endian f32, and `language`
//!   is left out for the model to detect it
//! - reply: `{"text": "…"}` or `{"error": "…"}`
//!
//! A request without audio only loads the model, so the first dictation doesn't
//! wait for it. The model stays loaded until another one is asked for or stdin
//! closes. Logs go to stderr.

use std::{
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use transcribe_cpp::{Model, RunOptions, Session, TimestampKind};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    model: PathBuf,
    /// Base64 of 16 kHz mono f32 samples, little-endian.
    audio: Option<String>,
    /// The language spoken, as an ISO code. Detected when left out.
    language: Option<String>,
}

#[derive(Serialize)]
struct Reply {
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

struct Loaded {
    path: PathBuf,
    session: Session,
}

fn main() {
    if std::env::var_os("WORDFLOW_SPEECH_LOGS").is_none() {
        transcribe_cpp::disable_logging();
    }

    let mut loaded: Option<Loaded> = None;
    let mut stdout = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Request>(&line) {
            Ok(request) => handle(&mut loaded, &request),
            Err(e) => Err(format!("Unreadable request: {e}")),
        };
        let reply = match reply {
            Ok(text) => Reply {
                text: Some(text),
                error: None,
            },
            Err(error) => Reply {
                text: None,
                error: Some(error),
            },
        };
        let written = serde_json::to_writer(&mut stdout, &reply)
            .map_err(io::Error::other)
            .and_then(|()| stdout.write_all(b"\n"))
            .and_then(|()| stdout.flush());
        if written.is_err() {
            // The app has gone away.
            break;
        }
    }
}

fn handle(loaded: &mut Option<Loaded>, request: &Request) -> Result<String, String> {
    let loaded = load(loaded, &request.model)?;
    let Some(audio) = &request.audio else {
        return Ok(String::new());
    };
    let samples = decode_samples(audio)?;
    let options = RunOptions {
        // Timing each word costs a second pass that dictation doesn't use.
        timestamps: TimestampKind::None,
        language: request.language.clone(),
        ..RunOptions::default()
    };
    loaded
        .session
        .run(&samples, &options)
        .map(|transcript| transcript.text.trim().to_string())
        .map_err(|e| format!("Couldn't transcribe: {e}"))
}

/// The model at `path`, loading it unless it's the one already in memory.
fn load<'a>(loaded: &'a mut Option<Loaded>, path: &Path) -> Result<&'a mut Loaded, String> {
    if loaded.as_ref().is_none_or(|l| l.path != path) {
        // Free the old model before loading the new one, so both are never in memory.
        *loaded = None;
        if !path.is_file() {
            return Err(format!("The model is missing: {}", path.display()));
        }
        let session = Model::load(path)
            .and_then(|model| model.session())
            .map_err(|e| format!("Couldn't load the model: {e}"))?;
        *loaded = Some(Loaded {
            path: path.to_path_buf(),
            session,
        });
    }
    Ok(loaded.as_mut().expect("loaded above"))
}

fn decode_samples(audio: &str) -> Result<Vec<f32>, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(audio)
        .map_err(|e| format!("Unreadable audio: {e}"))?;
    if bytes.len() % 4 != 0 {
        return Err("Unreadable audio: not a whole number of samples".into());
    }
    Ok(bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect())
}
