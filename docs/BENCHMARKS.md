# CanvasForge Benchmarks (Agent G)

> Every number below was measured on the machine described in §0 on
> 2026-10-12. Nothing is estimated or fabricated. Each figure states how
> it was obtained. Stroke-level latency with real tablet hardware was
> **not** measured (no automation available) — see §4.

## 0. Environment

| Item | Value (how obtained) |
|---|---|
| OS | Microsoft Windows 11 Home, version 10.0.22631, build 22631, 64-bit (`Get-CimInstance Win32_OperatingSystem`) |
| CPU | `Intel64 Family 6 Model 85 Stepping 4, GenuineIntel`, Arch `AMD64`, 16 logical processors (`$env:PROCESSOR_*`, `Win32_ComputerSystem`) |
| RAM | 68 374 478 848 bytes ≈ 63.7 GiB (`Get-CimInstance Win32_ComputerSystem`) |
| Toolchain | `rustc 1.99.0 (b940084d7 2026-09-28)`, `cargo 1.99.0 (5f94df478 2026-08-27)` (`rustc --version`, `cargo --version`) |
| Crate | `canvasforge 0.1.0`, single binary crate (`Cargo.toml`); release profile: `opt-level=3`, `lto="thin"`, `codegen-units=16`, `strip=true` |

## 1. Correctness gate: `cargo test`

Method: `cargo test` (debug) and `cargo test --release`, run in
`C:\Users\aapo_\Downloads\drawing app` with `$env:USERPROFILE\.cargo\bin`
on PATH. Harness line `test result: ok. 28 passed; 0 failed`.

| Profile | Result | Harness-reported test exec | Wall time (how obtained) |
|---|---|---|---|
| debug | **28 passed, 0 failed**, exit 0 | `finished in 0.02s` (libtest output) | 5.86 s first (incremental) run via `Measure-Command { cargo test }`; 0.73 s warm re-run via `Measure-Command { cargo test --locked }` (compile cached, dominated by 0.60 s check + 0.02 s exec) |
| release | **28 passed, 0 failed**, exit 0 | `finished in 0.02s` (libtest output) | 23.21 s via `Measure-Command { cargo test --release --locked }` with warm release deps (mostly test-harness codegen/LTO) |

## 2. Build times and artifact sizes

Method: `Measure-Command { cargo build [--release] --locked }` (warm
incremental for debug; full codegen for release); sizes via
`Get-Item target\*\canvasforge.exe` (`Length / 1MB`).

| Artifact | Wall time | Size |
|---|---|---|
| `cargo build` (debug, warm/incremental) | 0.62 s | `target\debug\canvasforge.exe` = **49.01 MiB** |
| `cargo build --release` (cold release codegen) | **141.43 s** | `target\release\canvasforge.exe` = **15.84 MiB** |
| debug test harness | — (part of §1) | `target\debug\deps\canvasforge-*.exe` = 9.38 MiB |

## 3. Synthetic compositing probe (NOT app code)

Because `src/` is owned by the main agent, no in-app instrumentation was
added. Instead a std-only synthetic loop with the same arithmetic shape
as a straight-alpha RGBA "over" pass was compiled with `rustc -O`
(source: `C:\Users\aapo_\AppData\Local\Temp\opencode\synth_comp_bench.rs`,
checksum-guarded against dead-code elimination) and run twice:

| Run | ms per 1080p (1920×1080) over-pass | Throughput |
|---|---|---|
| 1 | 5.71 ms (40 passes, 228.3 ms total) | 363.3 MPix/s |
| 2 | 6.00 ms (40 passes, 239.9 ms total) | 345.8 MPix/s |

Interpretation (explicitly approximate): one full-screen 1080p
blend pass costs ~6 ms of CPU on this machine in unvectorized scalar
code, i.e. comfortably within a 16.7 ms frame budget for a handful of
layers; the real `Document::composite` also pays blend-mode branches and
egui/gpu upload, which this probe does **not** include.

## 4. What was NOT measured, and how to measure it

- Real stroke latency (pointer event → dab → composite → present) needs a
  tablet + human or a synthetic event injector; neither exists in CI.
- Proposed plan: add an opt-in frame-time overlay (avg/p95 composite ms
  + present ms) behind a debug flag, plus a scripted
  "replay N strokes and time composite" subcommand that runs headless;
  record numbers on fixed hardware before/after perf work.

## 5. Lint/format status (for the record)

- `cargo fmt --check`: exit 0, no diff — clean.
- `cargo clippy --all-targets`: exit 0; 12 warnings on the bin target
  (11 on test, 9 duplicates): one `unused_imports`
  (`src/formats.rs:263`), one `clippy::too_many_arguments`
  (`build_dabs`, 8/7, `src/brush.rs:309`), remainder `dead_code`
  (planned-API surface: `BrushTool::name`, `TILE_SIZE`,
  `IRect::contains/inflated`, `Layer::meta/apply_meta/pixel/thumbnail`,
  `LayerMeta`, `Document::get_rect`, `UndoStack::with_limit/set_limit/is_empty`,
  `input::{DeviceKind, PointerSample}`). Left for the owning agent.
