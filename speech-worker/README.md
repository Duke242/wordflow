# wordflow-speech

The helper program behind the Cohere Transcribe speech models. When one of them is the speech model, WordFlow starts it and sends it each recording. It runs GGUF models with [transcribe.cpp](https://github.com/handy-computer/transcribe.cpp).

## Why it's a separate program

The app contains whisper.cpp, and the cleanup helper ([`cleanup-worker/`](../cleanup-worker/README.md)) contains llama.cpp. transcribe.cpp bundles its own copy of ggml, the library underneath all three, and the copies are different versions. Linked into one binary, the linker keeps one copy's symbols and drops the others' without an error. In a separate process each has its own ggml, and a model that crashes or hangs doesn't take dictation down with it.

## How the app talks to it

One JSON object per line, on stdin and stdout:

```
→ {"model": "/path/model.gguf", "audio": "…", "language": "en"}
← {"text": "…"}
← {"error": "…"}
```

`audio` is base64 of 16 kHz mono little-endian f32 samples. `language` is one of the model's codes; without it the model detects the language. A request without `audio` only loads the model.

Timeouts, cutting long recordings into parts and skipping silence are in `src-tauri/src/engine/cohere.rs`, and starting and stopping the helper in `src-tauri/src/helper.rs`. This program only runs the model.

Set `WORDFLOW_SPEECH_LOGS=1` to see transcribe.cpp's own logs on stderr.

## Building

```sh
cargo build --release
```

It needs CMake and a C++ compiler, like the app itself. While developing, `npm run app` finds the helper in `target/release` (or `target/debug`). For installers, `npm run worker:build` copies it to `src-tauri/binaries/` under the name Tauri expects, and `src-tauri/tauri.cleanup.conf.json` adds it to the bundle, next to the app's own executable. CI does the same before building each installer.

On Apple Silicon it uses Metal. Elsewhere it runs on the CPU.
