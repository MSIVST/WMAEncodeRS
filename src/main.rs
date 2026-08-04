// wmaencode: command-line interface to the Windows Media Audio encoder.
// Rust port of lvqcl's WMAEncode. Mirrors enc_wma.cpp.
//
// All `unsafe` is confined to the encoder module (the COM/FFI boundary); the
// rest of the crate is unsafe-free and the compiler enforces it here:
#![deny(unsafe_code)]

use std::io::Write as _;

use wmaencoders::{decode, encoder, xwma, xwma_decode};
use wmaencoders::encoder::{WmaCodec, WmaEncoder, Wformat};
use wmaencoders::params::{Codec, Mode, Params};
use wmaencoders::util::{
    AppError, Progress, Result, ERROR_CANNOT_OPEN_OUTFILE, ERROR_INCORRECT_ARGS,
    ERROR_INSUFFICIENT_ARGS, SUCCESS,
};
use wmaencoders::wav::{WavReader, STDIN_NAME};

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
            eprintln!("{e}");
            return e.code;
        }
    };
    match run() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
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

    // Decode mode (bidirectional): a .wma input is decoded to WAV.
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
                eprintln!("decoding {src} -> {out}");
            }
            if low.ends_with(".xwma") {
                xwma_decode::xwma_to_wav(&src, &out, par.verbose)?;
            } else {
                decode::wma_to_wav(&src, &out, par.verbose)?;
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
    let xwma_out =
        par.xwma || (!output_to_stdout && dest_name.to_lowercase().ends_with(".xwma"));
    if xwma_out {
        par.codec = Codec::Standard;
        par.mode = Mode::Cbr;
        if par.bitrate <= 0 {
            par.bitrate = 48;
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

    if par.out_samplerate < 1000 {
        par.out_samplerate = samplerate_khz(par.out_samplerate);
    }

    let mut wma = Wformat {
        sample_rate: if par.out_samplerate > 0 { par.out_samplerate as u32 } else { wav.sample_rate },
        bits_per_sample: if par.out_bitdepth > 0 { par.out_bitdepth as u32 } else { wav.bits_per_sample },
        n_channels: if par.out_channels > 0 { par.out_channels as u32 } else { wav.n_channels },
    };

    let mut encoder = WmaEncoder::new()?;
    if !encoder.open(codec, is_vbr, num_passes, qb, &wav, &mut wma)? {
        eprintln!(
            "No matching {} format for {} Hz, {} ch, {}-bit PCM",
            codec_name(codec),
            wma.sample_rate,
            wma.n_channels,
            wma.bits_per_sample
        );
        if codec == WmaCodec::Lossless && wma.n_channels == 4 {
            eprintln!(
                "The installed Windows Media runtime has no 4-channel Lossless profile; \
                 try --out-channels 2 to downmix, or use --print-formats to inspect its profiles"
            );
        } else {
            eprintln!("Use --print-formats to inspect the formats available on this system");
        }
        return Ok(ERROR_INCORRECT_ARGS);
    }

    if par.verbose {
        let rate = if is_vbr && par.mode == Mode::Vbr {
            format!("VBR quality {qb}")
        } else {
            format!("{qb} kbps")
        };
        let container = if xwma_out { "xWMA (RIFF)" } else { "WMA (ASF)" };
        eprintln!("input : {} Hz, {} ch, {}-bit PCM", wav.sample_rate, wav.n_channels, wav.bits_per_sample);
        eprintln!(
            "output: {}, {rate}, {} pass(es), {container}",
            codec_name(codec),
            num_passes
        );
        eprintln!("  real: {} Hz, {} ch, {}-bit", wma.sample_rate, wma.n_channels, wma.bits_per_sample);
        eprintln!("  dest: {dest_name}");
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
    let mut arr = vec![0u8; to_read_samples * sample_size];

    let mut total_samples = source.length_in_samples();
    let mut indicator = Progress::new();

    // The encoder always writes ASF. For xWMA or stdout we encode to a temp
    // file and post-process; otherwise we write straight to the destination.
    let pid = std::process::id();
    let encode_target = if xwma_out || output_to_stdout {
        std::env::temp_dir()
            .join(format!("wmaenc_asf_{pid}.wma"))
            .to_string_lossy()
            .into_owned()
    } else {
        dest_name.clone()
    };

    encoder.start(&encode_target)?;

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
    if !par.silent {
        indicator.done();
    }
    encoder.close()?;

    // Post-process: repackage to xWMA and/or stream to stdout.
    // `payload` is the file whose bytes should go to stdout (if any).
    let payload: Option<String> = if xwma_out {
        let xwma_path = if output_to_stdout {
            std::env::temp_dir()
                .join(format!("wmaenc_out_{pid}.xwma"))
                .to_string_lossy()
                .into_owned()
        } else {
            dest_name.clone()
        };
        xwma::write_from_asf(
            &encode_target,
            &xwma_path,
            wma.sample_rate,
            wma.n_channels,
            (qb as u32) * 1000,
        )?;
        let _ = std::fs::remove_file(&encode_target); // drop the temp ASF
        output_to_stdout.then_some(xwma_path)
    } else if output_to_stdout {
        Some(encode_target.clone())
    } else {
        None
    };

    if let Some(p) = payload {
        let mut f = std::fs::File::open(&p)
            .map_err(|_| AppError::new("Cannot read encoded output", ERROR_CANNOT_OPEN_OUTFILE))?;
        {
            let stdout = std::io::stdout();
            let mut lock = stdout.lock();
            std::io::copy(&mut f, &mut lock)
                .map_err(|_| AppError::new("Cannot write to stdout", ERROR_CANNOT_OPEN_OUTFILE))?;
            let _ = lock.flush();
        }
        drop(f);
        let _ = std::fs::remove_file(&p);
    }

    Ok(SUCCESS)
}

fn resolve_encoding_options(par: &mut Params) -> Result<(WmaCodec, bool, i32, i32)> {
    let codec = match par.codec {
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
    } else if par.bitrate <= 0 {
        128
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
        concat!(
            "{exe} ver.{version}: command-line interface to MS WMA encoder ",
            "(uses Windows Media Format runtime)\n\n",
            "Usage:\n",
            "  {name} <input> [output] [options]\n",
            "  <input>: .WAV PCM file; \"-\" means stdin\n",
            "  output: output file (stdout not allowed)\n",
            "Options:\n",
            "  -q, --quality <n>          One-pass VBR quality: 10, 25, 50, 75, 90, or 98\n",
            "  -b, --bitrate <n>          Bitrate in kbps for CBR/two-pass modes\n\n",
            "type {name} --help for a complete list of options\n",
        ),
        exe = exe,
        version = VERSION,
        name = name,
    ));
}

fn print_help(exe: &str) {
    let name = exe_basename(exe);
    emit(&format!(
        concat!(
            "Usage:\n",
            "  {name} <input> [output] [options]\n",
            "  <input>:  .WAV/PCM to encode, .wma/.xwma to decode; \"-\" means stdin\n",
            "  output:   output file; .xwma -> xWMA; .wav (from .wma/.xwma input) -> decode;\n",
            "            \"-\" -> stdout; omitted -> derived from input\n",
        ),
        name = name,
    ));
    emit(concat!(
        "Options:\n",
        "  -q, --quality <n>          One-pass VBR quality: 10, 25, 50, 75, 90, or 98\n",
        "                              Implies --mode vbr; does not select Lossless\n",
        "                              Resulting bitrate varies with the audio\n",
        "  -b, --bitrate <n>          Bitrate in kbps for CBR/two-pass modes\n",
        "                              (default: 128; xWMA: 48)\n",
        "  -c, --codec <name>         Select codec:\n",
        "        standard | std         WMA Standard (default)\n",
        "        professional | pro     WMA Professional\n",
        "        lossless | lsl         WMA Lossless\n",
        "        voice | vox            WMA Voice\n",
        "  -m, --mode <name>          Select encoding mode:\n",
        "        cbr                    CBR (Standard/Pro default without -q)\n",
        "        cbr2pass               CBR two-pass (bitrate-based)\n",
        "        vbr                    VBR one-pass (quality-based)\n",
        "        vbr2pass               VBR two-pass (bitrate-based)\n",
        "      --xwma                 Emit xWMA (RIFF/XWMA for XAudio2); auto for .xwma\n",
        "      --out-samplerate <n>   Choose output format with n samples per second\n",
        "      --out-channels <n>     Choose output format with n channels\n",
        "      --out-bitdepth <n>     Choose output format with n bits per sample\n",
        "  -i, --ignorelength        Ignore length in WAV header\n",
        "      --bufferstdin         Accepted for old command lines; has no effect\n",
        "                              Two-pass stdin always uses a temporary disk file\n",
        "\n",
        "Raw PCM input:\n",
        "      --raw                 Input is raw PCM data (headerless)\n",
        "      --raw-samplerate <n>  Sample rate (default: 44100)\n",
        "      --raw-channels <n>    Number of channels (default: 2)\n",
        "      --raw-bitdepth <n>    Bit depth (default: 16)\n",
        "Other options:\n",
        "      --priority, --nice    Set low priority\n",
        "  -v, --verbose             Print format details to stderr\n",
        "  -s, --silent              Suppress progress messages\n",
        "      --print-formats       Show the runtime DLL version and codec/profile table\n",
        "  -h, --help                Show this text\n",
        "      --longhelp            Show extended help with examples\n",
        "Tagging options:\n",
        "      --title <x>, --tracknumber <x>, --artist <x>, --album <x>,\n",
        "      --year <x>, --genre <x>, --composer <x>, --albumartist <x>,\n",
        "      --discnumber <x>, --comment <x>, or --tag <name>=<value>\n",
    ));
}

fn print_long_help(exe: &str) {
    print_help(exe);
    let name = exe_basename(exe);
    emit(&format!(
        "\nExamples:\n\
\t{name} song.wav                      encode -> song.wma (Standard CBR 128k)\n\
\t{name} song.wav out.wma -q 75        VBR quality 75\n\
\t{name} song.wav out.wma -c pro -b 192\n\
\t{name} song.wav out.wma -c lossless\n\
\t{name} song.wav out.wma -m cbr2pass -b 96\n\
\t{name} song.wav sfx.xwma -b 48       xWMA for XAudio2\n\
\t{name} song.wma song.wav             decode WMA -> WAV (bidirectional)\n\
\tcat song.wav | {name} -s - out.wma   WAV via stdin\n\
\tcat song.wav | {name} -s - - > o.wma WMA via stdout (pipe)\n\
\n\
Modes & formats:\n\
\tThe WMA encoder only supports specific (bitrate, sample rate, channels,\n\
\tbit depth) combinations. {name} picks the closest supported format and may\n\
\tresample/downmix; use --out-samplerate / --out-channels / --out-bitdepth to\n\
\tsteer it, or --print-formats to list everything the system offers.\n\
\n\
Two-pass input:\n\
\tA seekable input file is read once per pass. Two-pass stdin is automatically\n\
\tcached in a temporary disk file. --bufferstdin is accepted for old command\n\
\tlines but has no effect; it does not select RAM buffering.\n\
\n\
WMA Lossless:\n\
\tThe Windows runtime exposes specific profiles, commonly stereo or 5.1 up to\n\
\t24-bit/96 kHz. It may not expose intermediate layouts such as 4-channel.\n\
\tDownmixing with --out-channels 2 does not preserve the original channel layout.\n\
\n\
xWMA:\n\
\tAlways WMA2 (Standard) CBR; bitrates 20/32/48/64/96/160/192 kbps (default 48).\n\
\tWritten with an accurate dpds seek table. Both .wma and .xwma decode back to\n\
\tWAV (give a .xwma/.wma input and a .wav output).\n\
\n\
Notes:\n\
\tOutput is unprotected (DRM-free). Encoding uses the built-in Windows Media\n\
\truntime (wmvcore.dll); WMA/ASF cannot stream to a raw pipe, so stdout output\n\
\tis staged through a temp file.\n"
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
