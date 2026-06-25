# Fuzzing WMAEncodeRS

Coverage-guided fuzzing of the **untrusted-input parsers** with
[`cargo-fuzz`](https://github.com/rust-fuzz/cargo-fuzz) (libFuzzer). The parsers
are pure, `unsafe`-free Rust, so fuzzing targets panics, hangs, and
attacker-controlled allocations rather than memory corruption.

## Targets

| Target | Parses | Entry point |
|---|---|---|
| `wav_header` | WAV RIFF/`fmt`/`data` (incl. WAVEFORMATEXTENSIBLE) | `wav::WavReader::open_bytes` |
| `xwma_parse` | xWMA RIFF/XWMA `fmt`/`dpds`/`data` | `xwma_decode::parse_xwma` |
| `cli_parse` | command line (NUL-split args) | `params::Params::parse` |

## Prerequisites

```sh
rustup toolchain install nightly
cargo install cargo-fuzz
```

## Running (Windows / MSVC)

libFuzzer builds on `x86_64-pc-windows-msvc`, but the default (ASAN) build needs
the **ASAN runtime DLL on `PATH`** at run time, or the target exits with
`STATUS_DLL_NOT_FOUND` (`0xc0000135`). Add the MSVC tools dir, e.g.:

```sh
# PowerShell: $env:PATH += ";<VC>\Tools\MSVC\<ver>\bin\Hostx64\x64"
cargo +nightly fuzz run wav_header
cargo +nightly fuzz run xwma_parse
cargo +nightly fuzz run cli_parse
```

`--sanitizer none` does **not** link on MSVC (the `__start___sancov_*` section
symbols are an lld/ELF feature), so use the default ASAN build with the DLL on
PATH. On Linux/WSL no DLL juggling is needed.

Time-boxed run with a memory cap (recommended):

```sh
cargo +nightly fuzz run wav_header -- -max_total_time=60 -rss_limit_mb=2048
```

Seed each target's `corpus/<target>/` with a few valid files (a real `.wav`,
a real `.xwma`) for much faster coverage.

## Findings so far

Fuzzing `wav_header` found and fixed two robustness bugs (now covered by
regression tests in `src/wav.rs`):

1. **Divide-by-zero panic** on a `fmt ` chunk with `nChannels == 0`.
2. **Multi-GB allocation (OOM)** from a `fmt ` chunk declaring an absurd size.

`xwma_parse` and `cli_parse` ran clean (millions of executions, no crashes).
