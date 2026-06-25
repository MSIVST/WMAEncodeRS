# WMAEncodeRS

A command-line **Windows Media Audio encoder** for Windows — a Rust port of
lvqcl's [WMAEncode](https://hydrogenaud.io/index.php/topic,90519.0.html), extended
to also emit **xWMA** (the RIFF format used by XAudio2 in games, à la Microsoft's
`xWMAEncode`). It turns WAV / raw PCM into fully-working `.wma` or `.xwma` using the
**built-in Windows Media Format runtime** (`wmvcore.dll`) — the same encoder Windows
itself uses — so output is maximally compatible and DRM-free. It is **bidirectional**:
a `.wma` input is decoded back to WAV.

WAV/PCM -> WMA via the built-in Windows Media Format SDK (wmvcore).
Supports **WMA Standard, Professional, Lossless, and Voice** in CBR / VBR / two-pass
modes, with tagging, raw-PCM input, stdin input, stdout piping, and **`.xwma`
output**.

## Highlights

- **Memory-safe at the boundary.** All `unsafe` is confined to `src/encoder.rs`
  and `src/xwma.rs` (the COM/FFI boundary); the crate root sets
  `#![deny(unsafe_code)]`, so every other module is *compiler-guaranteed*
  unsafe-free. (Calling the Windows Media SDK requires `unsafe`; it can only be
  isolated and audited, not removed.)
- **Bug fixes vs. the original C++:** tag strings include the UTF-16 NUL
  terminator (`WMT_TYPE_STRING` length); 64-bit WAV offset/seek (two-pass on
  files > 2 GB); broken-pipe-safe stdout (`--print-formats | head` won't panic).
- **xWMA output** with an accurate `dpds` seek table (total length exact; seek
  points sub-millisecond), validated by round-tripping through Microsoft's
  `xwmaencode.exe`.
- **Unicode-safe.** Non-ASCII filenames and tags (incl. CJK) are handled without
  panic or mojibake; the console output code page is set to UTF-8 at startup.
- **Bidirectional.** Encodes WAV→WMA/xWMA and decodes WMA→WAV and xWMA→WAV.

## Build

Requires the Rust toolchain (`x86_64-pc-windows-msvc`) and a normal Windows install
(the Windows Media runtime). No external libraries to link — the `windows` crate
binds `wmvcore.dll` directly.

```sh
cargo build --release
# -> target/release/WMAEncodeRS.exe
```

A prebuilt x86-64 binary is committed at [`dist/WMAEncodeRS.exe`](dist/).

## Usage

```
WMAEncodeRS <input> [output] [options]
```

- `<input>`  — WAV PCM file, or `-` for stdin
- `[output]` — output file; `.xwma` extension (or `--xwma`) selects xWMA; `-`
  streams the result to stdout; omitted derives `<input>.wma`

```sh
WMAEncodeRS song.wav                      # -> song.wma, WMA Standard CBR 128k
WMAEncodeRS song.wav out.wma -q 75        # VBR quality 75
WMAEncodeRS song.wav out.wma -c pro -b 192
WMAEncodeRS song.wav out.wma -c lossless
WMAEncodeRS song.wav out.wma -m cbr2pass -b 96
WMAEncodeRS song.wav sfx.xwma -b 48       # xWMA for XAudio2 (48 kbps)
WMAEncodeRS song.wma song.wav             # decode WMA -> WAV (bidirectional)
WMAEncodeRS song.wav out.wma -v           # verbose: print format details
```

### Decoding (WMA / xWMA → WAV)

A `.wma` or `.xwma` input is decoded to a PCM WAV (output `.wav`, or derived if
omitted):

```sh
WMAEncodeRS music.wma music.wav
WMAEncodeRS sfx.xwma  sfx.wav
```

`.wma` decodes directly via the Windows Media reader; `.xwma` is decoded by
reconstructing an ASF from its packets, then decoding that — output is ~99.9%
identical to Microsoft's `xwmaencode` decoder (sub-LSB boundary differences).
(Decoded length may exceed the original — WMA adds encoder-delay padding.)

### xWMA (XAudio2) output

`.xwma` output (or `--xwma`) produces a RIFF/XWMA file: WMA2 (Standard) CBR with a
`dpds` seek table — the format XAudio2 plays directly. It is always WMA2/CBR;
supported bitrates are 20, 32, 48, 64, 96, 160, 192 kbps (default 48). This
reimplements **both directions** of Microsoft's `xWMAEncode` natively in Rust
(no temp tools, no DirectX SDK): PCM→xWMA, and xWMA→WAV (see Decoding above).

### Piping (Foobar2000 and friends)

WMA/ASF can't truly stream to a pipe (the muxer must seek back to patch header
sizes), so when the output is `-` the result is encoded to a temp file and then
streamed to stdout. WAV-on-stdin is fully supported — the model Foobar2000's
converter uses:

```sh
cat song.wav | WMAEncodeRS -s - out.wma          # WAV in via stdin
cat song.wav | WMAEncodeRS -s - -  > out.wma     # WAV in, WMA out via stdout
```

### Options

```
--quality <n>, -q <n>   VBR quality (10,25,50,75,90,98)
--bitrate <n>, -b <n>   bitrate in kbps (default 128; xWMA default 48)
--codec, -c             standard|std (default), professional|pro, lossless|lsl, voice
--mode,  -m             cbr (default), cbr2pass, vbr, vbr2pass
--xwma                  emit xWMA (RIFF/XWMA for XAudio2); also auto-on for .xwma
--out-samplerate n      target sample rate
--out-channels n        target channel count
--out-bitdepth n        target bit depth
--ignorelength, -i      ignore the length in the WAV header
--bufferstdin           buffer stdin for two-pass
--raw                   headerless raw PCM input
--raw-samplerate / --raw-channels / --raw-bitdepth
--priority, --nice      run at idle priority
--verbose, -v           print format details to stderr
--silent, -s            suppress progress
--print-formats         list every codec/format the system supports
--help, -h              full help; --longhelp  extended help with examples
Tagging: --title --tracknumber --artist --album --year --genre
         --composer --albumartist --discnumber --comment  --tag name=value
```

## Notes on WMA behavior

Encoding goes through the Microsoft encoder, so output behaves exactly like
Windows-produced WMA. A few inherent codec/container traits are *by design* and not
controllable by any front-end: CBR leaky-bucket bandwidth limiting (use VBR/2-pass
to avoid it), WMA Pro being undecodable on very old players (Standard is the
default), fixed-size ASF packet padding, and ASF's fixed header overhead on very
short files. This tool produces **unprotected (DRM-free)** files, handles the
codec's bitrate↔sample-rate format matrix gracefully, and writes correct UTF-16
tags.

## License

MIT. Original work © 2011 lvqcl; Rust port retains the same license — see
[`LICENSE`](LICENSE).
