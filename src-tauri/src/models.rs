//! Model catalogs and downloads.
//!
//! - Whisper: GGML files that whisper.cpp publishes on Hugging Face. On macOS
//!   each also gets a CoreML encoder so it can run on the Neural Engine.
//! - Parakeet: ONNX exports of NVIDIA's Parakeet TDT, one folder of files.
//! - Granite: IBM's Granite Speech as GGUF, a language model and its audio
//!   projector in one folder, run by the llama.cpp helper (see `helper.rs`).
//! - Cohere: Cohere Transcribe 2 as GGUF, one file each, run by the
//!   transcribe.cpp helper (see `helper.rs`).
//! - Llama: GGUF language models for transcript cleanup, one file each, run
//!   by the cleanup helper (see `cleanup.rs`). They have their own catalog, so
//!   they never show up as speech models.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use futures_util::StreamExt;
use serde::Serialize;
use tokio::io::AsyncWriteExt;

use crate::{LockExt, platform};

const WHISPER_BASE_URL: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main";

/// Files in a folder of Parakeet's int8 export, as `ParakeetModel::load` expects them.
const PARAKEET_INT8_FILES: &[&str] = &[
    "nemo128.onnx",
    "vocab.txt",
    "decoder_joint-model.int8.onnx",
    "encoder-model.int8.onnx",
];

/// Parakeet v3 in full precision. Its int8 encoder drops whole sentences,
/// most often of quieter speech: on 60 dictations it got 19% of words wrong
/// and cut 5 short, against 10% and none for this export. `ParakeetModel::load`
/// falls back to these files when there's no int8 one.
const PARAKEET_FP32_FILES: &[&str] = &[
    "nemo128.onnx",
    "vocab.txt",
    "decoder_joint-model.onnx",
    "encoder-model.onnx",
    "encoder-model.onnx.data",
];

/// Where Parakeet v3's int8 export was installed. It's still used until the
/// full-precision one has downloaded (see `ModelStore::outdated`).
const PARAKEET_V3_INT8: &str = "parakeet-tdt-0.6b-v3-int8";

/// Files in a Granite model folder: the language model, then its audio projector.
pub const GRANITE_FILES: [&str; 2] = ["granite-speech-4.1-2b-Q8_0.gguf", "mmproj-model-f16.gguf"];

/// Languages Granite Speech 4.1 transcribes.
const GRANITE_LANGUAGES: &[&str] = &["de", "en", "es", "fr", "ja", "pt"];

/// Languages Cohere Transcribe 2 transcribes.
pub const COHERE_LANGUAGES: &[&str] = &[
    "ar", "de", "el", "en", "es", "fr", "it", "ja", "ko", "nl", "pl", "pt", "vi", "zh",
];

/// Languages Parakeet TDT v3 transcribes.
const PARAKEET_V3_LANGUAGES: &[&str] = &[
    "bg", "cs", "da", "de", "el", "en", "es", "et", "fi", "fr", "hr", "hu", "it", "lt", "lv", "mt",
    "nl", "pl", "pt", "ro", "ru", "sk", "sl", "sv", "uk",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum EngineKind {
    Whisper,
    Parakeet,
    /// Granite Speech, run through llama.cpp by the helper program.
    Granite,
    /// Cohere Transcribe, run through transcribe.cpp by the speech helper program.
    Cohere,
    /// A language model for transcript cleanup, run through llama.cpp.
    Llama,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub engine: EngineKind,
    /// Whisper, Cohere and Llama: the file name. Parakeet and Granite: the folder name.
    #[serde(skip)]
    pub file: &'static str,
    /// Hugging Face repo for Parakeet, Granite, Cohere and Llama files.
    #[serde(skip)]
    pub repo: &'static str,
    /// Parakeet and Granite: the files in the folder.
    #[serde(skip)]
    pub files: &'static [&'static str],
    /// CoreML encoder for the Neural Engine, as published next to the GGML file.
    #[serde(skip)]
    pub coreml_encoder: Option<&'static str>,
    /// Download size of the model itself, without the Neural Engine companion.
    pub size_mb: u32,
    /// Extra download for Neural Engine acceleration, where available.
    pub accelerator_mb: u32,
    pub english_only: bool,
    /// Languages the model can transcribe, or `None` for every Whisper language.
    pub languages: Option<&'static [&'static str]>,
    pub description: &'static str,
    /// Relative scores out of 10, shown as bars in AI Models.
    pub speed: f64,
    pub accuracy: f64,
    pub min_ram_gb: u32,
}

/// Neural Engine files up to this size download with the model. Larger ones
/// (1.1 GB for Turbo) are an optional extra the user adds from AI Models.
const AUTO_ACCELERATOR_MB: u32 = 200;

impl ModelInfo {
    pub fn supports_language(&self, language: &str) -> bool {
        language == "auto"
            || self
                .languages
                .is_none_or(|languages| languages.contains(&language))
    }
}

const WHISPER: ModelInfo = ModelInfo {
    id: "",
    name: "",
    engine: EngineKind::Whisper,
    file: "",
    repo: "",
    files: &[],
    coreml_encoder: None,
    size_mb: 0,
    accelerator_mb: 0,
    english_only: false,
    languages: None,
    description: "",
    speed: 0.0,
    accuracy: 0.0,
    min_ram_gb: 0,
};

pub const CATALOG: &[ModelInfo] = &[
    ModelInfo {
        id: "parakeet-tdt-v3",
        name: "Parakeet v3",
        engine: EngineKind::Parakeet,
        file: "parakeet-tdt-0.6b-v3",
        repo: "istupakov/parakeet-tdt-0.6b-v3-onnx",
        files: PARAKEET_FP32_FILES,
        size_mb: 2550,
        languages: Some(PARAKEET_V3_LANGUAGES),
        description: "Fast and accurate, with punctuation. English and 24 European languages.",
        speed: 9.5,
        accuracy: 9.4,
        min_ram_gb: 6,
        ..WHISPER
    },
    ModelInfo {
        id: "granite-speech-4.1-2b",
        name: "Granite Speech 4.1",
        engine: EngineKind::Granite,
        file: "granite-speech-4.1-2b",
        repo: "ibm-granite/granite-speech-4.1-2b-GGUF",
        files: &GRANITE_FILES,
        size_mb: 3115,
        languages: Some(GRANITE_LANGUAGES),
        description: "Most accurate. English and 5 more languages. Slower than Parakeet.",
        speed: 7.8,
        accuracy: 9.8,
        min_ram_gb: 8,
        ..WHISPER
    },
    ModelInfo {
        id: "cohere-transcribe-2",
        name: "Cohere Transcribe 2",
        engine: EngineKind::Cohere,
        file: "cohere-transcribe-2.0-Q8_0.gguf",
        repo: "handy-computer/cohere-transcribe-2.0-gguf",
        size_mb: 2243,
        languages: Some(COHERE_LANGUAGES),
        description: "Very accurate and fast. English and 13 more languages, Chinese, Japanese and Arabic among them.",
        speed: 9.0,
        accuracy: 9.8,
        min_ram_gb: 8,
        ..WHISPER
    },
    ModelInfo {
        id: "cohere-transcribe-2-nano",
        name: "Cohere Transcribe 2 Nano",
        engine: EngineKind::Cohere,
        file: "cohere-transcribe-2.0-nano-Q8_0.gguf",
        repo: "handy-computer/cohere-transcribe-2.0-nano-gguf",
        size_mb: 503,
        languages: Some(COHERE_LANGUAGES),
        description: "The fastest model here on Apple Silicon. A small download, with the same 14 languages.",
        speed: 9.7,
        accuracy: 9.5,
        min_ram_gb: 4,
        ..WHISPER
    },
    ModelInfo {
        id: "parakeet-tdt-v2",
        name: "Parakeet v2 (English)",
        engine: EngineKind::Parakeet,
        file: "parakeet-tdt-0.6b-v2-int8",
        repo: "istupakov/parakeet-tdt-0.6b-v2-onnx",
        files: PARAKEET_INT8_FILES,
        size_mb: 631,
        english_only: true,
        languages: Some(&["en"]),
        description: "Very fast and accurate for English.",
        speed: 9.8,
        accuracy: 9.1,
        min_ram_gb: 4,
        ..WHISPER
    },
    ModelInfo {
        id: "large-v3-turbo-q5",
        name: "Whisper Large v3 Turbo (compressed)",
        file: "ggml-large-v3-turbo-q5_0.bin",
        coreml_encoder: Some("ggml-large-v3-turbo-encoder.mlmodelc.zip"),
        size_mb: 547,
        accelerator_mb: 1119,
        description: "Near-flagship accuracy at a third of the size. Great for dictation in any language.",
        speed: 7.5,
        accuracy: 9.4,
        min_ram_gb: 6,
        ..WHISPER
    },
    ModelInfo {
        id: "large-v3-turbo",
        name: "Whisper Large v3 Turbo",
        file: "ggml-large-v3-turbo.bin",
        coreml_encoder: Some("ggml-large-v3-turbo-encoder.mlmodelc.zip"),
        size_mb: 1624,
        accelerator_mb: 1119,
        description: "The most accurate Whisper model. Best on machines with a fast GPU.",
        speed: 7.0,
        accuracy: 9.5,
        min_ram_gb: 8,
        ..WHISPER
    },
    ModelInfo {
        id: "small-en",
        name: "Whisper Small (English)",
        file: "ggml-small.en.bin",
        coreml_encoder: Some("ggml-small.en-encoder.mlmodelc.zip"),
        size_mb: 466,
        accelerator_mb: 155,
        english_only: true,
        languages: Some(&["en"]),
        description: "Good balance of speed and accuracy for English.",
        speed: 8.0,
        accuracy: 8.5,
        min_ram_gb: 4,
        ..WHISPER
    },
    ModelInfo {
        id: "base-en",
        name: "Whisper Base (English)",
        file: "ggml-base.en.bin",
        coreml_encoder: Some("ggml-base.en-encoder.mlmodelc.zip"),
        size_mb: 142,
        accelerator_mb: 36,
        english_only: true,
        languages: Some(&["en"]),
        description: "Fast on any machine. Fine for short English dictation.",
        speed: 9.0,
        accuracy: 7.5,
        min_ram_gb: 2,
        ..WHISPER
    },
    ModelInfo {
        id: "base",
        name: "Whisper Base",
        file: "ggml-base.bin",
        coreml_encoder: Some("ggml-base-encoder.mlmodelc.zip"),
        size_mb: 142,
        accelerator_mb: 36,
        description: "Small and quick to download. A good way to get started in any language.",
        speed: 9.0,
        accuracy: 7.3,
        min_ram_gb: 2,
        ..WHISPER
    },
    ModelInfo {
        id: "tiny",
        name: "Whisper Tiny",
        file: "ggml-tiny.bin",
        coreml_encoder: Some("ggml-tiny-encoder.mlmodelc.zip"),
        size_mb: 75,
        accelerator_mb: 14,
        description: "Fastest Whisper model and least accurate. Useful for testing.",
        speed: 9.5,
        accuracy: 6.0,
        min_ram_gb: 2,
        ..WHISPER
    },
];

/// Language models for transcript cleanup. Small ones: tidying a dictation is
/// easy work, and it has to finish in a second or two.
pub const CLEANUP_CATALOG: &[ModelInfo] = &[
    ModelInfo {
        id: "qwen2.5-1.5b",
        name: "Qwen 2.5 1.5B",
        engine: EngineKind::Llama,
        file: "qwen2.5-1.5b-instruct-q4_k_m.gguf",
        repo: "Qwen/Qwen2.5-1.5B-Instruct-GGUF",
        size_mb: 1117,
        description: "The quickest, and small enough for any computer. Writes 29 languages.",
        speed: 9.0,
        accuracy: 7.5,
        min_ram_gb: 4,
        ..WHISPER
    },
    ModelInfo {
        id: "gemma4-e2b",
        name: "Gemma 4 E2B",
        engine: EngineKind::Llama,
        file: "gemma-4-E2B-it-Q4_K_M.gguf",
        repo: "unsloth/gemma-4-E2B-it-GGUF",
        size_mb: 3107,
        description: "Catches more corrections, names and numbers, nearly as quick. The best balance.",
        speed: 8.5,
        accuracy: 9.0,
        min_ram_gb: 8,
        ..WHISPER
    },
    ModelInfo {
        id: "qwen3.5-4b",
        name: "Qwen 3.5 4B",
        engine: EngineKind::Llama,
        file: "Qwen3.5-4B-Q4_K_M.gguf",
        repo: "unsloth/Qwen3.5-4B-GGUF",
        size_mb: 2741,
        description: "The most careful edits, about twice as slow as Gemma. Best with Apple Silicon or a GPU.",
        speed: 7.0,
        accuracy: 9.5,
        min_ram_gb: 8,
        ..WHISPER
    },
    ModelInfo {
        id: "llama3.2-3b",
        name: "Llama 3.2 3B",
        engine: EngineKind::Llama,
        file: "Llama-3.2-3B-Instruct-Q4_K_M.gguf",
        repo: "bartowski/Llama-3.2-3B-Instruct-GGUF",
        size_mb: 2020,
        description: "Older. Gemma 4 E2B is as quick and misses fewer corrections.",
        speed: 7.5,
        accuracy: 7.5,
        min_ram_gb: 8,
        ..WHISPER
    },
];

/// The files in a Parakeet or Granite model's folder.
fn folder_files(model: &ModelInfo) -> &'static [&'static str] {
    model.files
}

/// A cleanup model by id.
pub fn find_cleanup(id: &str) -> Option<&'static ModelInfo> {
    CLEANUP_CATALOG.iter().find(|m| m.id == id)
}

/// Any model this build can download, speech or cleanup, by id.
fn find_any(id: &str) -> Option<&'static ModelInfo> {
    find(id).or_else(|| find_cleanup(id))
}

/// Whether this build includes Parakeet. Intel Macs don't (see build.rs).
pub const PARAKEET: bool = cfg!(parakeet);

impl ModelInfo {
    /// Whether this build can run the model. Granite and Cohere Transcribe each
    /// need their helper program,
    /// which builds without it leave out.
    pub fn is_available(&self) -> bool {
        match self.engine {
            EngineKind::Parakeet => PARAKEET,
            EngineKind::Granite => crate::helper::worker_path().is_some(),
            EngineKind::Cohere => crate::helper::TRANSCRIBE.path().is_some(),
            EngineKind::Whisper | EngineKind::Llama => true,
        }
    }
}

/// The models this build can run, in catalog order.
pub fn available() -> impl Iterator<Item = &'static ModelInfo> {
    CATALOG.iter().filter(|m| m.is_available())
}

/// A model this build can run, by id.
pub fn find(id: &str) -> Option<&'static ModelInfo> {
    available().find(|m| m.id == id)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelStatus {
    #[serde(flatten)]
    pub info: ModelInfo,
    /// Ready to transcribe.
    pub downloaded: bool,
    pub downloading: bool,
    /// Whether Neural Engine acceleration applies on this computer, and is installed.
    pub accelerator: Accelerator,
    /// What a fresh download fetches on this computer, including any Neural Engine files.
    pub download_mb: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Accelerator {
    /// Not offered for this model on this OS.
    None,
    Missing,
    Installed,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadProgress {
    pub id: String,
    pub downloaded: u64,
    pub total: u64,
}

/// One file to fetch for a model.
struct Asset {
    url: String,
    /// Where the finished file (or, for zips, the extracted folder) ends up.
    dest: PathBuf,
    /// Zipped folders are extracted next to `dest` and the zip is removed.
    zipped: bool,
}

/// Gives up on a connection that stops sending data, instead of showing the
/// download as in progress forever.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How often download progress is reported.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);
/// Left free after a download, so a model never fills the disk to the brim.
const SPARE_BYTES: u64 = 200 * 1024 * 1024;

pub struct ModelStore {
    dir: PathBuf,
    /// Downloads in progress, by model id, with their cancel flags.
    active: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

impl ModelStore {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            active: Mutex::new(HashMap::new()),
        }
    }

    /// Nothing panics while holding this lock and the map is valid after every
    /// operation, so a poisoned lock is still safe to use.
    fn active(&self) -> MutexGuard<'_, HashMap<String, Arc<AtomicBool>>> {
        self.active.lock_unpoisoned()
    }

    /// The Whisper or GGUF file, or Parakeet or Granite folder, the engine loads.
    pub fn path(&self, model: &ModelInfo) -> PathBuf {
        match self.int8_fallback(model) {
            Some(dir) if !self.is_installed(model) => dir,
            _ => self.dest(model),
        }
    }

    /// Where the model downloads to.
    fn dest(&self, model: &ModelInfo) -> PathBuf {
        self.dir.join(model.file)
    }

    /// Parakeet v3's int8 export, if it's installed.
    fn int8_fallback(&self, model: &ModelInfo) -> Option<PathBuf> {
        let dir = self.dir.join(PARAKEET_V3_INT8);
        (model.id == "parakeet-tdt-v3" && PARAKEET_INT8_FILES.iter().all(|f| dir.join(f).is_file()))
            .then_some(dir)
    }

    /// Models still running from an older download that should be replaced.
    pub fn outdated(&self) -> Vec<&'static ModelInfo> {
        available()
            .filter(|m| !self.is_installed(m) && self.int8_fallback(m).is_some())
            .collect()
    }

    /// Removes what an outdated model ran from, once its replacement is installed.
    pub fn remove_outdated(&self, model: &ModelInfo) -> Result<(), String> {
        match self.int8_fallback(model) {
            Some(dir) if self.is_installed(model) => {
                std::fs::remove_dir_all(dir).map_err(|e| e.to_string())
            }
            _ => Ok(()),
        }
    }

    fn coreml_path(&self, model: &ModelInfo) -> Option<PathBuf> {
        let zip = model.coreml_encoder.filter(|_| platform::NEURAL_ENGINE)?;
        Some(self.dir.join(zip.trim_end_matches(".zip")))
    }

    /// Files for a model on this OS. The Neural Engine companion is included when
    /// `with_accelerator` is true.
    fn assets(&self, model: &ModelInfo, with_accelerator: bool) -> Vec<Asset> {
        match model.engine {
            EngineKind::Whisper => {
                let mut assets = vec![Asset {
                    url: format!("{WHISPER_BASE_URL}/{}", model.file),
                    dest: self.dest(model),
                    zipped: false,
                }];
                if let (true, Some(zip), Some(dest)) = (
                    with_accelerator,
                    model.coreml_encoder,
                    self.coreml_path(model),
                ) {
                    assets.push(Asset {
                        url: format!("{WHISPER_BASE_URL}/{zip}"),
                        dest,
                        zipped: true,
                    });
                }
                assets
            }
            EngineKind::Parakeet | EngineKind::Granite => folder_files(model)
                .iter()
                .map(|file| Asset {
                    url: format!("https://huggingface.co/{}/resolve/main/{file}", model.repo),
                    dest: self.dest(model).join(file),
                    zipped: false,
                })
                .collect(),
            EngineKind::Cohere | EngineKind::Llama => vec![Asset {
                url: format!(
                    "https://huggingface.co/{}/resolve/main/{}",
                    model.repo, model.file
                ),
                dest: self.dest(model),
                zipped: false,
            }],
        }
    }

    /// Ready to transcribe. Files only appear under their final names once
    /// complete, so presence means the download finished.
    pub fn is_downloaded(&self, id: &str) -> bool {
        find_any(id).is_some_and(|m| self.is_ready(m))
    }

    fn is_ready(&self, model: &ModelInfo) -> bool {
        self.is_installed(model) || self.int8_fallback(model).is_some()
    }

    /// Every file of the current download is in place.
    fn is_installed(&self, model: &ModelInfo) -> bool {
        match model.engine {
            EngineKind::Whisper | EngineKind::Cohere | EngineKind::Llama => {
                self.dest(model).is_file()
            }
            EngineKind::Parakeet | EngineKind::Granite => {
                let dir = self.dest(model);
                folder_files(model).iter().all(|f| dir.join(f).is_file())
            }
        }
    }

    fn accelerator(&self, model: &ModelInfo) -> Accelerator {
        match self.coreml_path(model) {
            None => Accelerator::None,
            Some(path) if path.is_dir() => Accelerator::Installed,
            Some(_) => Accelerator::Missing,
        }
    }

    /// Speech models.
    pub fn statuses(&self) -> Vec<ModelStatus> {
        self.statuses_of(available())
    }

    /// Cleanup models.
    pub fn cleanup_statuses(&self) -> Vec<ModelStatus> {
        self.statuses_of(CLEANUP_CATALOG.iter())
    }

    fn statuses_of<'a>(&self, models: impl Iterator<Item = &'a ModelInfo>) -> Vec<ModelStatus> {
        let active = self.active();
        models
            .map(|m| ModelStatus {
                info: *m,
                downloaded: self.is_ready(m),
                downloading: active.contains_key(m.id),
                accelerator: self.accelerator(m),
                download_mb: m.size_mb
                    + if auto_accelerator(m) {
                        m.accelerator_mb
                    } else {
                        0
                    },
            })
            .collect()
    }

    /// Asks a running download to stop. It ends with a "Download cancelled" error.
    pub fn cancel(&self, id: &str) {
        if let Some(flag) = self.active().get(id) {
            flag.store(true, Ordering::Relaxed);
        }
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        let model = find_any(id).ok_or("Unknown model")?;
        let mut paths = vec![self.dest(model)];
        paths.extend(self.int8_fallback(model));
        // Large Turbo and its compressed build share one encoder; keep it while either is installed.
        if let Some(coreml) = self.coreml_path(model) {
            let shared = CATALOG.iter().any(|other| {
                other.id != model.id
                    && other.coreml_encoder == model.coreml_encoder
                    && self.is_ready(other)
            });
            if !shared {
                paths.push(coreml);
            }
        }
        for path in paths {
            let result = if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            if let Err(e) = result
                && e.kind() != std::io::ErrorKind::NotFound
            {
                return Err(e.to_string());
            }
        }
        Ok(())
    }

    /// Downloads whatever the model is still missing, reporting combined progress
    /// a few times a second. `accelerator` asks for the Neural Engine files; by
    /// default they're included only when small. Also adds them to an
    /// already-installed Whisper model.
    pub async fn download(
        &self,
        id: &str,
        accelerator: Option<bool>,
        on_progress: impl Fn(DownloadProgress),
    ) -> Result<(), String> {
        let model = find_any(id).ok_or("Unknown model")?;
        let cancelled = Arc::new(AtomicBool::new(false));
        {
            let mut active = self.active();
            if active.contains_key(id) {
                return Err("This model is already downloading".into());
            }
            active.insert(id.to_string(), cancelled.clone());
        }
        // Clears the entry however this ends, including if the future is dropped.
        let _active = ActiveDownload { store: self, id };

        let with_accelerator = accelerator.unwrap_or_else(|| auto_accelerator(model));
        self.fetch_missing(model, with_accelerator, &cancelled, &on_progress)
            .await
    }

    async fn fetch_missing(
        &self,
        model: &ModelInfo,
        with_accelerator: bool,
        cancelled: &AtomicBool,
        on_progress: &impl Fn(DownloadProgress),
    ) -> Result<(), String> {
        let missing: Vec<Asset> = self
            .assets(model, with_accelerator)
            .into_iter()
            .filter(|asset| !asset.dest.exists())
            .collect();
        if missing.is_empty() {
            return Ok(());
        }

        let client = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .build()
            .map_err(|e| format!("Download failed: {e}"))?;
        let mut sizes = Vec::with_capacity(missing.len());
        for asset in &missing {
            let response = client
                .head(&asset.url)
                .send()
                .await
                .and_then(|r| r.error_for_status())
                .map_err(|e| format!("Download failed: {e}"))?;
            // Read the header itself: `content_length()` is the body's size, which is
            // always 0 for a HEAD response.
            let size = response
                .headers()
                .get(reqwest::header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok()?.parse().ok())
                .unwrap_or(0);
            sizes.push(size);
        }
        let total: u64 = sizes.iter().sum();
        // A zip and its extracted folder are both on disk until it's unpacked.
        let needed = missing
            .iter()
            .zip(&sizes)
            .map(|(asset, &size)| if asset.zipped { size * 2 } else { size })
            .sum();
        check_space(needed, free_space(&self.dir))?;

        let mut done = 0;
        let report = |downloaded: u64| {
            on_progress(DownloadProgress {
                id: model.id.into(),
                downloaded,
                total,
            })
        };
        let download = Download {
            client: &client,
            model_id: model.id,
            cancelled,
        };
        for (asset, size) in missing.iter().zip(sizes) {
            download
                .fetch(asset, size, &|bytes| report(done + bytes))
                .await?;
            done += size;
        }
        report(total);
        Ok(())
    }
}

/// Removes a model from `ModelStore::active` when dropped.
struct ActiveDownload<'a> {
    store: &'a ModelStore,
    id: &'a str,
}

impl Drop for ActiveDownload<'_> {
    fn drop(&mut self) {
        self.store.active().remove(self.id);
    }
}

/// What every asset of one model's download shares.
struct Download<'a> {
    client: &'a reqwest::Client,
    /// Names the temporary files, so models sharing an asset (the Turbo encoder)
    /// can download at the same time without writing to the same file.
    model_id: &'a str,
    cancelled: &'a AtomicBool,
}

impl Download<'_> {
    async fn fetch(
        &self,
        asset: &Asset,
        expected: u64,
        on_bytes: &impl Fn(u64),
    ) -> Result<(), String> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err("Download cancelled".into());
        }
        let dir = asset.dest.parent().ok_or("Invalid model path")?;
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|e| e.to_string())?;
        let part = with_suffix(
            &asset.dest,
            &format!(
                ".{}{}",
                self.model_id,
                if asset.zipped { ".zip.part" } else { ".part" }
            ),
        );

        if let Err(e) = self.fetch_to(&asset.url, &part, expected, on_bytes).await {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(e);
        }

        let result = if asset.zipped {
            // Extract into a temporary folder, then move the result into place, so a
            // half-extracted folder never looks installed. Unzipping takes a while,
            // so it runs off the async runtime.
            let staging = with_suffix(&asset.dest, &format!(".{}.extracting", self.model_id));
            let (zip, dest) = (part.clone(), asset.dest.clone());
            let installed = tauri::async_runtime::spawn_blocking(move || {
                let result = install_zip(&zip, &staging, &dest);
                let _ = std::fs::remove_dir_all(&staging);
                result
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            installed.map_err(|e| format!("Couldn't unpack the Neural Engine files: {e}"))
        } else {
            tokio::fs::rename(&part, &asset.dest)
                .await
                .map_err(|e| e.to_string())
        };
        let _ = tokio::fs::remove_file(&part).await;
        result
    }

    /// Streams `url` into `part`, flushed to disk, checking for cancellation as
    /// chunks arrive.
    async fn fetch_to(
        &self,
        url: &str,
        part: &Path,
        expected: u64,
        on_bytes: &impl Fn(u64),
    ) -> Result<(), String> {
        let response = self
            .client
            .get(url)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| format!("Download failed: {e}"))?;
        let mut file = tokio::fs::File::create(part)
            .await
            .map_err(|e| e.to_string())?;
        let mut stream = response.bytes_stream();
        let mut downloaded = 0u64;
        let mut last_report = Instant::now();

        while let Some(chunk) = stream.next().await {
            if self.cancelled.load(Ordering::Relaxed) {
                return Err("Download cancelled".into());
            }
            let chunk = chunk.map_err(|e| format!("Download interrupted: {e}"))?;
            file.write_all(&chunk).await.map_err(|e| e.to_string())?;
            downloaded += chunk.len() as u64;
            if last_report.elapsed() >= PROGRESS_INTERVAL {
                on_bytes(downloaded);
                last_report = Instant::now();
            }
        }
        if expected > 0 && downloaded != expected {
            return Err(format!(
                "Download incomplete: got {downloaded} of {expected} bytes"
            ));
        }
        // Flushed to disk before it's renamed into place, so a power loss can't
        // leave a truncated model under its final name. `flush` reports any
        // failed buffered write, which `sync_all` alone would not.
        file.flush().await.map_err(|e| e.to_string())?;
        file.sync_all().await.map_err(|e| e.to_string())
    }
}

/// Unzips `zip` into `staging` and moves the folder named like `dest` into place.
fn install_zip(zip: &Path, staging: &Path, dest: &Path) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(staging);
    platform::extract_zip(zip, staging)?;
    let name = dest.file_name().ok_or("Invalid model path")?;
    match std::fs::rename(staging.join(name), dest) {
        Ok(()) => Ok(()),
        // Another model sharing these files finished first.
        Err(_) if dest.is_dir() => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Whether a model's Neural Engine files download with it by default on this OS.
fn auto_accelerator(model: &ModelInfo) -> bool {
    platform::NEURAL_ENGINE
        && model.coreml_encoder.is_some()
        && model.accelerator_mb <= AUTO_ACCELERATOR_MB
}

/// Refuses a download of `needed` bytes that wouldn't fit in `available`. When
/// free space is unknown the download goes ahead, rather than blocking it on a guess.
fn check_space(needed: u64, available: Option<u64>) -> Result<(), String> {
    let with_spare = needed.saturating_add(SPARE_BYTES);
    match available {
        Some(available) if with_spare > available => Err(format!(
            "Not enough disk space: this download needs {} and only {} is free",
            format_bytes(with_spare),
            format_bytes(available)
        )),
        _ => Ok(()),
    }
}

/// Free space on the disk holding `dir`, which may not exist yet.
fn free_space(dir: &Path) -> Option<u64> {
    let existing = dir.ancestors().find(|p| p.exists())?;
    // On Windows `canonicalize` gives `\\?\C:\…`, which doesn't match mount points.
    let path = if cfg!(windows) {
        std::path::absolute(existing).ok()?
    } else {
        existing.canonicalize().ok()?
    };
    let disks = sysinfo::Disks::new_with_refreshed_list();
    disks
        .list()
        .iter()
        .filter(|disk| path.starts_with(disk.mount_point()))
        .max_by_key(|disk| disk.mount_point().components().count())
        .map(|disk| disk.available_space())
}

fn format_bytes(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let mb = bytes as f64 / MB;
    if mb >= 1000.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else {
        format!("{} MB", mb.ceil() as u64)
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloads_that_dont_fit_are_refused_before_they_start() {
        const MB: u64 = 1024 * 1024;
        assert!(check_space(500 * MB, Some(2000 * MB)).is_ok());
        assert!(
            check_space(500 * MB, None).is_ok(),
            "unknown space doesn't block"
        );
        let err = check_space(1624 * MB, Some(900 * MB)).unwrap_err();
        assert_eq!(
            err,
            "Not enough disk space: this download needs 1.8 GB and only 900 MB is free"
        );
        assert!(
            check_space(500 * MB, Some(600 * MB)).is_err(),
            "keeps some space spare"
        );
    }

    #[test]
    fn free_space_is_found_for_a_folder_that_doesnt_exist_yet() {
        let dir =
            std::env::temp_dir().join(format!("wordflow-test-{}/models", uuid::Uuid::new_v4()));
        assert!(free_space(&dir).is_some_and(|bytes| bytes > 0));
    }

    #[test]
    fn catalog_ids_are_unique() {
        let mut ids: Vec<_> = CATALOG
            .iter()
            .chain(CLEANUP_CATALOG)
            .map(|m| m.id)
            .collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), CATALOG.len() + CLEANUP_CATALOG.len());
    }

    #[test]
    fn cleanup_models_are_kept_apart_from_speech_models() {
        let id = CLEANUP_CATALOG[0].id;
        assert!(find(id).is_none(), "not selectable for transcription");
        assert_eq!(find_cleanup(id).unwrap().engine, EngineKind::Llama);
        assert!(find_cleanup("base").is_none());
        let store = ModelStore::new(PathBuf::from("/nonexistent/models"));
        assert!(
            store
                .statuses()
                .iter()
                .all(|s| s.info.engine != EngineKind::Llama)
        );
        assert_eq!(store.cleanup_statuses().len(), CLEANUP_CATALOG.len());
    }

    #[test]
    fn cleanup_models_download_one_file() {
        let store = ModelStore::new(PathBuf::from("/models"));
        let model = find_cleanup("qwen2.5-1.5b").unwrap();
        let assets = store.assets(model, true);
        assert_eq!(assets.len(), 1);
        assert_eq!(
            assets[0].url,
            "https://huggingface.co/Qwen/Qwen2.5-1.5B-Instruct-GGUF/resolve/main/qwen2.5-1.5b-instruct-q4_k_m.gguf"
        );
        assert_eq!(
            assets[0].dest,
            PathBuf::from("/models/qwen2.5-1.5b-instruct-q4_k_m.gguf")
        );
    }

    #[test]
    fn cohere_transcribe_downloads_one_file() {
        // Not `find`: it's only available where the speech helper is built.
        let model = CATALOG
            .iter()
            .find(|m| m.id == "cohere-transcribe-2-nano")
            .unwrap();
        let temp = TempStore::new();
        let assets = temp.store.assets(model, true);
        assert_eq!(assets.len(), 1);
        assert_eq!(
            assets[0].url,
            "https://huggingface.co/handy-computer/cohere-transcribe-2.0-nano-gguf/resolve/main/cohere-transcribe-2.0-nano-Q8_0.gguf"
        );
        assert_eq!(assets[0].dest, temp.store.path(model));
        assert!(model.supports_language("ja"));
        assert!(!model.supports_language("hi"));

        assert!(!temp.store.is_ready(model));
        temp.touch(model);
        assert!(temp.store.is_ready(model));
    }

    #[test]
    fn language_support() {
        let v3 = find("parakeet-tdt-v3").unwrap();
        assert!(v3.supports_language("auto"));
        assert!(v3.supports_language("de"));
        assert!(!v3.supports_language("hi"));
        assert!(find("large-v3-turbo").unwrap().supports_language("hi"));
        assert!(!find("small-en").unwrap().supports_language("fr"));
    }

    #[test]
    fn parakeet_assets_live_in_one_folder() {
        let store = ModelStore::new(PathBuf::from("/models"));
        let assets = store.assets(find("parakeet-tdt-v2").unwrap(), true);
        assert_eq!(assets.len(), PARAKEET_INT8_FILES.len());
        assert!(
            assets
                .iter()
                .all(|a| a.dest.starts_with("/models/parakeet-tdt-0.6b-v2-int8"))
        );
        assert!(
            assets[0]
                .url
                .starts_with("https://huggingface.co/istupakov/parakeet-tdt-0.6b-v2-onnx/")
        );
    }

    /// A fresh models directory under the system temp dir, removed on drop.
    struct TempStore {
        store: ModelStore,
        root: PathBuf,
    }

    impl TempStore {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("wordflow-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&root).unwrap();
            Self {
                store: ModelStore::new(root.clone()),
                root,
            }
        }

        fn touch(&self, model: &ModelInfo) {
            let path = self.store.dest(model);
            match model.engine {
                EngineKind::Whisper | EngineKind::Cohere | EngineKind::Llama => {
                    std::fs::write(path, b"ggml").unwrap()
                }
                EngineKind::Parakeet | EngineKind::Granite => {
                    std::fs::create_dir_all(&path).unwrap();
                    for file in folder_files(model) {
                        std::fs::write(path.join(file), b"model").unwrap();
                    }
                }
            }
        }
    }

    impl Drop for TempStore {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn whisper_assets_add_the_encoder_only_when_asked_and_supported() {
        let store = ModelStore::new(PathBuf::from("/models"));
        let model = find("base").unwrap();

        let plain = store.assets(model, false);
        assert_eq!(plain.len(), 1);
        assert_eq!(plain[0].dest, PathBuf::from("/models/ggml-base.bin"));
        assert_eq!(plain[0].url, format!("{WHISPER_BASE_URL}/ggml-base.bin"));
        assert!(!plain[0].zipped);

        let accelerated = store.assets(model, true);
        if platform::NEURAL_ENGINE {
            assert_eq!(accelerated.len(), 2);
            let encoder = &accelerated[1];
            assert!(encoder.zipped);
            assert_eq!(
                encoder.dest,
                PathBuf::from("/models/ggml-base-encoder.mlmodelc")
            );
            assert!(encoder.url.ends_with("/ggml-base-encoder.mlmodelc.zip"));
        } else {
            assert_eq!(accelerated.len(), 1);
        }
    }

    #[test]
    fn statuses_include_small_encoders_in_the_download_size() {
        let store = ModelStore::new(PathBuf::from("/nonexistent/models"));
        let statuses = store.statuses();
        assert_eq!(statuses.len(), available().count());
        let size = |id: &str| {
            statuses
                .iter()
                .find(|s| s.info.id == id)
                .unwrap()
                .download_mb
        };
        let small = if platform::NEURAL_ENGINE {
            142 + 36
        } else {
            142
        };
        assert_eq!(size("base"), small);
        // Turbo's 1.1 GB encoder is an optional extra.
        assert_eq!(size("large-v3-turbo"), 1624);
        assert!(statuses.iter().all(|s| !s.downloaded && !s.downloading));
    }

    #[test]
    fn granite_downloads_its_model_and_projector_into_one_folder() {
        // Not `find`: Granite is only available where the helper is built.
        let model = CATALOG
            .iter()
            .find(|m| m.engine == EngineKind::Granite)
            .unwrap();
        let temp = TempStore::new();
        let assets = temp.store.assets(model, true);
        assert_eq!(assets.len(), GRANITE_FILES.len());
        assert!(
            assets
                .iter()
                .all(|a| a.dest.starts_with(temp.store.path(model)))
        );
        assert_eq!(
            assets[1].url,
            "https://huggingface.co/ibm-granite/granite-speech-4.1-2b-GGUF/resolve/main/mmproj-model-f16.gguf"
        );

        temp.touch(model);
        assert!(temp.store.is_ready(model));
        std::fs::remove_file(temp.store.path(model).join(GRANITE_FILES[1])).unwrap();
        assert!(!temp.store.is_ready(model));
    }

    #[test]
    fn parakeet_is_ready_only_with_every_file() {
        let temp = TempStore::new();
        let model = find("parakeet-tdt-v3").unwrap();
        assert!(!temp.store.is_downloaded(model.id));
        temp.touch(model);
        assert!(temp.store.is_downloaded(model.id));
        std::fs::remove_file(temp.store.path(model).join(folder_files(model)[1])).unwrap();
        assert!(!temp.store.is_downloaded(model.id));
        assert!(!temp.store.is_downloaded("no-such-model"));
    }

    #[test]
    fn parakeet_v3_downloads_the_full_precision_export() {
        let store = ModelStore::new(PathBuf::from("/models"));
        let assets = store.assets(find("parakeet-tdt-v3").unwrap(), true);
        let urls: Vec<&str> = assets.iter().map(|a| a.url.as_str()).collect();
        assert!(urls.contains(
            &"https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx/resolve/main/encoder-model.onnx.data"
        ));
        assert!(!urls.iter().any(|url| url.contains("int8")));
        assert!(
            assets
                .iter()
                .all(|a| a.dest.starts_with("/models/parakeet-tdt-0.6b-v3/"))
        );
    }

    #[test]
    fn parakeet_v3_runs_from_its_int8_export_until_replaced() {
        let temp = TempStore::new();
        let model = find("parakeet-tdt-v3").unwrap();
        let int8 = temp.root.join(PARAKEET_V3_INT8);
        std::fs::create_dir_all(&int8).unwrap();
        for file in PARAKEET_INT8_FILES {
            std::fs::write(int8.join(file), b"model").unwrap();
        }
        assert!(temp.store.is_downloaded(model.id));
        assert_eq!(temp.store.path(model), int8);
        assert_eq!(temp.store.outdated()[0].id, model.id);
        // Not removed while it's all there is.
        temp.store.remove_outdated(model).unwrap();
        assert!(int8.is_dir());

        temp.touch(model);
        assert_eq!(temp.store.path(model), temp.root.join(model.file));
        assert!(temp.store.outdated().is_empty());
        temp.store.remove_outdated(model).unwrap();
        assert!(!int8.exists());
        assert!(temp.store.is_downloaded(model.id));
    }

    #[test]
    fn deleting_parakeet_v3_removes_its_int8_export_too() {
        let temp = TempStore::new();
        let model = find("parakeet-tdt-v3").unwrap();
        let int8 = temp.root.join(PARAKEET_V3_INT8);
        std::fs::create_dir_all(&int8).unwrap();
        for file in PARAKEET_INT8_FILES {
            std::fs::write(int8.join(file), b"model").unwrap();
        }
        temp.store.delete(model.id).unwrap();
        assert!(!int8.exists());
        assert!(!temp.store.is_downloaded(model.id));
    }

    #[test]
    fn cleanup_models_install_and_delete_like_speech_models() {
        let temp = TempStore::new();
        let model = find_cleanup("qwen2.5-1.5b").unwrap();
        assert!(!temp.store.is_downloaded(model.id));
        temp.touch(model);
        assert!(temp.store.is_downloaded(model.id));
        assert!(temp.store.cleanup_statuses()[0].downloaded);
        temp.store.delete(model.id).unwrap();
        assert!(!temp.store.is_downloaded(model.id));
    }

    #[test]
    fn delete_keeps_an_encoder_another_model_still_uses() {
        let temp = TempStore::new();
        let turbo = find("large-v3-turbo").unwrap();
        let compressed = find("large-v3-turbo-q5").unwrap();
        temp.touch(turbo);
        temp.touch(compressed);
        let encoder = temp.store.coreml_path(turbo);
        if let Some(encoder) = &encoder {
            std::fs::create_dir_all(encoder).unwrap();
            assert_eq!(temp.store.accelerator(turbo), Accelerator::Installed);
        }

        temp.store.delete(turbo.id).unwrap();
        assert!(!temp.store.is_downloaded(turbo.id));
        if let Some(encoder) = &encoder {
            assert!(encoder.is_dir(), "still used by the compressed model");
        }

        temp.store.delete(compressed.id).unwrap();
        if let Some(encoder) = &encoder {
            assert!(!encoder.exists());
        }
        // Deleting something that isn't installed is fine; unknown ids aren't.
        temp.store.delete(compressed.id).unwrap();
        assert!(temp.store.delete("no-such-model").is_err());
    }

    #[test]
    fn download_of_an_installed_model_needs_no_network_and_clears_its_entry() {
        let temp = TempStore::new();
        let model = find("tiny").unwrap();
        temp.touch(model);

        let result = tauri::async_runtime::block_on(temp.store.download(
            model.id,
            Some(false),
            |_| panic!("nothing to report"),
        ));
        assert_eq!(result, Ok(()));
        assert!(temp.store.active().is_empty());

        let unknown =
            tauri::async_runtime::block_on(temp.store.download("no-such-model", None, |_| {}));
        assert!(unknown.is_err());
    }

    #[test]
    fn a_second_download_of_the_same_model_is_refused() {
        let temp = TempStore::new();
        let flag = Arc::new(AtomicBool::new(false));
        temp.store.active().insert("tiny".into(), flag.clone());

        let result = tauri::async_runtime::block_on(temp.store.download("tiny", None, |_| {}));
        assert_eq!(result, Err("This model is already downloading".into()));
        // The refused attempt must not clear the running download's entry.
        assert!(temp.store.active().contains_key("tiny"));

        temp.store.cancel("tiny");
        assert!(flag.load(Ordering::Relaxed));
    }

    #[test]
    fn active_entry_is_removed_when_a_download_is_dropped() {
        let store = ModelStore::new(PathBuf::from("/models"));
        store
            .active()
            .insert("tiny".into(), Arc::new(AtomicBool::new(false)));
        drop(ActiveDownload {
            store: &store,
            id: "tiny",
        });
        assert!(store.active().is_empty());
    }

    #[test]
    fn temporary_names_extend_the_file_name() {
        assert_eq!(
            with_suffix(Path::new("/m/ggml-base.bin"), ".base.part"),
            PathBuf::from("/m/ggml-base.bin.base.part")
        );
        assert_eq!(
            with_suffix(Path::new("/m/enc.mlmodelc"), ".tiny.extracting"),
            PathBuf::from("/m/enc.mlmodelc.tiny.extracting")
        );
    }
}
