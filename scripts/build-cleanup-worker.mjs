#!/usr/bin/env node
// Builds the helper programs and puts them where the installer build expects
// them, as src-tauri/binaries/<name>-<target>[.exe]:
//
// - wordflow-cleanup runs built-in cleanup models and Granite Speech (llama.cpp)
// - wordflow-speech runs Cohere Transcribe (transcribe.cpp)
//
//   npm run worker:build                                    this computer
//   npm run worker:build -- --target universal-apple-darwin Apple Silicon and Intel in one
//
// Then build installers with the helpers included:
//
//   npx tauri build --config src-tauri/tauri.cleanup.conf.json [--target …]
//
// `npm run app:build` does both for this computer. While developing, `npm run app`
// finds each helper in its own target folder, so `cargo build --release` in
// cleanup-worker/ and speech-worker/ is enough.

import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const desktop = join(dirname(fileURLToPath(import.meta.url)), "..");
const binaries = join(desktop, "src-tauri", "binaries");
/** Each helper's source folder and the name of its program. */
const HELPERS = [
  ["cleanup-worker", "wordflow-cleanup"],
  ["speech-worker", "wordflow-speech"],
];

const run = (command, args, cwd = desktop, env = process.env) =>
  execFileSync(command, args, { cwd, env, stdio: "inherit" });

/**
 * Off macOS, transcribe.cpp tunes itself to the CPU it's built on unless told
 * not to, and an installer built on a newer CPU would crash on an older one.
 * Without that, x86 builds need AVX2, like llama.cpp's. On macOS the crate
 * already builds for every Mac.
 */
function buildEnv(triple) {
  if (triple.includes("apple") || process.env.TRANSCRIBE_CMAKE_ARGS) return process.env;
  return { ...process.env, TRANSCRIBE_CMAKE_ARGS: "-DGGML_NATIVE=OFF" };
}

const args = process.argv.slice(2);
const targetIndex = args.indexOf("--target");
const hostTarget = () =>
  execFileSync("rustc", ["-vV"], { encoding: "utf8" })
    .split("\n")
    .find((line) => line.startsWith("host: "))
    .slice("host: ".length)
    .trim();
const target = targetIndex >= 0 ? args[targetIndex + 1] : hostTarget();
if (!target) {
  console.error("build-cleanup-worker: --target needs a value");
  process.exit(1);
}

/** Builds a helper for one Rust target and copies the binary into src-tauri/binaries. */
function build(folder, name, triple) {
  const worker = join(desktop, folder);
  run("cargo", ["build", "--release", "--locked", "--target", triple], worker, buildEnv(triple));
  const exe = triple.includes("windows") ? ".exe" : "";
  const dest = join(binaries, `${name}-${triple}${exe}`);
  copyFileSync(join(worker, "target", triple, "release", `${name}${exe}`), dest);
  console.log(`build-cleanup-worker: ${dest}`);
  return dest;
}

mkdirSync(binaries, { recursive: true });
for (const [folder, name] of HELPERS) {
  if (target === "universal-apple-darwin") {
    // A universal app is compiled once per architecture, and each pass looks for
    // its own helper; the bundle then takes the universal one.
    const parts = ["aarch64-apple-darwin", "x86_64-apple-darwin"].map((triple) => build(folder, name, triple));
    const universal = join(binaries, `${name}-universal-apple-darwin`);
    run("lipo", ["-create", "-output", universal, ...parts]);
    console.log(`build-cleanup-worker: ${universal}`);
  } else {
    build(folder, name, target);
  }
}
