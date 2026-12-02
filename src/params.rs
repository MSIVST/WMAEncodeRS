// Command-line parsing. Mirrors params.cpp / params.h.

use crate::util::{AppError, Result, ERROR_INCORRECT_ARGS};
use crate::wav::STDIN_NAME;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Undef,
    Voice,
    Standard,
    Wma1,
    Professional,
    Lossless,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Undef,
    Cbr,
    Cbr2pass,
    Vbr,
    Abr2pass,
}

#[cfg(feature = "xma")]
#[derive(Default, PartialEq, Eq)]
pub struct Xma2EncodeOptions {
    pub quality: Option<u16>,
    pub block_size: Option<u16>,
    pub filter_high_frequencies: bool,
    pub loop_whole_file: bool,
    pub use_loop_points: bool,
    pub speakers: Vec<String>,
    pub pcm_output: Option<String>,
    pub measure_time: bool,
}

pub struct Params {
    pub codec: Codec,
    pub mode: Mode,

    pub out_samplerate: i32,
    pub out_channels: i32,
    pub out_bitdepth: i32,

    pub quality: i32,
    pub bitrate: i32,

    pub ignorelength: bool,
    pub bufferstdin: bool,

    pub raw_input: bool,
    pub raw_samplerate: i32,
    pub raw_channels: i32,
    pub raw_bitdepth: i32,

    pub priority: bool,
    pub help: bool,
    pub long_help: bool,
    pub print_formats: bool,
    pub silent: bool,
    pub verbose: bool,
    pub xwma: bool,
    #[cfg(feature = "xma")]
    pub xma2_tool: Option<String>,
    #[cfg(feature = "xma")]
    pub xma2_ffmpeg: Option<String>,
    #[cfg(feature = "xma")]
    pub xma2_stream_channels: Option<Vec<u16>>,
    #[cfg(feature = "xma")]
    pub xma2_encode: Xma2EncodeOptions,

    pub blocksize: i32,

    pub source_name: Option<String>,
    pub dest_name: Option<String>,
    pub dest_explicit: bool,

    pub tags: Vec<(String, String)>,
}

impl Default for Params {
    fn default() -> Self {
        Params {
            codec: Codec::Undef,
            mode: Mode::Undef,
            out_samplerate: 0,
            out_channels: 0,
            out_bitdepth: 0,
            quality: -1,
            bitrate: -1,
            ignorelength: false,
            bufferstdin: false,
            raw_input: false,
            raw_samplerate: 44100,
            raw_channels: 2,
            raw_bitdepth: 16,
            priority: false,
            help: false,
            long_help: false,
            print_formats: false,
            silent: false,
            verbose: false,
            xwma: false,
            #[cfg(feature = "xma")]
            xma2_tool: None,
            #[cfg(feature = "xma")]
            xma2_ffmpeg: None,
            #[cfg(feature = "xma")]
            xma2_stream_channels: None,
            #[cfg(feature = "xma")]
            xma2_encode: Xma2EncodeOptions::default(),
            blocksize: 0,
            source_name: None,
            dest_name: None,
            dest_explicit: false,
            tags: Vec::new(),
        }
    }
}

fn integer(value: &str, option: &str) -> Result<i32> {
    value.trim().parse().map_err(|_| {
        AppError::new(
            format!("Invalid number for {option}: {value}"),
            ERROR_INCORRECT_ARGS,
        )
    })
}

fn missing(opt: &str) -> AppError {
    AppError::new(
        format!("Option '{opt}' requires an argument"),
        ERROR_INCORRECT_ARGS,
    )
}

#[cfg(feature = "xma")]
fn xma2_number(value: &str, option: &str, min: u16, max: u16) -> Result<u16> {
    value
        .parse::<u16>()
        .ok()
        .filter(|n| (min..=max).contains(n))
        .ok_or_else(|| {
            AppError::new(
                format!("{option} requires an integer in {min}..={max}"),
                ERROR_INCORRECT_ARGS,
            )
        })
}

impl Params {
    pub fn parse(argv: &[String]) -> Result<Params> {
        let mut p = Params::default();
        let mut positionals: Vec<String> = Vec::new();
        let mut end_of_opts = false;

        let mut i = 1; // skip argv[0]
        while i < argv.len() {
            let arg = &argv[i];

            // Helper to fetch the value for an option that needs one, supporting
            // both "--opt value" / "-o value" and "--opt=value" / "-ovalue".
            macro_rules! value_for {
                ($name:expr, $inline:expr) => {{
                    if let Some(v) = $inline {
                        v
                    } else {
                        i += 1;
                        if i >= argv.len() {
                            return Err(missing($name));
                        }
                        argv[i].clone()
                    }
                }};
            }

            if end_of_opts || arg == STDIN_NAME || !arg.starts_with('-') {
                positionals.push(arg.clone());
                i += 1;
                continue;
            }
            if arg == "--" {
                end_of_opts = true;
                i += 1;
                continue;
            }

            if let Some(long) = arg.strip_prefix("--") {
                let (name, inline) = match long.split_once('=') {
                    Some((n, v)) => (n, Some(v.to_string())),
                    None => (long, None),
                };
                match name {
                    "codec" => p.set_codec(&value_for!("--codec", inline))?,
                    "mode" => p.set_mode(&value_for!("--mode", inline))?,
                    "out-samplerate" => {
                        p.out_samplerate =
                            integer(&value_for!("--out-samplerate", inline), "--out-samplerate")?
                    }
                    "out-channels" => {
                        p.out_channels =
                            integer(&value_for!("--out-channels", inline), "--out-channels")?
                    }
                    "out-bitdepth" => {
                        p.out_bitdepth =
                            integer(&value_for!("--out-bitdepth", inline), "--out-bitdepth")?
                    }
                    "quality" => {
                        p.quality = integer(&value_for!("--quality", inline), "--quality")?
                    }
                    "bitrate" => {
                        p.bitrate = integer(&value_for!("--bitrate", inline), "--bitrate")?
                    }
                    "ignorelength" => p.ignorelength = true,
                    "bufferstdin" => p.bufferstdin = true,
                    "priority" | "nice" => p.priority = true,
                    "help" => p.help = true,
                    "longhelp" | "help-all" | "long-help" => p.long_help = true,
                    "verbose" => p.verbose = true,
                    "print-formats" | "formats" => p.print_formats = true,
                    "silent" => p.silent = true,
                    "xwma" => p.xwma = true,
                    "wmav1-tool" | "xwma-tool" => {
                        return Err(AppError::new(
                            format!(
                                "--{name} was removed. Use -c wma1 for WMA1 or --xwma for xWMA"
                            ),
                            ERROR_INCORRECT_ARGS,
                        ));
                    }
                    #[cfg(feature = "xma")]
                    "xma2-tool" => p.xma2_tool = Some(value_for!("--xma2-tool", inline)),
                    #[cfg(feature = "xma")]
                    "xma2-ffmpeg" => p.xma2_ffmpeg = Some(value_for!("--xma2-ffmpeg", inline)),
                    #[cfg(feature = "xma")]
                    "xma2-quality" => {
                        p.xma2_encode.quality = Some(xma2_number(
                            &value_for!("--xma2-quality", inline),
                            "--xma2-quality",
                            1,
                            100,
                        )?);
                    }
                    #[cfg(feature = "xma")]
                    "xma2-block-size" => {
                        p.xma2_encode.block_size = Some(xma2_number(
                            &value_for!("--xma2-block-size", inline),
                            "--xma2-block-size",
                            2,
                            8190,
                        )?);
                    }
                    #[cfg(feature = "xma")]
                    "xma2-filter-high-frequencies" => p.xma2_encode.filter_high_frequencies = true,
                    #[cfg(feature = "xma")]
                    "xma2-loop-whole-file" => p.xma2_encode.loop_whole_file = true,
                    #[cfg(feature = "xma")]
                    "xma2-use-loop-points" => p.xma2_encode.use_loop_points = true,
                    #[cfg(feature = "xma")]
                    "xma2-speaker" => {
                        let speaker = value_for!("--xma2-speaker", inline).to_ascii_uppercase();
                        if !matches!(
                            speaker.as_str(),
                            "L" | "R" | "C" | "LFE" | "LS" | "RS" | "LB" | "RB"
                        ) {
                            return Err(AppError::new(
                                "Invalid --xma2-speaker position",
                                ERROR_INCORRECT_ARGS,
                            ));
                        }
                        p.xma2_encode.speakers.push(speaker);
                    }
                    #[cfg(feature = "xma")]
                    "xma2-pcm-output" => {
                        p.xma2_encode.pcm_output = Some(value_for!("--xma2-pcm-output", inline));
                    }
                    #[cfg(feature = "xma")]
                    "xma2-measure-time" => p.xma2_encode.measure_time = true,
                    #[cfg(feature = "xma")]
                    "xma2-stream-channels" => {
                        let layout = value_for!("--xma2-stream-channels", inline);
                        p.xma2_stream_channels = Some(
                            layout
                                .split(',')
                                .map(|count| {
                                    match count {
                            "1" => Ok(1),
                            "2" => Ok(2),
                            _ => Err(AppError::new(
                                "--xma2-stream-channels requires a comma-separated list of 1 or 2",
                                ERROR_INCORRECT_ARGS,
                            )),
                        }
                                })
                                .collect::<Result<_>>()?,
                        );
                    }
                    #[cfg(not(feature = "xma"))]
                    other if other.starts_with("xma2-") => {
                        return Err(AppError::new(
                            format!("--{name} requires a build with --features xma"),
                            ERROR_INCORRECT_ARGS,
                        ));
                    }
                    "raw" => p.raw_input = true,
                    "raw-samplerate" => {
                        p.raw_samplerate =
                            integer(&value_for!("--raw-samplerate", inline), "--raw-samplerate")?
                    }
                    "raw-channels" => {
                        p.raw_channels =
                            integer(&value_for!("--raw-channels", inline), "--raw-channels")?
                    }
                    "raw-bitdepth" => {
                        p.raw_bitdepth =
                            integer(&value_for!("--raw-bitdepth", inline), "--raw-bitdepth")?
                    }
                    "blocksize" => {
                        p.blocksize = integer(&value_for!("--blocksize", inline), "--blocksize")?
                    }
                    "title" => p.tags.push(("Title".into(), value_for!("--title", inline))),
                    "tracknumber" => p
                        .tags
                        .push(("WM/TrackNumber".into(), value_for!("--tracknumber", inline))),
                    "artist" => p
                        .tags
                        .push(("Author".into(), value_for!("--artist", inline))),
                    "album" => p
                        .tags
                        .push(("WM/AlbumTitle".into(), value_for!("--album", inline))),
                    "year" => p
                        .tags
                        .push(("WM/Year".into(), value_for!("--year", inline))),
                    "genre" => p
                        .tags
                        .push(("WM/Genre".into(), value_for!("--genre", inline))),
                    "composer" => p
                        .tags
                        .push(("WM/Composer".into(), value_for!("--composer", inline))),
                    "albumartist" => p
                        .tags
                        .push(("WM/AlbumArtist".into(), value_for!("--albumartist", inline))),
                    "discnumber" => p
                        .tags
                        .push(("WM/PartOfSet".into(), value_for!("--discnumber", inline))),
                    "comment" => p
                        .tags
                        .push(("Description".into(), value_for!("--comment", inline))),
                    "tag" => {
                        let kv = value_for!("--tag", inline);
                        match kv.split_once('=') {
                            Some((n, v)) if !n.is_empty() => {
                                p.tags.push((n.to_string(), v.to_string()))
                            }
                            _ => p.tags.push((kv, String::new())),
                        }
                    }
                    other => {
                        return Err(AppError::new(
                            format!("Unknown option: --{other}"),
                            ERROR_INCORRECT_ARGS,
                        ));
                    }
                }
                i += 1;
                continue;
            }

            // Short option(s): may be clustered, e.g. "-is", or take a value "-q10".
            let chars: Vec<char> = arg[1..].chars().collect();
            let mut consumed_value = false;
            for (idx, c) in chars.iter().enumerate() {
                let rest: Option<String> = {
                    let r: String = chars[idx + 1..].iter().collect();
                    if r.is_empty() {
                        None
                    } else {
                        Some(r)
                    }
                };
                match c {
                    'h' => p.help = true,
                    'i' => p.ignorelength = true,
                    's' => p.silent = true,
                    'v' => p.verbose = true,
                    'q' => {
                        p.quality = integer(&value_for!("-q", rest), "-q")?;
                        consumed_value = true;
                    }
                    'b' => {
                        p.bitrate = integer(&value_for!("-b", rest), "-b")?;
                        consumed_value = true;
                    }
                    'c' => {
                        let v = value_for!("-c", rest);
                        p.set_codec(&v)?;
                        consumed_value = true;
                    }
                    'm' => {
                        let v = value_for!("-m", rest);
                        p.set_mode(&v)?;
                        consumed_value = true;
                    }
                    other => {
                        return Err(AppError::new(
                            format!("Unknown option: -{other}"),
                            ERROR_INCORRECT_ARGS,
                        ));
                    }
                }
                if consumed_value {
                    break;
                }
            }
            i += 1;
        }

        if positionals.len() > 2 {
            return Err(AppError::new(
                "Expected one input and at most one output",
                ERROR_INCORRECT_ARGS,
            ));
        }
        if let Some(s) = positionals.first() {
            p.source_name = Some(s.clone());
        }
        if let Some(d) = positionals.get(1) {
            p.dest_name = Some(d.clone());
            p.dest_explicit = true;
        }

        // Derive output name from input if not given (mirrors params.cpp).
        if let (Some(src), None) = (&p.source_name, &p.dest_name) {
            if src != STDIN_NAME {
                let base = if src.to_lowercase().ends_with(".wav") {
                    &src[..src.len() - 4]
                } else {
                    src.as_str()
                };
                p.dest_name = Some(format!("{base}.wma"));
            }
        }

        Ok(p)
    }

    fn set_codec(&mut self, v: &str) -> Result<()> {
        self.codec = match v {
            "voice" | "vox" => Codec::Voice,
            "wma2" | "wmav2" | "std" | "standard" => Codec::Standard,
            "wma1" | "wmav1" => Codec::Wma1,
            "pro" | "professional" => Codec::Professional,
            "lsl" | "lossless" => Codec::Lossless,
            _ => return Err(AppError::new("Invalid codec", ERROR_INCORRECT_ARGS)),
        };
        Ok(())
    }

    fn set_mode(&mut self, v: &str) -> Result<()> {
        self.mode = match v {
            "cbr" => Mode::Cbr,
            "vbr" => Mode::Vbr,
            "cbr2pass" | "cbr2" => Mode::Cbr2pass,
            "vbr2pass" | "vbr2" => Mode::Abr2pass,
            _ => return Err(AppError::new("Invalid mode", ERROR_INCORRECT_ARGS)),
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vox_is_a_voice_codec_alias() {
        let argv = vec![
            "WMAEncodeRS".to_string(),
            "input.wav".to_string(),
            "-c".to_string(),
            "vox".to_string(),
        ];

        let params = Params::parse(&argv).expect("vox should be accepted");
        assert!(params.codec == Codec::Voice);
    }

    #[test]
    fn options_may_surround_input_and_output() {
        let argv = vec![
            "WMAEncodeRS".to_string(),
            "-i".to_string(),
            "input.wav".to_string(),
            "-c".to_string(),
            "std".to_string(),
            "output.wma".to_string(),
            "--nice".to_string(),
        ];

        let params = Params::parse(&argv).expect("interspersed options should parse");
        assert_eq!(params.source_name.as_deref(), Some("input.wav"));
        assert_eq!(params.dest_name.as_deref(), Some("output.wma"));
        assert!(params.codec == Codec::Standard);
        assert!(params.ignorelength);
        assert!(params.priority);
    }
}
