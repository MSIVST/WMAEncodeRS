// WAV parsing and reading. Mirrors wavIO.cpp / wavIO.h.
// Fixes vs. the original: 64-bit data offset / seek (2-pass works past 2 GB),
// and stdin 2-pass buffering via a temp file.

use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

use crate::util::{guess_channel_mask, AppError, Result, ERROR_CANNOT_OPEN_INFILE};

pub const STDIN_NAME: &str = "-";

const WAVE_FORMAT_PCM: u16 = 0x0001;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 0x0003;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

// KSDATAFORMAT_SUBTYPE_PCM / _IEEE_FLOAT (first 2 bytes = format tag).
const PCM_GUID: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
];
const IEEE_FLOAT_GUID: [u8; 16] = [
    0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
];

#[derive(Clone, Default)]
pub struct WavFormat {
    pub format_tag: u16,
    pub n_channels: u32,
    pub sample_rate: u32,
    pub avg_bytes_per_sec: u32,
    pub block_align: u32,
    pub bits_per_sample: u32,
    pub valid_bits_per_sample: u32,
    pub channel_mask: u32,
}

fn err_open(msg: &str) -> AppError {
    AppError::new(msg, ERROR_CANNOT_OPEN_INFILE)
}

fn u16le(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}
fn u32le(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

enum Src {
    File(File),
    Stdin(io::Stdin),
    Replay(BufReader<File>),
    Memory(io::Cursor<Vec<u8>>),
}

impl Src {
    /// Read up to `buf.len()` bytes, looping past short reads until full or EOF.
    fn read_upto(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut filled = 0;
        while filled < buf.len() {
            let n = match self {
                Src::File(f) => f.read(&mut buf[filled..])?,
                Src::Stdin(s) => s.read(&mut buf[filled..])?,
                Src::Replay(r) => r.read(&mut buf[filled..])?,
                Src::Memory(c) => c.read(&mut buf[filled..])?,
            };
            if n == 0 {
                break;
            }
            filled += n;
        }
        Ok(filled)
    }

    fn read_exact_buf(&mut self, buf: &mut [u8]) -> io::Result<()> {
        let n = self.read_upto(buf)?;
        if n < buf.len() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short read"));
        }
        Ok(())
    }
}

pub struct WavReader {
    src: Src,
    is_stdin: bool,
    /// Capture stdin samples to this temp file when 2-pass buffering is needed.
    tee: Option<File>,
    temp_path: Option<PathBuf>,
    buffer_stdin: bool,

    pub format: WavFormat,
    sample_size: usize, // n_channels * bytes_per_sample
    samples_len: u64,   // 0 = unknown (ignorelength / stdin / 0xFFFFFFFF)
    samples_read: u64,
    data_offset: u64,
    ignore_len: bool,
}

impl WavReader {
    fn open_source(name: &str) -> Result<(Src, bool)> {
        if name == STDIN_NAME {
            Ok((Src::Stdin(io::stdin()), true))
        } else {
            let f = File::open(name).map_err(|_| err_open("Cannot open input file"))?;
            Ok((Src::File(f), false))
        }
    }

    /// Open and parse a WAV file (mirrors WavReader::open).
    pub fn open(name: &str, ignore_len: bool, buffer_stdin: bool) -> Result<Self> {
        let (src, is_stdin) = Self::open_source(name)?;
        Self::parse_from(src, is_stdin, ignore_len, buffer_stdin)
    }

    /// Parse a WAV header from an in-memory byte slice (used by tests/fuzzing).
    /// Exercises the exact same header parser as `open`.
    pub fn open_bytes(bytes: &[u8], ignore_len: bool) -> Result<Self> {
        Self::parse_from(
            Src::Memory(io::Cursor::new(bytes.to_vec())),
            false,
            ignore_len,
            false,
        )
    }

    fn parse_from(
        mut src: Src,
        is_stdin: bool,
        ignore_len: bool,
        buffer_stdin: bool,
    ) -> Result<Self> {
        let mut hdr = [0u8; 12];
        src.read_exact_buf(&mut hdr)
            .map_err(|_| err_open("Input file is truncated"))?;
        if &hdr[0..4] != b"RIFF" || &hdr[8..12] != b"WAVE" {
            return Err(err_open("Not a valid WAV file"));
        }
        let riff_len = u32le(&hdr[4..8]);
        let _ = riff_len;

        let mut format = WavFormat::default();
        let mut sample_size = 0usize;

        loop {
            let mut ch = [0u8; 8];
            src.read_exact_buf(&mut ch)
                .map_err(|_| err_open("Unexpected EOF"))?;
            let fcc = &ch[0..4];
            let mut chunk_len = u32le(&ch[4..8]) as usize;

            if fcc == b"fmt " {
                if chunk_len < 16 {
                    return Err(err_open("Unrecognised format chunk in WAV header"));
                }
                // A real fmt chunk is <= 40 bytes (WAVEFORMATEXTENSIBLE); refuse
                // absurd sizes so a malformed header can't force a huge alloc.
                if chunk_len > 1024 {
                    return Err(err_open("Format chunk too large"));
                }
                let mut buf = vec![0u8; chunk_len];
                src.read_exact_buf(&mut buf)
                    .map_err(|_| err_open("Unexpected EOF in reading WAV header"))?;
                if chunk_len % 2 == 1 {
                    let mut pad = [0u8; 1];
                    src.read_exact_buf(&mut pad)
                        .map_err(|_| err_open("Truncated WAV format chunk"))?;
                }

                format.format_tag = u16le(&buf[0..2]);
                format.n_channels = u16le(&buf[2..4]) as u32;
                format.sample_rate = u32le(&buf[4..8]);
                format.avg_bytes_per_sec = u32le(&buf[8..12]);
                format.block_align = u16le(&buf[12..14]) as u32;
                format.bits_per_sample = u16le(&buf[14..16]) as u32;

                // Reject degenerate headers up front: a zero channel count would
                // divide by zero below, and the WMA encoder needs >= 1 channel.
                if format.n_channels == 0 {
                    return Err(err_open("WAV file has zero channels"));
                }

                match format.format_tag {
                    WAVE_FORMAT_PCM => {
                        format.valid_bits_per_sample = format.bits_per_sample;
                        if format.block_align as u64 * 8
                            != format.n_channels as u64 * format.bits_per_sample as u64
                        {
                            // e.g. Adobe Audition pads 20-bit samples in 24-bit containers.
                            format.bits_per_sample = format.block_align * 8 / format.n_channels;
                            format.format_tag = WAVE_FORMAT_EXTENSIBLE;
                        }
                        format.channel_mask = guess_channel_mask(format.n_channels);
                    }
                    WAVE_FORMAT_IEEE_FLOAT => {
                        return Err(err_open("WAV file has unsupported type (IEEE float)"));
                    }
                    WAVE_FORMAT_EXTENSIBLE => {
                        if chunk_len < 40 || u16le(&buf[16..18]) < 22 {
                            return Err(err_open(
                                "WAV file with invalid WAVEFORMATEXTENSIBLE struct",
                            ));
                        }
                        if buf[24..40] == PCM_GUID {
                            format.valid_bits_per_sample = u16le(&buf[18..20]) as u32;
                            format.channel_mask = u32le(&buf[20..24]);
                            if format.channel_mask == 0 {
                                format.channel_mask = guess_channel_mask(format.n_channels);
                            }
                        } else if buf[24..40] == IEEE_FLOAT_GUID {
                            return Err(err_open("WAV file has unsupported type (IEEE float)"));
                        } else {
                            return Err(err_open(
                                "WAV file has unsupported type (must be standard PCM)",
                            ));
                        }
                    }
                    _ => {
                        return Err(err_open(
                            "WAV file has unsupported type (must be standard PCM)",
                        ));
                    }
                }
                sample_size = (format.n_channels * format.bits_per_sample.div_ceil(8)) as usize;
                if sample_size == 0
                    || sample_size != format.block_align as usize
                    || format.sample_rate == 0
                    || format.sample_rate.checked_mul(format.block_align)
                        != Some(format.avg_bytes_per_sec)
                {
                    return Err(err_open("Invalid PCM format in WAV header"));
                }
            } else if fcc == b"data" {
                if sample_size == 0 {
                    return Err(err_open("WAV data precedes the format chunk"));
                }
                if chunk_len != u32::MAX as usize
                    && !ignore_len
                    && !chunk_len.is_multiple_of(sample_size)
                {
                    return Err(err_open("WAV data size ends within a PCM frame"));
                }
                let data_offset = match &mut src {
                    Src::File(f) => f.stream_position().unwrap_or(0),
                    _ => 0,
                };
                let data_length = chunk_len as u64;
                let (ignore, samples_len) = if data_length == 0xFFFF_FFFF || ignore_len {
                    (true, 0)
                } else {
                    (
                        false,
                        if sample_size > 0 {
                            data_length / sample_size as u64
                        } else {
                            0
                        },
                    )
                };

                return Ok(WavReader {
                    src,
                    is_stdin,
                    tee: None,
                    temp_path: None,
                    buffer_stdin: buffer_stdin && is_stdin,
                    format,
                    sample_size,
                    samples_len,
                    samples_read: 0,
                    data_offset,
                    ignore_len: ignore,
                });
            } else {
                if chunk_len % 2 == 1 {
                    chunk_len += 1;
                }
                // Skip unknown chunk.
                let mut remaining = chunk_len;
                let mut skip = [0u8; 4096];
                while remaining > 0 {
                    let want = remaining.min(skip.len());
                    let n = src
                        .read_upto(&mut skip[..want])
                        .map_err(|_| err_open("Unexpected EOF in reading WAV header"))?;
                    if n == 0 {
                        return Err(err_open("Unexpected EOF in reading WAV header"));
                    }
                    remaining -= n;
                }
            }
        }
    }

    /// Open headerless raw PCM (mirrors WavReader::openRaw).
    pub fn open_raw(
        name: &str,
        n_channels: u32,
        bits_per_sample: u32,
        sample_rate: u32,
        buffer_stdin: bool,
    ) -> Result<Self> {
        if !(1..=u16::MAX as u32).contains(&n_channels) {
            return Err(err_open("Invalid raw PCM channel count"));
        }
        if !(1..=32).contains(&bits_per_sample) {
            return Err(err_open("Invalid raw PCM bit depth"));
        }
        let block_align = n_channels * bits_per_sample.div_ceil(8);
        let avg_bytes_per_sec = sample_rate
            .checked_mul(block_align)
            .filter(|&rate| rate > 0 && block_align <= u16::MAX.into())
            .ok_or_else(|| err_open("Invalid raw PCM sample rate or frame size"))?;
        let (src, is_stdin) = Self::open_source(name)?;
        let bits = bits_per_sample.div_ceil(8) * 8;
        let format = WavFormat {
            format_tag: WAVE_FORMAT_PCM,
            n_channels,
            sample_rate,
            block_align,
            avg_bytes_per_sec,
            bits_per_sample: bits,
            valid_bits_per_sample: bits,
            channel_mask: guess_channel_mask(n_channels),
        };
        let sample_size = block_align as usize;

        Ok(WavReader {
            src,
            is_stdin,
            tee: None,
            temp_path: None,
            buffer_stdin: buffer_stdin && is_stdin,
            format,
            sample_size,
            samples_len: 0,
            samples_read: 0,
            data_offset: 0,
            ignore_len: true,
        })
    }

    pub fn length_in_samples(&self) -> i64 {
        self.samples_len as i64
    }

    pub fn act_length_in_samples(&self) -> i64 {
        if self.samples_len != 0 {
            self.samples_len as i64
        } else {
            self.samples_read as i64
        }
    }

    pub fn samples_rd(&self) -> i64 {
        self.samples_read as i64
    }

    fn ensure_tee(&mut self) -> Result<()> {
        if self.tee.is_none() {
            let path = std::env::temp_dir().join(format!("wme_{}.tmp", std::process::id()));
            let f = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)
                .map_err(|_| {
                    AppError::new("Cannot create temporary file", crate::util::ERROR_SYSTEM)
                })?;
            self.tee = Some(f);
            self.temp_path = Some(path);
        }
        Ok(())
    }

    /// Read up to `nsamples` whole samples into `buf`. Returns samples read.
    pub fn read_samples(&mut self, buf: &mut [u8], mut nsamples: usize) -> Result<usize> {
        if self.sample_size == 0 {
            return Ok(0);
        }
        if !self.ignore_len {
            let remaining = self.samples_len.saturating_sub(self.samples_read) as usize;
            if nsamples > remaining {
                nsamples = remaining;
            }
            if nsamples == 0 {
                return Ok(0);
            }
        }

        let want_bytes = nsamples
            .checked_mul(self.sample_size)
            .filter(|&size| size <= buf.len())
            .ok_or_else(|| err_open("PCM read buffer is too small"))?;
        let got = self
            .src
            .read_upto(&mut buf[..want_bytes])
            .map_err(|_| AppError::new("Error reading input", ERROR_CANNOT_OPEN_INFILE))?;
        if !self.ignore_len && got < want_bytes {
            return Err(err_open("PCM data is truncated"));
        }
        if !got.is_multiple_of(self.sample_size) {
            return Err(err_open("PCM data ends within a frame"));
        }
        let n = got / self.sample_size;

        if self.buffer_stdin && n != 0 {
            self.ensure_tee()?;
            if let Some(t) = self.tee.as_mut() {
                t.write_all(&buf[..got]).map_err(|error| {
                    AppError::new(
                        format!("Cannot buffer stdin: {error}"),
                        crate::util::ERROR_SYSTEM,
                    )
                })?;
            }
        }

        self.samples_read += n as u64;
        Ok(n)
    }

    /// Rewind to the start of sample data (mirrors WavReaderBuffered::rewind).
    pub fn rewind(&mut self) -> Result<()> {
        if !self.is_stdin {
            if let Src::File(f) = &mut self.src {
                f.seek(SeekFrom::Start(self.data_offset)).map_err(|_| {
                    AppError::new("Cannot seek input file", ERROR_CANNOT_OPEN_INFILE)
                })?;
            }
        } else if let Some(mut tee) = self.tee.take() {
            tee.seek(SeekFrom::Start(0)).map_err(|error| {
                AppError::new(
                    format!("Cannot rewind buffered input: {error}"),
                    crate::util::ERROR_SYSTEM,
                )
            })?;
            self.src = Src::Replay(BufReader::new(tee));
            self.buffer_stdin = false;
        }
        self.samples_read = 0;
        Ok(())
    }
}

impl Drop for WavReader {
    fn drop(&mut self) {
        // Release file handles before removing the temp file.
        self.tee = None;
        self.src = Src::Stdin(io::stdin());
        if let Some(p) = self.temp_path.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a minimal WAV: RIFF/WAVE + a fmt chunk (declared length
    /// `fmt_decl`, body `fmt_body`) + an empty data chunk.
    fn wav(fmt_decl: u32, fmt_body: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(b"RIFF");
        v.extend_from_slice(&0u32.to_le_bytes()); // riff size (unchecked)
        v.extend_from_slice(b"WAVE");
        v.extend_from_slice(b"fmt ");
        v.extend_from_slice(&fmt_decl.to_le_bytes());
        v.extend_from_slice(fmt_body);
        v.extend_from_slice(b"data");
        v.extend_from_slice(&0u32.to_le_bytes());
        v
    }

    // 16-byte PCM fmt body: tag, channels, rate, avgbytes, blockalign, bits.
    fn pcm_fmt(channels: u16, bits: u16) -> Vec<u8> {
        let ba = channels * (bits / 8);
        let rate = 44100u32;
        let mut b = Vec::new();
        b.extend_from_slice(&1u16.to_le_bytes()); // WAVE_FORMAT_PCM
        b.extend_from_slice(&channels.to_le_bytes());
        b.extend_from_slice(&rate.to_le_bytes());
        b.extend_from_slice(&(rate * ba as u32).to_le_bytes());
        b.extend_from_slice(&ba.to_le_bytes());
        b.extend_from_slice(&bits.to_le_bytes());
        b
    }

    #[test]
    fn valid_pcm_parses() {
        let r = WavReader::open_bytes(&wav(16, &pcm_fmt(2, 16)), false).unwrap();
        assert_eq!(r.format.n_channels, 2);
        assert_eq!(r.format.sample_rate, 44100);
        assert_eq!(r.format.bits_per_sample, 16);
    }

    #[test]
    fn zero_channels_errors_not_panics() {
        // Regression (fuzz-found): n_channels == 0 used to divide by zero.
        let err = WavReader::open_bytes(&wav(16, &pcm_fmt(0, 16)), false);
        assert!(err.is_err());
    }

    #[test]
    fn huge_fmt_chunk_errors_not_ooms() {
        // Regression (fuzz-found): a giant declared fmt size forced a huge alloc.
        let err = WavReader::open_bytes(&wav(0x1000_0000, &pcm_fmt(2, 16)), false);
        assert!(err.is_err());
    }

    #[test]
    fn truncated_and_garbage_dont_panic() {
        for bytes in [&b""[..], b"RIFF", b"RIFFxxxxWAVE", b"not a wav at all"] {
            let _ = WavReader::open_bytes(bytes, false); // must not panic
        }
    }
}
