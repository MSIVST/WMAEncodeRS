// Errors, channel-mask guessing, and the progress indicator.
// Mirrors utils.cpp / utils.h.

use std::fmt;
use std::io::Write;

// Exit codes (match the original enum in utils.h).
pub const SUCCESS: i32 = 0;
pub const ERROR_INSUFFICIENT_ARGS: i32 = 1;
pub const ERROR_INCORRECT_ARGS: i32 = 2;
#[allow(dead_code)]
pub const ERROR_ALLOCATION: i32 = 3;
pub const ERROR_ENCODER: i32 = 4;
pub const ERROR_SYSTEM: i32 = 5;
pub const ERROR_CANNOT_OPEN_INFILE: i32 = 6;
#[allow(dead_code)]
pub const ERROR_CANNOT_OPEN_OUTFILE: i32 = 7;

/// Application error carrying a message and an exit code (mirrors `myexc`).
#[derive(Debug)]
pub struct AppError {
    pub message: String,
    pub code: i32,
}

impl AppError {
    pub fn new(message: impl Into<String>, code: i32) -> Self {
        AppError {
            message: message.into(),
            code,
        }
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for AppError {}

impl From<windows::core::Error> for AppError {
    fn from(e: windows::core::Error) -> Self {
        AppError::new(
            format!("WMA encoder returns error ({})", e.message()),
            ERROR_ENCODER,
        )
    }
}

pub type Result<T> = std::result::Result<T, AppError>;

// Speaker-position bits (ksmedia.h).
const SPEAKER_FRONT_LEFT: u32 = 0x1;
const SPEAKER_FRONT_RIGHT: u32 = 0x2;
const SPEAKER_FRONT_CENTER: u32 = 0x4;
const SPEAKER_LOW_FREQUENCY: u32 = 0x8;
const SPEAKER_BACK_LEFT: u32 = 0x10;
const SPEAKER_BACK_RIGHT: u32 = 0x20;
const SPEAKER_BACK_CENTER: u32 = 0x100;
const SPEAKER_SIDE_LEFT: u32 = 0x200;
const SPEAKER_SIDE_RIGHT: u32 = 0x400;

const KSAUDIO_SPEAKER_MONO: u32 = SPEAKER_FRONT_CENTER;
const KSAUDIO_SPEAKER_STEREO: u32 = SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT;
const KSAUDIO_SPEAKER_QUAD: u32 =
    SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT | SPEAKER_BACK_LEFT | SPEAKER_BACK_RIGHT;
const KSAUDIO_SPEAKER_5POINT1_SURROUND: u32 = SPEAKER_FRONT_LEFT
    | SPEAKER_FRONT_RIGHT
    | SPEAKER_FRONT_CENTER
    | SPEAKER_LOW_FREQUENCY
    | SPEAKER_SIDE_LEFT
    | SPEAKER_SIDE_RIGHT;
const KSAUDIO_SPEAKER_7POINT1_SURROUND: u32 =
    KSAUDIO_SPEAKER_5POINT1_SURROUND | SPEAKER_BACK_LEFT | SPEAKER_BACK_RIGHT;

/// Guess a channel mask from the channel count (mirrors `guessChannelMask`).
pub fn guess_channel_mask(channels: u32) -> u32 {
    match channels {
        1 => KSAUDIO_SPEAKER_MONO,
        2 => KSAUDIO_SPEAKER_STEREO,
        3 => KSAUDIO_SPEAKER_STEREO | SPEAKER_LOW_FREQUENCY,
        4 => KSAUDIO_SPEAKER_QUAD,
        5 => KSAUDIO_SPEAKER_5POINT1_SURROUND & !SPEAKER_LOW_FREQUENCY,
        6 => KSAUDIO_SPEAKER_5POINT1_SURROUND,
        7 => KSAUDIO_SPEAKER_5POINT1_SURROUND | SPEAKER_BACK_CENTER,
        8 => KSAUDIO_SPEAKER_7POINT1_SURROUND,
        n if n < 32 => (1u32 << n) - 1,
        _ => u32::MAX,
    }
}

/// Progress indicator written to stderr (mirrors the `progress` class).
pub struct Progress {
    message: String,
    samplerate: u64,
    total_samples: i64,
    seconds: i64,
    percent: i64,
}

impl Progress {
    pub fn new() -> Self {
        Progress {
            message: String::new(),
            samplerate: 0,
            total_samples: 0,
            seconds: 0,
            percent: 0,
        }
    }

    pub fn init(&mut self, message: &str, samplerate: u64, total_samples: i64) {
        self.message = message.to_string();
        self.samplerate = samplerate;
        self.total_samples = total_samples;
        self.seconds = 0;
        self.percent = 0;
    }

    pub fn begin(&self) {
        let _ = write!(std::io::stderr(), "\r{}...", self.message);
        let _ = std::io::stderr().flush();
    }

    pub fn advance(&mut self, curr_samples: i64) {
        if self.total_samples != 0 {
            let curr_percent = (100.0 * curr_samples as f64 / self.total_samples as f64) as i64;
            if curr_percent >= self.percent + 5 {
                self.percent = curr_percent;
                let _ = write!(std::io::stderr(), "\r{}... {}%", self.message, self.percent);
                let _ = std::io::stderr().flush();
            }
        } else if self.samplerate != 0 {
            let curr_sec = curr_samples / self.samplerate as i64;
            if curr_sec >= self.seconds + 10 {
                self.seconds = curr_sec;
                let _ = write!(
                    std::io::stderr(),
                    "\r{}... {}:{:02}",
                    self.message,
                    curr_sec / 60,
                    curr_sec % 60
                );
                let _ = std::io::stderr().flush();
            }
        }
    }

    pub fn done(&self) {
        let _ = writeln!(std::io::stderr(), "\r{}... done!    ", self.message);
    }
}

impl Default for Progress {
    fn default() -> Self {
        Self::new()
    }
}
