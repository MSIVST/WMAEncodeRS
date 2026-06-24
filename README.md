# WMAEncodeRS

A command-line **Windows Media Audio (WMA) encoder** for Windows — a Rust port of
lvqcl's [WMAEncode](https://hydrogenaud.io/index.php/topic,90519.0.html). It turns
WAV (or raw PCM) into fully-working `.wma` files using the **built-in Windows Media
Format runtime** (`wmvcore.dll`) — the same encoder Windows itself uses — so output
is maximally compatible and DRM-free.

WAV/PCM -> WMA via the built-in Windows Media Format SDK (wmvcore). 
Supports **WMA Standard, Professional, Lossless, and Voice**, in CBR / VBR /
two-pass modes, with tagging, raw-PCM input, stdin input, and stdout piping.

## Why this port

The original C++ tool is faithfully reproduced, with bugs fixed and the codebase
made memory-safe at the boundary:

- **All `unsafe` is confined to one file** (`src/encoder.rs`, the COM/FFI boundary).
  The crate root sets `#![deny(unsafe_code)]`, so every other module is
  *compiler-guaranteed* unsafe-free. (Calling the Windows Media SDK requires
  `unsafe`; it cannot be eliminated, only isolated and audited.)
- **Bug fixes vs. the original C++:**
  - Tag strings now include the UTF-16 NUL terminator (`WMT_TYPE_STRING` length);
    the original could truncate/corrupt the last character.
  - 64-bit WAV data offset / seek — two-pass encoding works on files > 2 GB.
  - Stdout is broken-pipe-safe (`--print-formats | head` no longer panics).

## Build

Requires the Rust toolchain (MSVC, `x86_64-pc-windows-msvc`) and a normal Windows
install (the Windows Media runtime). No external libraries to link — the `windows`
crate binds `wmvcore.dll` directly.

```sh
cargo build --release
# -> target/release/wmaencode.exe
```

### Optimized (AMD Zen 3) + legacy builds

The heavy lifting happens inside `wmvcore.dll`, so CPU tuning has little runtime
effect on this front-end — but two flavors are provided:

```powershell
# Legacy fallback: baseline x86-64, runs on any 64-bit Windows
$env:RUSTFLAGS = "-C target-cpu=x86-64";  cargo build --release
Copy-Item target/release/wmaencode.exe dist/wmaencode.exe

# Optimized for AMD Zen 3
$env:RUSTFLAGS = "-C target-cpu=znver3";  cargo build --release
Copy-Item target/release/wmaencode.exe dist/wmaencode-znver3.exe
```

Prebuilt copies live in [`dist/`](dist/): `wmaencode.exe` (legacy) and
`wmaencode-znver3.exe` (Zen 3).

## Usage

```
wmaencode <input> [output] [options]
```

- `<input>`  — WAV PCM file, or `-` for stdin
- `[output]` — output file; `-` streams the result to stdout; omitted derives
  `<input>.wma`

```sh
wmaencode song.wav                      # -> song.wma, WMA Standard CBR 128k
wmaencode song.wav out.wma -q 75        # VBR quality 75
wmaencode song.wav out.wma -c pro -b 192
wmaencode song.wav out.wma -c lossless
wmaencode in.wav out.wma -m cbr2pass -b 96
```

### Piping (Foobar2000 and friends)

WMA/ASF can't truly stream to a pipe (the muxer must seek back to patch header
sizes), so when the output is `-`, the file is encoded to a temp file and then
streamed to stdout. WAV-on-stdin is fully supported, which is the model
Foobar2000's converter uses:

```sh
cat song.wav | wmaencode -s - out.wma          # WAV in via stdin
cat song.wav | wmaencode -s - -  > out.wma     # WAV in, WMA out via stdout
```

### Options

```
--quality <n>, -q <n>   VBR quality (10,25,50,75,90,98)
--bitrate <n>, -b <n>   bitrate in kbps (default 128)
--codec, -c             standard|std (default), professional|pro, lossless|lsl, voice
--mode,  -m             cbr (default), cbr2pass, vbr, vbr2pass
--out-samplerate n      target sample rate
--out-channels n        target channel count
--out-bitdepth n        target bit depth
--ignorelength, -i      ignore the length in the WAV header
--bufferstdin           buffer stdin for two-pass
--raw                   headerless raw PCM input
--raw-samplerate / --raw-channels / --raw-bitdepth
--priority, --nice      run at idle priority
--silent, -s            suppress progress
--print-formats         list every codec/format the system supports
--help, -h              full help
Tagging: --title --tracknumber --artist --album --year --genre
         --composer --albumartist --discnumber --comment  --tag name=value
```

## Notes on WMA behavior

Because encoding goes through the Microsoft encoder, output behaves exactly like
Windows-produced WMA. A few inherent codec/container traits are *by design* and not
controllable by any front-end: CBR leaky-bucket bandwidth limiting (use VBR/2-pass
to avoid it), WMA Pro being undecodable on very old players (Standard is the
default), fixed-size ASF packet padding, and ASF's fixed header overhead on very
short files. This tool produces **unprotected (DRM-free)** files, handles the
codec's bitrate↔sample-rate format matrix gracefully, writes correct UTF-16 tags,
and lets Windows write the seek index.

## License

MIT. Original work © 2011 lvqcl; Rust port retains the same license — see
[`LICENSE`](LICENSE).
