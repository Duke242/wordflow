//! Cohere Transcribe 2, run through transcribe.cpp by the speech helper
//! program (see `helper`), in its own process like Granite.
//!
//! It takes no keywords: the dictionary corrects its transcripts afterwards,
//! as for Parakeet and Granite.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use base64::Engine as _;
use serde::Serialize;

use crate::{
    audio::WHISPER_SAMPLE_RATE,
    helper::{TRANSCRIBE, Worker},
    models::COHERE_LANGUAGES,
};

use super::granite::parts;

const RATE: u64 = WHISPER_SAMPLE_RATE as u64;
/// The first load on a computer also compiles the GPU's shaders, about 7
/// seconds on an M1 Max. Later loads take a second or less.
const LOAD_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Serialize)]
struct Request<'a> {
    model: &'a Path,
    #[serde(skip_serializing_if = "Option::is_none")]
    audio: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    language: Option<&'a str>,
}

pub struct Cohere {
    worker: Worker,
    model: PathBuf,
}

impl Cohere {
    pub fn load(model: &Path) -> Result<Self, String> {
        Ok(Self {
            worker: start(model)?,
            model: model.to_path_buf(),
        })
    }

    /// `language` is one of the model's 14 codes. Anything else, "auto"
    /// included, leaves the model to detect it.
    pub fn transcribe(&mut self, samples: &[f32], language: &str) -> Result<String, String> {
        let language = COHERE_LANGUAGES.contains(&language).then_some(language);
        let mut texts = Vec::new();
        // The model takes up to 35 seconds at once. Longer recordings go in
        // parts cut at pauses, which also keeps each request small.
        for part in parts(samples) {
            // Told the language, it writes a few words for silence ("Yeah.").
            if !crate::live::has_speech(&samples[part.clone()]) {
                continue;
            }
            let text = self.run(&samples[part], language)?;
            if !text.is_empty() {
                texts.push(text);
            }
        }
        Ok(texts.join(" "))
    }

    fn run(&mut self, samples: &[f32], language: Option<&str>) -> Result<String, String> {
        // A helper that crashed or hung last time is replaced.
        if self.worker.broken || !self.worker.is_alive() {
            self.worker = start(&self.model)?;
        }
        let mut bytes = Vec::with_capacity(samples.len() * 4);
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let request = Request {
            model: &self.model,
            audio: Some(base64::engine::general_purpose::STANDARD.encode(&bytes)),
            language,
        };
        let seconds = samples.len() as u64 / RATE + 1;
        // Generous: without a GPU the larger model can be slower than speech.
        let timeout = Duration::from_secs(30 + 4 * seconds);
        self.worker
            .call(&request, timeout)
            .map(|text| text.trim().to_string())
    }
}

/// Starts a helper with the model loaded.
fn start(model: &Path) -> Result<Worker, String> {
    let mut worker = Worker::spawn_program(&TRANSCRIBE, 0, "speech")?;
    let request = Request {
        model,
        audio: None,
        language: None,
    };
    worker.call(&request, LOAD_TIMEOUT)?;
    Ok(worker)
}
