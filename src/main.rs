// wmaencode: command-line interface to the Windows Media Audio encoder.
// Rust port of lvqcl's WMAEncode. Mirrors enc_wma.cpp.
//
// All `unsafe` is confined to the encoder module (the COM/FFI boundary); the
// rest of the crate is unsafe-free and the compiler enforces it here:
#![deny(unsafe_code)]

use std::io::Write as _;

use wmaencoders::encoder::{Wformat, WmaCodec, WmaEncoder};
use wmaencoders::params::{Codec, Mode, Params};
use wmaencoders::util::{
    AppError, Progress, Result, ERROR_CANNOT_OPEN_OUTFILE, ERROR_INCORRECT_ARGS,
    ERROR_INSUFFICIENT_ARGS, SUCCESS,
};
use wmaencoders::wav::{WavReader, STDIN_NAME};
use wmaencoders::{decode, encoder, xwma, xwma_decode};
mod codec_tool;
use codec_tool::{path_text, StagedOutput};
mod wmav1;
#[cfg(feature = "xma")]
use wmaencoders::{xma2, xma2_decode};
#[cfg(feature = "xma")]
mod xma2_tool;

fn has_extension(path: &str, extension: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|value| value.eq_ignore_ascii_case(extension))
}

/// Write to stdout, silently tolerating a closed pipe (e.g. `... | head`).
fn emit(s: &str) {
    let _ = std::io::stdout().write_all(s.as_bytes());
}

const PROGRAM: &str = "WMAEncodeRS";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const VBR_QUALITIES: [i32; 6] = [10, 25, 50, 75, 90, 98];

fn main() -> std::process::ExitCode {
    let code = real_main();
    std::process::ExitCode::from((code & 0xFF) as u8)
}

fn real_main() -> i32 {
    encoder::set_console_utf8(); // render UTF-8 text correctly, avoid mojibake
    let _com = match encoder::initialize_com() {
        Ok(g) => g,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "{e}");
            return e.code;
        }
    };
    match run() {
        Ok(c) => c,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "{e}");
            e.code
        }
    }
    // `_com` drops here, after `run` has dropped the encoder -> CoUninitialize.
}

fn run() -> Result<i32> {
    // args_os + lossy conversion: never panics on non-Unicode arguments
    // (valid Unicode, incl. CJK filenames/tags, round-trips losslessly).
    let argv: Vec<String> = std::env::args_os()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    if argv.len() == 1 {
        print_usage(&argv[0]);
        return Ok(ERROR_INSUFFICIENT_ARGS);
    }

    let mut par = Params::parse(&argv)?;

    if par.long_help {
        print_long_help(&argv[0]);
        return Ok(SUCCESS);
    }
    if par.help {
        print_help(&argv[0]);
        return Ok(SUCCESS);
    }
    if par.print_formats {
        WmaEncoder::print_formats()?;
        return Ok(SUCCESS);
    }
    if par.priority {
        encoder::set_idle_priority();
    }

    if par.xwma && !par.dest_explicit {
        if let Some(dest) = &mut par.dest_name {
            *dest = std::path::Path::new(dest)
                .with_extension("xwma")
                .to_string_lossy()
                .into_owned();
        }
    }

    let source = par.source_name.as_deref().unwrap_or_default();
    let dest = par.dest_name.as_deref().unwrap_or_default();
    if source != STDIN_NAME
        && dest != STDIN_NAME
        && std::fs::canonicalize(source)
            .ok()
            .zip(std::fs::canonicalize(dest).ok())
            .is_some_and(|(source, dest)| source == dest)
    {
        return Err(AppError::new(
            "Input and output must be different files",
            ERROR_INCORRECT_ARGS,
        ));
    }
    let xma_input = has_extension(source, "xma");
    let xma_output = has_extension(dest, "xma");
    #[cfg(not(feature = "xma"))]
    if xma_input || xma_output {
        return Err(AppError::new(
            "XMA2 support requires a build with --features xma",
            ERROR_INCORRECT_ARGS,
        ));
    }

    #[cfg(feature = "xma")]
    let has_xma2_encode_options = par.xma2_encode != Default::default();
    #[cfg(feature = "xma")]
    if xma_input
        || xma_output
        || par.xma2_tool.is_some()
        || par.xma2_ffmpeg.is_some()
        || par.xma2_stream_channels.is_some()
        || has_xma2_encode_options
    {
        if xma_input
            && !par.dest_explicit
            && par.xma2_tool.is_none()
            && par.xma2_ffmpeg.is_none()
            && par.xma2_stream_channels.is_none()
            && !has_xma2_encode_options
        {
            let file = xma2::Xma2File::open(source)?;
            emit(&file.report(par.verbose));
            emit(&xma2_decode::envelope_report(&file, par.verbose));
            return Ok(SUCCESS);
        }
        let encode = has_extension(source, "wav") && xma_output;
        let decode = xma_input && has_extension(dest, "wav");
        if !par.dest_explicit || !(encode || decode) {
            return Err(AppError::new(
                "XMA2 conversion requires explicit .wav and .xma file paths",
                ERROR_INCORRECT_ARGS,
            ));
        }
        if encode && (par.xma2_ffmpeg.is_some() || par.xma2_stream_channels.is_some()) {
            return Err(AppError::new(
                "--xma2-ffmpeg and --xma2-stream-channels are only available when decoding XMA2",
                ERROR_INCORRECT_ARGS,
            ));
        }
        if !encode && has_xma2_encode_options {
            return Err(AppError::new(
                "XMA2 encoding options require WAV input and .xma output",
                ERROR_INCORRECT_ARGS,
            ));
        }
        if par.xma2_encode.loop_whole_file && par.xma2_encode.use_loop_points {
            return Err(AppError::new(
                "--xma2-loop-whole-file and --xma2-use-loop-points are mutually exclusive",
                ERROR_INCORRECT_ARGS,
            ));
        }
        if par
            .xma2_encode
            .pcm_output
            .as_deref()
            .is_some_and(|path| !has_extension(path, "wav"))
        {
            return Err(AppError::new(
                "--xma2-pcm-output requires a .wav path",
                ERROR_INCORRECT_ARGS,
            ));
        }
        if par.xwma
            || par.raw_input
            || par.ignorelength
            || par.codec != Codec::Undef
            || par.mode != Mode::Undef
            || par.bitrate != -1
            || par.quality != -1
            || par.out_samplerate != 0
            || par.out_channels != 0
            || par.out_bitdepth != 0
            || !par.tags.is_empty()
        {
            return Err(AppError::new(
                "XMA2 conversion requires XMA2-specific options",
                ERROR_INCORRECT_ARGS,
            ));
        }
        let tool = par.xma2_tool.as_deref().ok_or_else(|| {
            AppError::new(
                "XMA2 conversion requires --xma2-tool <path-to-xma2encode.exe>",
                ERROR_INCORRECT_ARGS,
            )
        })?;
        if encode {
            xma2_tool::encode(
                tool,
                source,
                dest,
                &par.xma2_encode,
                par.verbose,
                par.silent,
            )?;
        } else {
            xma2_tool::decode(
                tool,
                par.xma2_ffmpeg.as_deref(),
                par.xma2_stream_channels.as_deref(),
                source,
                dest,
            )?;
        }
        return Ok(SUCCESS);
    }

    if par.codec == Codec::Wma1 {
        if !has_extension(source, "wav") || !has_extension(dest, "wma") {
            return Err(AppError::new(
                "WMA1 encoding requires --codec wmav1, WAV input, and .wma output",
                ERROR_INCORRECT_ARGS,
            ));
        }
        if par.xwma
            || par.raw_input
            || par.ignorelength
            || par.bufferstdin
            || par.blocksize != 0
            || !matches!(par.mode, Mode::Undef | Mode::Cbr)
            || par.quality != -1
            || par.out_samplerate != 0
            || par.out_channels != 0
            || par.out_bitdepth != 0
            || !par.tags.is_empty()
        {
            return Err(AppError::new(
                "WMA1 uses CBR and keeps the input sample rate and channel count. Set the bitrate with -b",
                ERROR_INCORRECT_ARGS,
            ));
        }
        let bitrate = if par.bitrate == -1 { 96 } else { par.bitrate };
        if !(24..=320).contains(&bitrate) {
            return Err(AppError::new(
                "WMA1 bitrate must be 24–320 kbps",
                ERROR_INCORRECT_ARGS,
            ));
        }
        wmav1::encode(source, dest, bitrate)?;
        if par.verbose && !par.silent {
            let _ = writeln!(std::io::stderr(), "WMA1, {bitrate} kbps CBR");
        }
        return Ok(SUCCESS);
    }

    // Decode mode (bidirectional): .wma/.xwma input is decoded to WAV.
    if let Some(src) = par.source_name.clone() {
        let low = src.to_lowercase();
        if low.ends_with(".wma") || low.ends_with(".xwma") {
            let out = if par.dest_explicit {
                par.dest_name.clone().unwrap_or_default()
            } else {
                let base = src.rfind('.').map(|d| &src[..d]).unwrap_or(&src);
                format!("{base}.wav")
            };
            if par.verbose {
                let _ = writeln!(std::io::stderr(), "decoding {src} -> {out}");
            }
            let output = if out == STDIN_NAME {
                StagedOutput::for_stdout("output.wav")?
            } else {
                StagedOutput::new(&out, "output.wav")?
            };
            let staged_path = path_text(output.path())?;
            if low.ends_with(".xwma") {
                xwma_decode::xwma_to_wav(&src, staged_path, par.verbose)?;
            } else {
                decode::wma_to_wav(&src, staged_path, par.verbose)?;
            }
            if out == STDIN_NAME {
                copy_to_stdout(output.path())?;
            } else {
                output.publish()?;
            }
            return Ok(SUCCESS);
        }
    }

    let (source_name, dest_name) = match (&par.source_name, &par.dest_name) {
        (Some(s), Some(d)) => (s.clone(), d.clone()),
        _ => {
            print_usage(&argv[0]);
            return Ok(ERROR_INSUFFICIENT_ARGS);
        }
    };
    let input_stdin = source_name == STDIN_NAME;
    let output_to_stdout = dest_name == STDIN_NAME;

    // xWMA output (RIFF/XWMA for XAudio2): requested via --xwma or a .xwma name.
    // It is always WMA2 (Standard) CBR; default 48 kbps.
    let xwma_out = par.xwma || (!output_to_stdout && dest_name.to_lowercase().ends_with(".xwma"));
    if xwma_out {
        if !matches!(par.codec, Codec::Standard | Codec::Undef)
            || !matches!(par.mode, Mode::Cbr | Mode::Undef)
            || par.quality != -1
            || !par.tags.is_empty()
        {
            return Err(AppError::new(
                "xWMA uses WMA2 CBR. Set the bitrate with -b. Tags and VBR are unavailable",
                ERROR_INCORRECT_ARGS,
            ));
        }
        par.codec = Codec::Standard;
        par.mode = Mode::Cbr;
        if par.bitrate == -1 {
            par.bitrate = 48;
        } else if par.bitrate <= 0 {
            return Err(AppError::new(
                "Set a positive xWMA bitrate in kbps",
                ERROR_INCORRECT_ARGS,
            ));
        }
    }

    let (codec, is_vbr, num_passes, qb) = resolve_encoding_options(&mut par)?;

    // Only standard/pro 2-pass over stdin needs input buffering.
    let need_buffer = !(codec == WmaCodec::Voice || codec == WmaCodec::Lossless)
        && num_passes == 2
        && input_stdin;

    let mut source = if par.raw_input {
        WavReader::open_raw(
            &source_name,
            par.raw_channels as u32,
            par.raw_bitdepth as u32,
            par.raw_samplerate as u32,
            need_buffer,
        )?
    } else {
        WavReader::open(&source_name, par.ignorelength, need_buffer)?
    };

    let wav = Wformat {
        sample_rate: source.format.sample_rate,
        bits_per_sample: source.format.bits_per_sample,
        n_channels: source.format.n_channels,
    };

    if par.out_samplerate < 0 {
        return Err(AppError::new(
            "Invalid output sample rate",
            ERROR_INCORRECT_ARGS,
        ));
    }
    if par.out_samplerate < 1000 {
        par.out_samplerate = samplerate_khz(par.out_samplerate);
    }

    let mut wma = Wformat {
        sample_rate: if par.out_samplerate > 0 {
            par.out_samplerate as u32
        } else {
            wav.sample_rate
        },
        bits_per_sample: if par.out_bitdepth > 0 {
            par.out_bitdepth as u32
        } else {
            wav.bits_per_sample
        },
        n_channels: if par.out_channels > 0 {
            par.out_channels as u32
        } else {
            wav.n_channels
        },
    };

    let requested_layout = (wma.sample_rate, wma.n_channels);
    let output = if output_to_stdout {
        StagedOutput::for_stdout(if xwma_out {
            "output.xwma"
        } else {
            "output.wma"
        })?
    } else {
        StagedOutput::new(
            &dest_name,
            if xwma_out {
                "output.xwma"
            } else {
                "output.wma"
            },
        )?
    };
    let asf = if xwma_out {
        output.path().with_file_name("intermediate.wma")
    } else {
        output.path().to_owned()
    };
    let mut encoder = WmaEncoder::new()?;
    if !encoder.open(codec, is_vbr, num_passes, qb, &wav, &mut wma)? {
        let _ = writeln!(std::io::stderr(), "Requested encoder not found");
        return Ok(ERROR_INCORRECT_ARGS);
    }
    if xwma_out && (wma.sample_rate, wma.n_channels) != requested_layout {
        return Err(AppError::new(
            format!(
                "Windows Media xWMA at {qb} kbps selected {} Hz / {} channels for the requested {} Hz / {} channels. Use --print-formats to find a supported WMA2 CBR profile",
                wma.sample_rate, wma.n_channels, requested_layout.0, requested_layout.1
            ),
            ERROR_INCORRECT_ARGS,
        ));
    }

    if par.verbose {
        let codec_name = codec_name(codec);
        let rate = if is_vbr && par.mode == Mode::Vbr {
            format!("VBR quality {qb}")
        } else {
            format!("{qb} kbps")
        };
        let container = if xwma_out { "xWMA (RIFF)" } else { "WMA (ASF)" };
        let _ = writeln!(
            std::io::stderr(),
            "input : {} Hz, {} ch, {}-bit PCM",
            wav.sample_rate,
            wav.n_channels,
            wav.bits_per_sample
        );
        let _ = writeln!(
            std::io::stderr(),
            "output: {codec_name}, {rate}, {} pass(es), {container}",
            num_passes
        );
        let _ = writeln!(
            std::io::stderr(),
            "  real: {} Hz, {} ch, {}-bit",
            wma.sample_rate,
            wma.n_channels,
            wma.bits_per_sample
        );
        let _ = writeln!(std::io::stderr(), "  dest: {dest_name}");
    }

    for (name, value) in &par.tags {
        encoder.add_tag(name, value);
    }

    // Block size to feed the encoder.
    let mut to_read_samples = wav.sample_rate as usize; // chooseSampleBlockSize
    if par.blocksize > 0 {
        to_read_samples = par.blocksize as usize;
    } else if par.blocksize == -1 && !input_stdin {
        let sl = source.length_in_samples();
        if sl > 0 && sl <= 100_000_000 {
            to_read_samples = sl as usize;
        }
    }

    let sample_size = (wav.n_channels * (wav.bits_per_sample / 8)) as usize;
    let max_samples = (16 * 1024 * 1024) / sample_size.max(1);
    if par.blocksize > 0 && to_read_samples > max_samples {
        return Err(AppError::new(
            "PCM block size exceeds 16 MiB",
            ERROR_INCORRECT_ARGS,
        ));
    }
    if sample_size == 0 || max_samples == 0 {
        return Err(AppError::new(
            "Invalid PCM frame size",
            ERROR_INCORRECT_ARGS,
        ));
    }
    let to_read_samples = to_read_samples.clamp(1, max_samples);
    let mut arr = vec![0u8; to_read_samples * sample_size];

    let mut total_samples = source.length_in_samples();
    let mut indicator = Progress::new();

    encoder.start(path_text(&asf)?)?;

    if num_passes == 2 {
        if !par.silent {
            indicator.init("Start preprocess", wav.sample_rate as u64, total_samples);
            indicator.begin();
        }
        encoder.start_preprocess()?;
        loop {
            let n = source.read_samples(&mut arr, to_read_samples)?;
            if n == 0 {
                break;
            }
            encoder.preprocess(&arr, n as u32)?;
            if !par.silent {
                indicator.advance(source.samples_rd());
            }
        }
        if source.samples_rd() == 0 {
            return Err(AppError::new(
                "Input contains no PCM frames",
                ERROR_INCORRECT_ARGS,
            ));
        }
        encoder.end_preprocess()?;
        total_samples = source.act_length_in_samples();
        if !par.silent {
            indicator.done();
        }
        source.rewind()?;
    }

    if !par.silent {
        indicator.init("Start encoding", wav.sample_rate as u64, total_samples);
        indicator.begin();
    }
    loop {
        let n = source.read_samples(&mut arr, to_read_samples)?;
        if n == 0 {
            break;
        }
        encoder.write(&arr, n as u32)?;
        if !par.silent {
            indicator.advance(source.samples_rd());
        }
    }
    if source.samples_rd() == 0 {
        return Err(AppError::new(
            "Input contains no PCM frames",
            ERROR_INCORRECT_ARGS,
        ));
    }
    encoder.close()?;

    if xwma_out {
        let bitrate = (qb as u32)
            .checked_mul(1000)
            .ok_or_else(|| AppError::new("xWMA bitrate is too large", ERROR_INCORRECT_ARGS))?;
        xwma::write_from_asf(
            path_text(&asf)?,
            path_text(output.path())?,
            wma.sample_rate,
            wma.n_channels,
            bitrate,
        )?;
    }
    if output_to_stdout {
        copy_to_stdout(output.path())?;
    } else {
        output.publish()?;
    }
    if !par.silent {
        indicator.done();
    }
    Ok(SUCCESS)
}

fn copy_to_stdout(path: &std::path::Path) -> Result<()> {
    let mut file = std::fs::File::open(path).map_err(|error| {
        AppError::new(
            format!("Cannot read output: {error}"),
            ERROR_CANNOT_OPEN_OUTFILE,
        )
    })?;
    let mut stdout = std::io::stdout().lock();
    std::io::copy(&mut file, &mut stdout)
        .and_then(|_| stdout.flush())
        .map_err(|error| {
            AppError::new(
                format!("Cannot write to stdout: {error}"),
                ERROR_CANNOT_OPEN_OUTFILE,
            )
        })?;
    Ok(())
}

fn resolve_encoding_options(par: &mut Params) -> Result<(WmaCodec, bool, i32, i32)> {
    let codec = match par.codec {
        Codec::Wma1 => unreachable!("WMA1 uses the Rust encoder"),
        Codec::Voice => WmaCodec::Voice,
        Codec::Professional => WmaCodec::Professional,
        Codec::Lossless => WmaCodec::Lossless,
        Codec::Standard | Codec::Undef => WmaCodec::Standard,
    };

    if par.mode == Mode::Undef {
        par.mode = if codec == WmaCodec::Lossless {
            Mode::Vbr
        } else if codec == WmaCodec::Voice || par.quality < 0 {
            Mode::Cbr
        } else {
            Mode::Vbr
        };
    }

    match codec {
        WmaCodec::Lossless => {
            if par.quality >= 0 {
                return Err(AppError::new(
                    "WMA Lossless uses its fixed lossless profile; omit --quality",
                    ERROR_INCORRECT_ARGS,
                ));
            }
            if par.bitrate >= 0 {
                return Err(AppError::new(
                    "WMA Lossless does not use --bitrate; omit it",
                    ERROR_INCORRECT_ARGS,
                ));
            }
            if par.mode != Mode::Vbr {
                return Err(AppError::new(
                    "WMA Lossless only supports one-pass VBR; use --mode vbr or omit --mode",
                    ERROR_INCORRECT_ARGS,
                ));
            }
        }
        WmaCodec::Voice => {
            if par.quality >= 0 {
                return Err(AppError::new(
                    "WMA Voice does not use --quality; use --bitrate",
                    ERROR_INCORRECT_ARGS,
                ));
            }
            if par.mode != Mode::Cbr {
                return Err(AppError::new(
                    "WMA Voice only supports CBR; use --mode cbr or omit --mode",
                    ERROR_INCORRECT_ARGS,
                ));
            }
        }
        WmaCodec::Standard | WmaCodec::Professional => {
            if par.mode == Mode::Vbr {
                if par.quality == 100 {
                    return Err(AppError::new(
                        "Quality 100 does not select Lossless; use --codec lossless without --quality",
                        ERROR_INCORRECT_ARGS,
                    ));
                }
                if !VBR_QUALITIES.contains(&par.quality) {
                    return Err(AppError::new(
                        format!(
                            "Unsupported VBR quality {}; choose 10, 25, 50, 75, 90, or 98",
                            par.quality
                        ),
                        ERROR_INCORRECT_ARGS,
                    ));
                }
                if par.bitrate >= 0 {
                    return Err(AppError::new(
                        "--bitrate is not used by one-pass VBR; use --quality only",
                        ERROR_INCORRECT_ARGS,
                    ));
                }
            } else if par.quality >= 0 {
                return Err(AppError::new(
                    "--quality applies only to --mode vbr; CBR and two-pass modes use --bitrate",
                    ERROR_INCORRECT_ARGS,
                ));
            }
        }
    }

    let (is_vbr, num_passes) = match par.mode {
        Mode::Cbr => (false, 1),
        Mode::Cbr2pass => (false, 2),
        Mode::Vbr => (true, 1),
        Mode::Abr2pass => (true, 2),
        Mode::Undef => unreachable!("encoding mode was resolved above"),
    };
    let qb = if par.mode == Mode::Vbr {
        if codec == WmaCodec::Lossless {
            100
        } else {
            par.quality
        }
    } else if par.bitrate == -1 {
        128
    } else if par.bitrate <= 0 {
        return Err(AppError::new(
            "Set a positive bitrate in kbps",
            ERROR_INCORRECT_ARGS,
        ));
    } else {
        par.bitrate
    };

    Ok((codec, is_vbr, num_passes, qb))
}

fn codec_name(codec: WmaCodec) -> &'static str {
    match codec {
        WmaCodec::Voice => "WMA Voice",
        WmaCodec::Standard => "WMA Standard",
        WmaCodec::Professional => "WMA Professional",
        WmaCodec::Lossless => "WMA Lossless",
    }
}

fn samplerate_khz(freq: i32) -> i32 {
    match freq {
        11 => 11025,
        22 => 22050,
        44 => 44100,
        88 => 88200,
        176 => 176400,
        f => f * 1000,
    }
}

fn exe_basename(path: &str) -> String {
    std::path::Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| PROGRAM.to_string())
}

fn print_usage(exe: &str) {
    let name = exe_basename(exe);
    emit(&format!(
        "{name} {VERSION}\nUsage: {name} <input> [output] [options]\n"
    ));
}

fn print_help(exe: &str) {
    print_usage(exe);
    emit(
        r#"
Give a WAV file to encode. Give a WMA or xWMA file to decode to WAV.
If you omit the output, the program uses the input name with a new extension.
Use "-" for WAV or raw PCM stdin when encoding with Windows Media.
Use "-" as the output to write Windows Media encodes or decoded WAV to stdout.
Progress and errors go to stderr.

WMA1  |  PCM WAV to .wma
  -c wma1                  Select WMA1. Alias: wmav1.
  -b, --bitrate <kbps>     Set constant bitrate: 24 to 320. Default: 96.
  Use 16-bit PCM WAV, mono or stereo, 8 to 48 kHz.
  Give file paths for WMA1. The encoder keeps the sample rate and channel count.

WMA2 AND OTHER WINDOWS MEDIA CODECS  |  WAV or raw PCM to .wma
  -c, --codec <codec>      wma2 (default), pro, lossless, or voice.
                            WMA2 aliases: std, standard, wmav2.
  -m, --mode <mode>        cbr (constant bitrate), cbr2pass (two-pass CBR),
                            vbr (quality), or vbr2pass (two-pass average bitrate).
  -b, --bitrate <kbps>     Set the bitrate for CBR or two-pass encoding. Default: 128.
  -q, --quality <value>    Set VBR quality: 10, 25, 50, 75, 90, or 98.
  WMA2 defaults to CBR. Set -q to select VBR when you omit -m.
  Lossless defaults to VBR. Windows supplies the available formats.

xWMA  |  WAV or raw PCM to .xwma
  Use a .xwma output name or add --xwma.
  -b, --bitrate <kbps>     Set constant bitrate. Default: 48.
  xWMA uses WMA2 CBR. Run --print-formats to find an installed WMA2 CBR profile.
  The built-in xWMA decoder accepts files that contain WMA2 audio.

WINDOWS MEDIA ENCODING OPTIONS  |  Includes xWMA
  --out-samplerate <Hz>    Request an output sample rate.
  --out-channels <count>   Request an output channel count.
  --out-bitdepth <bits>    Request an output bit depth.
  --ignorelength, -i      Read PCM data past the declared WAV data size.
  --raw                   Read PCM without a WAV header.
  --raw-samplerate <Hz>    Set raw input sample rate. Default: 44100.
  --raw-channels <count>   Set raw input channels. Default: 2.
  --raw-bitdepth <bits>    Set raw input bit depth. Default: 16.
  Two-pass encoding reads stdin into a temporary file automatically.
"#,
    );
    #[cfg(feature = "xma")]
    emit(
        r#"
XMA2  |  .wav to .xma, or .xma to .wav
  --xma2-tool <exe>                     Set the path to GDK xma2encode.exe.
  Give both file names for conversion. Give only an .xma file to inspect it.
  Use 16-bit PCM WAV to encode. The following options control encoding.
  --xma2-quality <1-100>                Set quality.
  --xma2-block-size <2-8190>            Set the block size in KB.
  --xma2-filter-high-frequencies        Apply a high-frequency filter.
  --xma2-loop-whole-file                 Loop the entire file.
  --xma2-use-loop-points                 Use the loop points in the input WAV.
                                         Select only one loop option.
  --xma2-speaker <position>              Set a speaker position. Repeat per channel.
                                         Positions: L, R, C, LFE, LS, RS, LB, RB.
  --xma2-pcm-output <file.wav>           Write a decoded preview.
  --xma2-measure-time                    Show the GDK encoder time.

  The following options apply only to decoding.
  --xma2-stream-channels <list>          Give channels per stream, for example 2,1,1.
  --xma2-ffmpeg <exe>                    Set an optional decoder for incomplete surround output.
"#,
    );
    emit(
        r#"
WMA TAGS  |  Windows Media .wma encoding
  --title, --tracknumber, --artist, --album, --year, --genre,
  --composer, --albumartist, --discnumber, --comment
  Give a value after each tag option, or use --tag <name>=<value>.

GENERAL OPTIONS
  -v, --verbose            Show format details or XMA2 packet details.
  -s, --silent             Hide progress.
  --priority, --nice       Run at low priority.
  --print-formats          List Windows Media formats on this computer.
  -h, --help               Show this help.
  --longhelp               Show this help and examples.
"#,
    );
}

fn print_long_help(exe: &str) {
    print_help(exe);
    let name = exe_basename(exe);
    emit(&format!(
        r#"
EXAMPLES
  WMA1 at 96 kbps
    {name} input.wav output.wma -c wma1 -b 96
  WMA2 at VBR quality 75
    {name} input.wav output.wma -c wma2 -q 75
  xWMA from a 44.1 kHz stereo WAV
    {name} input.wav output.xwma -b 48
  Decode WMA or xWMA to WAV
    {name} input.wma decoded.wav
    {name} input.xwma decoded.wav
"#
    ));
    #[cfg(feature = "xma")]
    emit(&format!(
        r#"
  Encode, inspect, and decode XMA2
    {name} input.wav output.xma --xma2-tool ".\xma2encode.exe" --xma2-quality 85
    {name} output.xma --verbose
    {name} output.xma decoded.wav --xma2-tool ".\xma2encode.exe"
"#
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(options: &[&str]) -> Params {
        let mut argv = vec!["WMAEncodeRS".to_string(), "input.wav".to_string()];
        argv.extend(options.iter().map(|value| value.to_string()));
        Params::parse(&argv).expect("test arguments should parse")
    }

    #[test]
    fn quality_100_points_to_the_lossless_codec() {
        let mut params = parse(&["-q", "100"]);
        let error = match resolve_encoding_options(&mut params) {
            Err(error) => error,
            Ok(_) => panic!("q100 must be rejected"),
        };

        assert!(error.message.contains("--codec lossless"));
    }

    #[test]
    fn two_pass_vbr_rejects_quality_instead_of_ignoring_it() {
        let mut params = parse(&["-c", "std", "-m", "vbr2pass", "-q", "98"]);
        let error = match resolve_encoding_options(&mut params) {
            Err(error) => error,
            Ok(_) => panic!("vbr2pass must use bitrate"),
        };

        assert!(error.message.contains("two-pass modes use --bitrate"));
    }

    #[test]
    fn lossless_uses_its_internal_quality_marker() {
        let mut params = parse(&["-c", "lossless"]);
        let (codec, is_vbr, passes, quality) =
            resolve_encoding_options(&mut params).expect("lossless defaults should resolve");

        assert!(codec == WmaCodec::Lossless);
        assert!(is_vbr);
        assert_eq!(passes, 1);
        assert_eq!(quality, 100);
    }

    #[test]
    fn documented_vbr_quality_resolves() {
        let mut params = parse(&["-c", "std", "-m", "vbr", "-q", "98"]);
        let (codec, is_vbr, passes, quality) =
            resolve_encoding_options(&mut params).expect("q98 should resolve");

        assert!(codec == WmaCodec::Standard);
        assert!(is_vbr);
        assert_eq!(passes, 1);
        assert_eq!(quality, 98);
    }
}
