use std::fs;
use std::path::{self, Path, PathBuf};
#[cfg(feature = "xma")]
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use wmaencoders::util::{AppError, Result, ERROR_CANNOT_OPEN_INFILE, ERROR_CANNOT_OPEN_OUTFILE};
#[cfg(feature = "xma")]
use wmaencoders::util::{ERROR_ENCODER, ERROR_INCORRECT_ARGS};
#[cfg(feature = "xma")]
use wmaencoders::wav::WavReader;

#[cfg(feature = "xma")]
pub fn executable(path: &str, option: &str, name: &str) -> Result<PathBuf> {
    path::absolute(path)
        .ok()
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
                && path.is_file()
        })
        .ok_or_else(|| {
            AppError::new(
                format!("Pass the path to an existing {name} with {option}"),
                ERROR_INCORRECT_ARGS,
            )
        })
}

#[cfg(feature = "xma")]
pub fn run(command: &mut Command, name: &str) -> Result<()> {
    run_with_output(command, name, false)
}

#[cfg(feature = "xma")]
pub fn run_with_output(command: &mut Command, name: &str, show_output: bool) -> Result<()> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|error| AppError::new(format!("Cannot start {name}: {error}"), ERROR_ENCODER))?;
    if output.status.success() {
        if show_output {
            use std::io::Write as _;
            let mut stderr = std::io::stderr().lock();
            let _ = stderr.write_all(&output.stdout);
            let _ = stderr.write_all(&output.stderr);
        }
        return Ok(());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(AppError::new(
        format!(
            "{name} failed ({})\n{}\n{}",
            output.status,
            stdout.trim(),
            stderr.trim()
        )
        .trim_end(),
        ERROR_ENCODER,
    ))
}

pub fn input_path(source: &str) -> Result<PathBuf> {
    path::absolute(source).map_err(|error| {
        AppError::new(
            format!("Invalid input path: {error}"),
            ERROR_CANNOT_OPEN_INFILE,
        )
    })
}

pub fn path_text(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| {
        AppError::new(
            "Cannot represent staged output path",
            ERROR_CANNOT_OPEN_OUTFILE,
        )
    })
}

#[cfg(feature = "xma")]
pub fn validate_pcm_data(mut reader: WavReader) -> Result<()> {
    let invalid = || AppError::new("Decoder produced empty or truncated PCM WAV", ERROR_ENCODER);
    let frame_size = (reader.format.n_channels as usize)
        .checked_mul(reader.format.bits_per_sample.div_ceil(8) as usize)
        .filter(|size| (1..=65_536).contains(size))
        .ok_or_else(invalid)?;
    let mut frames = usize::try_from(reader.length_in_samples()).map_err(|_| invalid())?;
    if frames == 0 {
        return Err(invalid());
    }
    let mut buffer = vec![0; 65_536];
    while frames != 0 {
        let batch = frames.min(buffer.len() / frame_size);
        if reader.read_samples(&mut buffer, batch)? != batch {
            return Err(invalid());
        }
        frames -= batch;
    }
    Ok(())
}

pub fn staged_output(
    dest: &str,
    filename: &str,
    convert: impl FnOnce(&Path, &Path) -> Result<()>,
) -> Result<()> {
    let output = StagedOutput::new(dest, filename)?;
    convert(&output.stage, &output.file)?;
    output.publish()
}

pub struct StagedOutput {
    dest: PathBuf,
    stage: PathBuf,
    file: PathBuf,
    keep: bool,
}

impl StagedOutput {
    pub fn new(dest: &str, filename: &str) -> Result<Self> {
        let dest = path::absolute(dest).map_err(|error| {
            AppError::new(
                format!("Invalid output path: {error}"),
                ERROR_CANNOT_OPEN_OUTFILE,
            )
        })?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let stage = dest
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(format!(
                ".wmaenc-codec-{}-{}-{filename}",
                std::process::id(),
                stamp.as_nanos()
            ));
        fs::create_dir(&stage).map_err(|error| {
            AppError::new(
                format!("Cannot stage conversion: {error}"),
                ERROR_CANNOT_OPEN_OUTFILE,
            )
        })?;
        Ok(Self {
            dest,
            file: stage.join(filename),
            stage,
            keep: false,
        })
    }

    pub fn for_stdout(filename: &str) -> Result<Self> {
        Self::new(path_text(&std::env::temp_dir().join(filename))?, filename)
    }

    pub fn path(&self) -> &Path {
        &self.file
    }

    pub fn publish(&self) -> Result<()> {
        fs::rename(&self.file, &self.dest).map_err(|error| {
            AppError::new(
                format!("Cannot publish {}: {error}", self.dest.display()),
                ERROR_CANNOT_OPEN_OUTFILE,
            )
        })
    }
}

impl Drop for StagedOutput {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.stage);
        }
    }
}

#[cfg(feature = "xma")]
pub fn staged_xma2_preview(
    dest: &str,
    preview: &str,
    convert: impl FnOnce(&Path, &Path) -> Result<()>,
) -> Result<()> {
    let output = StagedOutput::new(dest, "output.xma")?;
    let mut preview = StagedOutput::new(preview, "preview.wav")?;
    convert(&output.file, &preview.file)?;

    let backup = preview.stage.join("previous.wav");
    let previous = match fs::symlink_metadata(&preview.dest) {
        Ok(info) if info.is_file() => fs::copy(&preview.dest, &backup).map(|_| true),
        Ok(_) => Err(std::io::Error::other("destination is not a regular file")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
    .map_err(|error| {
        AppError::new(
            format!("Cannot preserve previous PCM preview: {error}"),
            ERROR_CANNOT_OPEN_OUTFILE,
        )
    })?;
    preview.publish()?;
    if let Err(error) = output.publish() {
        let rollback = if previous {
            fs::rename(&backup, &preview.dest)
        } else {
            fs::remove_file(&preview.dest)
        };
        if let Err(rollback) = rollback {
            preview.keep = previous;
            return Err(AppError::new(
                format!(
                    "{error}; PCM preview rollback failed: {rollback}; check {}",
                    preview.stage.display()
                ),
                error.code,
            ));
        }
        return Err(error);
    }
    Ok(())
}
