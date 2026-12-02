use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::Command;

use wmaencoders::params::Xma2EncodeOptions;
use wmaencoders::util::{
    AppError, Result, ERROR_CANNOT_OPEN_OUTFILE, ERROR_ENCODER, ERROR_INCORRECT_ARGS,
};
use wmaencoders::wav::WavReader;
use wmaencoders::xma2::{Xma2File, Xma2Format};
use wmaencoders::xma2_decode::split_streams;

use crate::codec_tool::{
    executable, input_path, path_text, run, run_with_output, staged_output, staged_xma2_preview,
    validate_pcm_data,
};

fn decode_gdk(tool: &Path, source: &Path, output: &Path) -> Result<()> {
    run(
        Command::new(tool)
            .arg(source)
            .arg("/DecodeToPCM")
            .arg(output),
        "xma2encode.exe",
    )
}

pub(super) fn encode(
    tool: &str,
    source: &str,
    dest: &str,
    options: &Xma2EncodeOptions,
    verbose: bool,
    silent: bool,
) -> Result<()> {
    let tool = executable(tool, "--xma2-tool", "xma2encode.exe")?;
    let source = input_path(source)?;
    let encode = |output: &Path, preview: Option<&Path>| -> Result<()> {
        let mut command = Command::new(&tool);
        command.arg(&source);
        for speaker in &options.speakers {
            command.arg("/Speaker").arg(speaker);
        }
        command.arg("/TargetFile").arg(output);
        if let Some(quality) = options.quality {
            command.arg("/Quality").arg(quality.to_string());
        }
        if let Some(size) = options.block_size {
            command.arg("/BlockSize").arg(size.to_string());
        }
        for (enabled, flag) in [
            (options.filter_high_frequencies, "/FilterHighFrequencies"),
            (options.loop_whole_file, "/LoopWholeFile"),
            (options.use_loop_points, "/UseLoopPoints"),
            (options.measure_time, "/MeasureTime"),
            (verbose, "/Verbose"),
        ] {
            if enabled {
                command.arg(flag);
            }
        }
        if let Some(preview) = preview {
            command.arg("/PCMOutputFile").arg(preview);
        }
        run_with_output(
            &mut command,
            "xma2encode.exe",
            !silent && (verbose || options.measure_time),
        )?;
        let file = Xma2File::open(path_text(output)?).map_err(|error| {
            AppError::new(
                format!("xma2encode.exe produced invalid output: {error}"),
                ERROR_ENCODER,
            )
        })?;
        let issues = file.validate();
        if !issues.is_empty() || file.data.is_empty() {
            return Err(AppError::new(
                format!(
                    "xma2encode.exe produced invalid XMA2 output ({})",
                    issues.join("; ")
                ),
                ERROR_ENCODER,
            ));
        }
        if let Some(preview) = preview {
            validate_pcm_data(open_pcm(
                preview,
                file.format.samples_per_sec,
                file.format.n_channels,
            )?)?;
        }
        Ok(())
    };
    if let Some(preview) = options.pcm_output.as_deref() {
        if fs::canonicalize(preview)
            .ok()
            .zip(fs::canonicalize(&source).ok())
            .is_some_and(|(preview, source)| preview == source)
        {
            return Err(AppError::new(
                "PCM preview must use a different path from the source WAV",
                ERROR_INCORRECT_ARGS,
            ));
        }
        staged_xma2_preview(dest, preview, |output, pcm| encode(output, Some(pcm)))
    } else {
        staged_output(dest, "output.xma", |_, output| encode(output, None))
    }
}

pub(super) fn decode(
    tool: &str,
    ffmpeg: Option<&str>,
    layout: Option<&[u16]>,
    source: &str,
    dest: &str,
) -> Result<()> {
    let tool = executable(tool, "--xma2-tool", "xma2encode.exe")?;
    let ffmpeg = ffmpeg
        .map(|path| executable(path, "--xma2-ffmpeg", "ffmpeg.exe"))
        .transpose()?;
    let source = input_path(source)?;
    let input = Xma2File::open(path_text(&source)?)?;
    if layout.is_some() && input.format.num_streams <= 1 {
        return Err(AppError::new(
            "--xma2-stream-channels requires multistream XMA2 input",
            wmaencoders::util::ERROR_INCORRECT_ARGS,
        ));
    }
    staged_output(dest, "output.wav", |stage, output| {
        if input.format.num_streams > 1 {
            decode_surround(&input, &tool, ffmpeg.as_deref(), layout, stage, output)
        } else {
            let whole = stage.join("decoded.wav");
            decode_gdk(&tool, &source, &whole)?;
            let reader = open_pcm(
                &whole,
                input.format.samples_per_sec,
                input.format.n_channels,
            )?;
            let available = reader.length_in_samples() as u32;
            let count = play_frames(&input.format, available)?;
            if input.format.play_begin == 0 && count == available {
                validate_pcm_data(reader)?;
                fs::rename(whole, output).map_err(output_error)
            } else {
                write_pcm(output, &input.format, count, vec![reader]).map_err(output_error)
            }
        }
    })
}

fn output_error(error: io::Error) -> AppError {
    AppError::new(
        format!("Cannot assemble XMA2 PCM output: {error}"),
        ERROR_CANNOT_OPEN_OUTFILE,
    )
}

fn open_pcm(wave: &Path, rate: u32, channels: u16) -> Result<WavReader> {
    let reader = WavReader::open(path_text(wave)?, false, false)?;
    if reader.format.n_channels != u32::from(channels)
        || reader.format.sample_rate != rate
        || reader.format.bits_per_sample != 16
        || u32::try_from(reader.length_in_samples()).unwrap_or(0) == 0
    {
        return Err(AppError::new(
            format!("Invalid XMA2 decoder output; expected {rate} Hz, {channels} channel(s), and nonempty 16-bit PCM"),
            ERROR_ENCODER,
        ));
    }
    Ok(reader)
}

fn play_frames(format: &Xma2Format, available: u32) -> Result<u32> {
    let begin = format.play_begin;
    let end = if format.play_length == 0 {
        available
    } else {
        begin.saturating_add(format.play_length)
    };
    if end <= begin || end > available || available > format.samples_encoded {
        return Err(AppError::new(
            format!(
                "XMA2 decoder returned {available} frames; play region [{begin}, {end}) needs complete audio within {} encoded frames",
                format.samples_encoded,
            ),
            ERROR_ENCODER,
        ));
    }
    Ok(end - begin)
}

fn decode_surround(
    input: &Xma2File,
    tool: &Path,
    ffmpeg: Option<&Path>,
    layout: Option<&[u16]>,
    stage: &Path,
    output: &Path,
) -> Result<()> {
    let mut inputs = Vec::new();
    for (index, stream) in split_streams(input, layout)?.into_iter().enumerate() {
        let source = stage.join(format!("stream-{index}.xma"));
        let wave = stage.join(format!("stream-{index}.wav"));
        fs::write(&source, stream.to_bytes()).map_err(output_error)?;
        inputs.push((source, wave, stream.format.n_channels));
    }
    let decode = |backend: &dyn Fn(&Path, &Path) -> Result<()>| -> Result<(Vec<WavReader>, u32)> {
        let format = &input.format;
        let mut readers = Vec::new();
        let mut available = 0;
        for (source, wave, channels) in &inputs {
            backend(source, wave)?;
            let reader = open_pcm(wave, format.samples_per_sec, *channels)?;
            let frames = reader.length_in_samples() as u32;
            if available != 0 && frames != available {
                return Err(AppError::new(
                    format!(
                        "XMA2 streams returned unequal lengths ({available} and {frames} frames)"
                    ),
                    ERROR_ENCODER,
                ));
            }
            available = frames;
            readers.push(reader);
        }
        Ok((readers, play_frames(format, available)?))
    };
    let (readers, frames) = match decode(&|source, wave| decode_gdk(tool, source, wave)) {
        Ok(result) => result,
        Err(error) => {
            let Some(ffmpeg) = ffmpeg else {
                return Err(AppError::new(
                    format!(
                        "{error}\nSupply --xma2-ffmpeg <path-to-ffmpeg.exe> to retry the streams"
                    ),
                    error.code,
                ));
            };
            decode(&|source, wave| {
                run(
                    Command::new(ffmpeg)
                        .args(["-nostdin", "-v", "error", "-xerror", "-y", "-i"])
                        .arg(source)
                        .args(["-c:a", "pcm_s16le"])
                        .arg(wave),
                    "ffmpeg.exe",
                )
            })?
        }
    };
    write_pcm(output, &input.format, frames, readers).map_err(output_error)
}

fn write_pcm(
    output: &Path,
    format: &Xma2Format,
    frames: u32,
    mut readers: Vec<WavReader>,
) -> io::Result<()> {
    let align = format.n_channels * 2;
    let riff_size = frames
        .checked_mul(u32::from(align))
        .and_then(|bytes| bytes.checked_add(60))
        .ok_or_else(|| io::Error::other("PCM output exceeds the RIFF size limit"))?;
    let byte_rate = format
        .samples_per_sec
        .checked_mul(u32::from(align))
        .ok_or_else(|| io::Error::other("PCM byte rate is out of range"))?;
    let mut writer = io::BufWriter::new(fs::File::create(output)?);
    writer.write_all(b"RIFF")?;
    writer.write_all(&riff_size.to_le_bytes())?;
    writer.write_all(b"WAVEfmt ")?;
    writer.write_all(&40u32.to_le_bytes())?;
    for field in [0xfffeu16, format.n_channels] {
        writer.write_all(&field.to_le_bytes())?;
    }
    writer.write_all(&format.samples_per_sec.to_le_bytes())?;
    writer.write_all(&byte_rate.to_le_bytes())?;
    for field in [align, 16, 22, 16] {
        writer.write_all(&field.to_le_bytes())?;
    }
    writer.write_all(&format.channel_mask.to_le_bytes())?;
    const PCM_SUBFORMAT: [u8; 16] = [1, 0, 0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113];
    writer.write_all(&PCM_SUBFORMAT)?;
    writer.write_all(b"data")?;
    writer.write_all(&(riff_size - 60).to_le_bytes())?;

    const BATCH: usize = 4096;
    let mut decoded: Vec<_> = readers
        .iter()
        .map(|reader| {
            let stride = reader.format.n_channels as usize * 2;
            (stride, vec![0; BATCH * stride])
        })
        .collect();
    let mut interleaved = Vec::with_capacity(BATCH * align as usize);
    let mut remaining = frames as usize;
    let mut skip = format.play_begin as usize;
    while skip != 0 {
        let frames = skip.min(BATCH);
        for (reader, (_, buffer)) in readers.iter_mut().zip(&mut decoded) {
            if reader
                .read_samples(buffer, frames)
                .map_err(io::Error::other)?
                != frames
            {
                return Err(io::Error::other(
                    "a decoded XMA2 stream ended before its play region",
                ));
            }
        }
        skip -= frames;
    }
    while remaining != 0 {
        let frames = remaining.min(BATCH);
        for (reader, (_, buffer)) in readers.iter_mut().zip(&mut decoded) {
            if reader
                .read_samples(buffer, frames)
                .map_err(io::Error::other)?
                != frames
            {
                return Err(io::Error::other("a decoded XMA2 stream ended early"));
            }
        }
        interleaved.clear();
        for frame in 0..frames {
            for (stride, buffer) in &decoded {
                let start = frame * stride;
                interleaved.extend_from_slice(&buffer[start..start + stride]);
            }
        }
        writer.write_all(&interleaved)?;
        remaining -= frames;
    }
    writer.flush()
}
