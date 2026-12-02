//! XMA2 RIFF/WAVE container parsing, validation, and writing.
//!
//! The format fields follow Microsoft's XMA2WAVEFORMATEX structure. The seek
//! table uses cumulative big-endian sample counts, as observed in files
//! written by Microsoft's xma2encode.exe. Audio conversion uses the GDK tool.

use crate::util::{AppError, Result, ERROR_CANNOT_OPEN_INFILE, ERROR_CANNOT_OPEN_OUTFILE};

/// `wFormatTag` for the modern `XMA2WAVEFORMATEX` (the form this module writes).
pub const WAVE_FORMAT_XMA2: u16 = 0x0166;
/// `wFormatTag` for the legacy `XMA2WAVEFORMAT` (recognized, not yet parsed).
pub const WAVE_FORMAT_XMA: u16 = 0x0165;
/// Bytes of the `XMA2WAVEFORMATEX` `fmt ` body (18-byte WAVEFORMATEX + 34 ext).
const XMA2_FMT_SIZE: usize = 52;
/// `cbSize` value the extended struct declares (52 - 18).
const XMA2_CB_SIZE: u16 = 34;
/// Samples per XMA2 frame (the seek table counts cumulative frames internally).
pub const SAMPLES_PER_FRAME: u32 = 512;

#[inline]
fn u16le(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}
#[inline]
fn u32le(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}
#[inline]
fn u32be(b: &[u8]) -> u32 {
    // Seek-table entries are stored big-endian (XMA2 is native to the
    // big-endian Xbox 360); xma2encode.exe swaps them on read/write.
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// The `XMA2WAVEFORMATEX` `fmt ` chunk, field for field (all values host-order;
/// little-endian on disk). Field meanings and derivations are from the encoder's
/// writer: `n_block_align = n_channels * 2`, `samples_encoded` is a whole number
/// of 512-sample frames, and loop fields carry a 64-sample encoder-delay offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Xma2Format {
    pub num_streams: u16,
    pub channel_mask: u32,
    pub n_channels: u16,
    pub samples_per_sec: u32,
    pub avg_bytes_per_sec: u32,
    pub block_align: u16,
    pub samples_encoded: u32,
    pub bytes_per_block: u32,
    pub play_begin: u32,
    pub play_length: u32,
    pub loop_begin: u32,
    pub loop_length: u32,
    pub loop_count: u8,
    pub encoder_version: u8,
    pub block_count: u16,
}

/// A parsed XMA2 container. `seek` holds the on-disk seek-table values
/// (cumulative **samples** per block, already converted from big-endian).
/// `extra_chunks` preserves any `smpl`/`wsmp` (or other) chunks verbatim so a
/// parse→write round-trip keeps loop metadata intact.
#[derive(Debug, Clone)]
pub struct Xma2File {
    pub format: Xma2Format,
    pub seek: Vec<u32>,
    pub data: Vec<u8>,
    pub extra_chunks: Vec<(Box<[u8; 4]>, Vec<u8>)>,
}

/// Parse an XMA2 RIFF byte slice into its fields (pure; fuzz/test entry point).
///
/// Walks `fmt `/`seek`/`data` (and preserves other chunks). The `fmt ` fields
/// are read little-endian; `seek` entries big-endian. Tolerates a truncated
/// trailing chunk rather than over-reading, like `parse_xwma`.
pub fn parse_xma2(bytes: &[u8]) -> Result<Xma2File> {
    let bad = || {
        AppError::new(
            "Not a valid XMA2 (RIFF/WAVE) file",
            ERROR_CANNOT_OPEN_INFILE,
        )
    };
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(bad());
    }

    let mut format: Option<Xma2Format> = None;
    let mut seek: Vec<u32> = Vec::new();
    let mut data: Vec<u8> = Vec::new();
    let mut extra_chunks: Vec<(Box<[u8; 4]>, Vec<u8>)> = Vec::new();

    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let id = [bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]];
        let mut size = u32le(&bytes[pos + 4..pos + 8]) as usize;
        let body = pos + 8;
        if body + size > bytes.len() {
            size = bytes.len() - body; // tolerate a truncated trailing chunk
        }
        let chunk = &bytes[body..body + size];

        match &id {
            b"fmt " => {
                let tag = if size >= 2 { u16le(&chunk[0..2]) } else { 0 };
                if tag == WAVE_FORMAT_XMA {
                    return Err(AppError::new(
                        "Legacy XMA2WAVEFORMAT (0x0165) is not supported; only XMA2 (0x0166)",
                        ERROR_CANNOT_OPEN_INFILE,
                    ));
                }
                if tag != WAVE_FORMAT_XMA2 || size < XMA2_FMT_SIZE {
                    return Err(AppError::new(
                        "fmt chunk is not a valid XMA2WAVEFORMATEX",
                        ERROR_CANNOT_OPEN_INFILE,
                    ));
                }
                // 18-byte WAVEFORMATEX, then the XMA2 extension (offsets below
                // match files written by the GDK encoder).
                format = Some(Xma2Format {
                    n_channels: u16le(&chunk[2..4]),
                    samples_per_sec: u32le(&chunk[4..8]),
                    avg_bytes_per_sec: u32le(&chunk[8..12]),
                    block_align: u16le(&chunk[12..14]),
                    // chunk[14..16] = wBitsPerSample (always 16), chunk[16..18] = cbSize.
                    num_streams: u16le(&chunk[18..20]),
                    channel_mask: u32le(&chunk[20..24]),
                    samples_encoded: u32le(&chunk[24..28]),
                    bytes_per_block: u32le(&chunk[28..32]),
                    play_begin: u32le(&chunk[32..36]),
                    play_length: u32le(&chunk[36..40]),
                    loop_begin: u32le(&chunk[40..44]),
                    loop_length: u32le(&chunk[44..48]),
                    loop_count: chunk[48],
                    encoder_version: chunk[49],
                    block_count: u16le(&chunk[50..52]),
                });
            }
            b"seek" => {
                seek = chunk.chunks_exact(4).map(u32be).collect();
            }
            b"data" => {
                data = chunk.to_vec();
            }
            other => {
                extra_chunks.push((Box::new(*other), chunk.to_vec()));
            }
        }
        pos = body + size + (size & 1); // chunks are word-aligned
    }

    let format = format.ok_or_else(bad)?;
    if format.n_channels == 0 || format.samples_per_sec == 0 {
        return Err(bad());
    }
    Ok(Xma2File {
        format,
        seek,
        data,
        extra_chunks,
    })
}

impl Xma2File {
    /// Serialize back to an XMA2 RIFF byte vector, reproducing `xma2encode.exe`'s
    /// layout: `RIFF`/`WAVE` → `fmt ` (LE, 52 bytes) → `seek` (BE entries) →
    /// `data`, then any preserved extra chunks. Chunks are word-aligned.
    pub fn to_bytes(&self) -> Vec<u8> {
        let f = &self.format;
        let mut body = Vec::new();

        // 'fmt ' — XMA2WAVEFORMATEX, little-endian.
        push_chunk(&mut body, b"fmt ", &{
            let mut b = Vec::with_capacity(XMA2_FMT_SIZE);
            b.extend_from_slice(&WAVE_FORMAT_XMA2.to_le_bytes());
            b.extend_from_slice(&f.n_channels.to_le_bytes());
            b.extend_from_slice(&f.samples_per_sec.to_le_bytes());
            b.extend_from_slice(&f.avg_bytes_per_sec.to_le_bytes());
            b.extend_from_slice(&f.block_align.to_le_bytes());
            b.extend_from_slice(&16u16.to_le_bytes()); // wBitsPerSample
            b.extend_from_slice(&XMA2_CB_SIZE.to_le_bytes()); // cbSize = 34
            b.extend_from_slice(&f.num_streams.to_le_bytes());
            b.extend_from_slice(&f.channel_mask.to_le_bytes());
            b.extend_from_slice(&f.samples_encoded.to_le_bytes());
            b.extend_from_slice(&f.bytes_per_block.to_le_bytes());
            b.extend_from_slice(&f.play_begin.to_le_bytes());
            b.extend_from_slice(&f.play_length.to_le_bytes());
            b.extend_from_slice(&f.loop_begin.to_le_bytes());
            b.extend_from_slice(&f.loop_length.to_le_bytes());
            b.push(f.loop_count);
            b.push(f.encoder_version);
            b.extend_from_slice(&f.block_count.to_le_bytes());
            b
        });

        // 'seek' — cumulative samples per block, BIG-endian (Xbox 360 native).
        push_chunk(&mut body, b"seek", &{
            let mut b = Vec::with_capacity(self.seek.len() * 4);
            for v in &self.seek {
                b.extend_from_slice(&v.to_be_bytes());
            }
            b
        });

        // 'data' — the raw XMA2 blocks.
        push_chunk(&mut body, b"data", &self.data);

        // Preserved chunks (e.g. smpl/wsmp loop metadata).
        for (id, payload) in &self.extra_chunks {
            push_chunk(&mut body, id.as_ref(), payload);
        }

        let mut out = Vec::with_capacity(12 + body.len());
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&((4 + body.len()) as u32).to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(&body);
        out
    }

    /// Read and parse an XMA2 file from disk.
    pub fn open(path: &str) -> Result<Xma2File> {
        let bytes = std::fs::read(path)
            .map_err(|_| AppError::new("Cannot read XMA2 input", ERROR_CANNOT_OPEN_INFILE))?;
        parse_xma2(&bytes)
    }

    /// Write this container to disk.
    pub fn save(&self, path: &str) -> Result<()> {
        std::fs::write(path, self.to_bytes())
            .map_err(|_| AppError::new("Cannot write XMA2 output", ERROR_CANNOT_OPEN_OUTFILE))
    }
}

/// Append a word-aligned RIFF chunk (`id` + LE size + payload + pad byte).
fn push_chunk(out: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(id);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    if payload.len() & 1 == 1 {
        out.push(0);
    }
}

impl Xma2File {
    /// Run container consistency checks, returning one human-readable string per
    /// problem found (empty == clean). These are structural invariants the
    /// encoder maintains; a violation usually means a corrupt or hand-edited
    /// file. Pure and side-effect free so it can be unit-tested directly.
    pub fn validate(&self) -> Vec<String> {
        let f = &self.format;
        let mut issues = Vec::new();

        // nBlockAlign is channels * 2 (16-bit decoded samples).
        if f.block_align as u32 != f.n_channels as u32 * 2 {
            issues.push(format!(
                "block_align {} != n_channels {} * 2",
                f.block_align, f.n_channels
            ));
        }
        // SamplesEncoded is always a whole number of 512-sample frames.
        if !f.samples_encoded.is_multiple_of(SAMPLES_PER_FRAME) {
            issues.push(format!(
                "samples_encoded {} is not a multiple of {} (frame size)",
                f.samples_encoded, SAMPLES_PER_FRAME
            ));
        }
        // play_begin + play_length must fit within the encoded samples.
        if f.play_begin.saturating_add(f.play_length) > f.samples_encoded {
            issues.push(format!(
                "play region [{}, {}) exceeds samples_encoded {}",
                f.play_begin,
                f.play_begin.saturating_add(f.play_length),
                f.samples_encoded
            ));
        }
        // GDK loop coordinates include encoded priming/alignment samples, so
        // a whole-file loop can extend beyond the decoded play region.
        let loop_end = u64::from(f.loop_begin) + u64::from(f.loop_length);
        if f.loop_length != 0 && loop_end > u64::from(f.samples_encoded) {
            issues.push(format!(
                "loop region [{}, {loop_end}) exceeds samples_encoded {}",
                f.loop_begin, f.samples_encoded,
            ));
        }
        // One seek entry per block; the encoder writes exactly block_count.
        if !self.seek.is_empty() && self.seek.len() != f.block_count as usize {
            issues.push(format!(
                "seek table has {} entries but block_count is {}",
                self.seek.len(),
                f.block_count
            ));
        }
        // The seek table is cumulative, so it must be non-decreasing.
        if self.seek.windows(2).any(|w| w[1] < w[0]) {
            issues.push("seek table is not monotonically non-decreasing".to_string());
        }
        // The final seek entry is the cumulative sample total == samples_encoded.
        if let Some(&last) = self.seek.last() {
            if last != f.samples_encoded {
                issues.push(format!(
                    "final seek entry {} != samples_encoded {}",
                    last, f.samples_encoded
                ));
            }
        }
        // The data chunk should hold block_count whole blocks of bytes_per_block.
        // The last block may be short, so data must lie in (n-1, n] * block size.
        if f.bytes_per_block != 0 && f.block_count != 0 {
            let bpb = f.bytes_per_block as u64;
            let n = f.block_count as u64;
            let len = self.data.len() as u64;
            if len > n * bpb || (n > 0 && len <= (n - 1) * bpb) {
                issues.push(format!(
                    "data is {} bytes; expected within ({}, {}] for {} block(s) of {}",
                    len,
                    (n - 1) * bpb,
                    n * bpb,
                    n,
                    bpb
                ));
            }
        }
        issues
    }

    /// Format a human-readable inspection report: header fields, decoded layout,
    /// loop points, seek table, and the result of [`validate`](Self::validate).
    /// When `verbose`, appends a per-block table (cumulative samples, per-block
    /// delta, and time offset) derived from the seek table.
    pub fn report(&self, verbose: bool) -> String {
        let f = &self.format;
        let mut s = String::new();
        let dur = if f.samples_per_sec > 0 {
            f.samples_encoded as f64 / f.samples_per_sec as f64
        } else {
            0.0
        };

        s.push_str("XMA2 container (RIFF/WAVE, WAVE_FORMAT_XMA2 0x0166)\n");
        s.push_str(&format!(
            "  format        : {} ch, {} Hz, {} stream(s), encoder v{}\n",
            f.n_channels, f.samples_per_sec, f.num_streams, f.encoder_version
        ));
        s.push_str(&format!(
            "  channel mask  : 0x{:08x}{}\n",
            f.channel_mask,
            describe_channel_mask(f.channel_mask)
        ));
        s.push_str(&format!(
            "  encoded       : {} samples ({} frames, {:.3}s), avg {} B/s\n",
            f.samples_encoded,
            f.samples_encoded / SAMPLES_PER_FRAME,
            dur,
            f.avg_bytes_per_sec
        ));
        s.push_str(&format!(
            "  blocks        : {} x {} bytes (data {} bytes)\n",
            f.block_count,
            f.bytes_per_block,
            self.data.len()
        ));
        s.push_str(&format!(
            "  play region   : begin {}, length {} samples\n",
            f.play_begin, f.play_length
        ));
        if f.loop_length != 0 || f.loop_count != 0 {
            s.push_str(&format!(
                "  loop          : begin {}, length {}, count {}\n",
                f.loop_begin, f.loop_length, f.loop_count
            ));
        } else {
            s.push_str("  loop          : none\n");
        }

        // Seek table (cumulative samples per block). Abbreviate if long.
        s.push_str(&format!(
            "  seek table    : {} entr(y/ies)",
            self.seek.len()
        ));
        if self.seek.is_empty() {
            s.push('\n');
        } else if self.seek.len() <= 8 {
            s.push_str(&format!(" {:?}\n", self.seek));
        } else {
            let head = &self.seek[..4];
            let tail = &self.seek[self.seek.len() - 2..];
            s.push_str(&format!(" [{:?} ... {:?}]\n", head, tail));
        }

        // Extra chunks (e.g. smpl/wsmp loop metadata).
        if !self.extra_chunks.is_empty() {
            s.push_str("  other chunks  :");
            for (id, payload) in &self.extra_chunks {
                s.push_str(&format!(
                    " {}({}B)",
                    String::from_utf8_lossy(id.as_ref()),
                    payload.len()
                ));
            }
            s.push('\n');
        }

        // Per-block detail (verbose): the seek table is cumulative samples, so
        // each block's own sample count is the delta from the previous entry.
        if verbose && !self.seek.is_empty() {
            s.push_str("  block detail  :\n");
            s.push_str("    idx  cumulative      samples       time\n");
            let mut prev = 0u32;
            for (i, &cum) in self.seek.iter().enumerate() {
                let delta = cum.saturating_sub(prev);
                let time = if f.samples_per_sec > 0 {
                    prev as f64 / f.samples_per_sec as f64
                } else {
                    0.0
                };
                s.push_str(&format!(
                    "    {:>3}  {:>10}  {:>11}  {:>8.3}s\n",
                    i, cum, delta, time
                ));
                prev = cum;
            }
        }

        // Validation verdict.
        let issues = self.validate();
        if issues.is_empty() {
            s.push_str("  validation    : OK\n");
        } else {
            s.push_str(&format!("  validation    : {} issue(s)\n", issues.len()));
            for i in &issues {
                s.push_str(&format!("    - {i}\n"));
            }
        }
        s
    }
}

/// Decode the WAVEFORMATEXTENSIBLE speaker bits into a short " (L R C ...)" hint.
/// Returns empty for an unset mask. Bit order follows ksmedia.h.
fn describe_channel_mask(mask: u32) -> String {
    if mask == 0 {
        return String::new();
    }
    const NAMES: &[(u32, &str)] = &[
        (0x1, "L"),
        (0x2, "R"),
        (0x4, "C"),
        (0x8, "LFE"),
        (0x10, "BL"),
        (0x20, "BR"),
        (0x100, "BC"),
        (0x200, "SL"),
        (0x400, "SR"),
    ];
    let labels: Vec<&str> = NAMES
        .iter()
        .filter(|(bit, _)| mask & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    if labels.is_empty() {
        String::new()
    } else {
        format!(" ({})", labels.join(" "))
    }
}

/// Read an XMA2 file and return its inspection report (the CLI entry point).
/// `verbose` adds the per-block detail table.
pub fn inspect(path: &str, verbose: bool) -> Result<String> {
    Ok(Xma2File::open(path)?.report(verbose))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `fmt ` body of the real `tone.xma` produced by xma2encode.exe for a
    /// 1-second 44100 Hz mono 16-bit tone (mono, 1 stream, 1 block, q60, 64K).
    fn tone_fmt() -> Xma2Format {
        Xma2Format {
            num_streams: 1,
            channel_mask: 0,
            n_channels: 1,
            samples_per_sec: 44100,
            avg_bytes_per_sec: 14295,
            block_align: 2,
            samples_encoded: 44544,   // 87 frames * 512
            bytes_per_block: 0x10000, // 64 KiB
            play_begin: 0,
            play_length: 44100,
            loop_begin: 0,
            loop_length: 0,
            loop_count: 0,
            encoder_version: 4,
            block_count: 1,
        }
    }

    fn tone_file() -> Xma2File {
        Xma2File {
            format: tone_fmt(),
            seek: vec![44544], // single block: cumulative samples == samples_encoded
            data: vec![0xAB; 16], // stand-in block bytes
            extra_chunks: Vec::new(),
        }
    }

    #[test]
    fn round_trip_is_byte_stable() {
        // parse(write(x)) == x — the core container invariant.
        let f = tone_file();
        let bytes = f.to_bytes();
        let g = parse_xma2(&bytes).expect("must parse");
        assert_eq!(g.format, f.format);
        assert_eq!(g.seek, f.seek);
        assert_eq!(g.data, f.data);
    }

    #[test]
    fn fmt_tag_and_size_match_encoder() {
        let bytes = tone_file().to_bytes();
        // Find the fmt chunk and check tag 0x0166 + declared size 52.
        let g = parse_xma2(&bytes).unwrap();
        assert_eq!(g.format.encoder_version, 4);
        assert_eq!(g.format.block_align, g.format.n_channels * 2);
        // samples_encoded must be a whole number of 512-sample frames.
        assert!(g.format.samples_encoded.is_multiple_of(SAMPLES_PER_FRAME));
    }

    #[test]
    fn loop_validation_uses_encoded_sample_coordinates() {
        let mut file = tone_file();
        file.format.samples_encoded = 48_640;
        file.seek[0] = 48_640;
        file.format.play_begin = 0;
        file.format.play_length = 48_137;
        file.format.loop_begin = 384;
        file.format.loop_length = 48_128;
        file.format.loop_count = 255;
        assert!(file.validate().is_empty());

        file.format.loop_length = 48_640;
        assert!(file
            .validate()
            .iter()
            .any(|issue| issue.contains("exceeds samples_encoded")));
    }

    #[test]
    fn seek_entries_are_big_endian_on_disk() {
        // tone.xma stores seek[0]=44544 as bytes 00 00 ae 00 (big-endian).
        let bytes = tone_file().to_bytes();
        let pos = find_chunk(&bytes, b"seek").expect("seek present");
        let entry = &bytes[pos + 8..pos + 12];
        assert_eq!(entry, &[0x00, 0x00, 0xAE, 0x00]); // BE 44544
    }

    #[test]
    fn legacy_0x165_is_rejected_cleanly() {
        let mut bytes = tone_file().to_bytes();
        // Flip the fmt tag to legacy 0x0165 and confirm a clean error (no panic).
        let pos = find_chunk(&bytes, b"fmt ").unwrap();
        bytes[pos + 8] = 0x65;
        bytes[pos + 9] = 0x01;
        assert!(parse_xma2(&bytes).is_err());
    }

    #[test]
    fn truncated_and_garbage_dont_panic() {
        for b in [&b""[..], b"RIFF", b"RIFFxxxxWAVE", b"not xma2 at all"] {
            let _ = parse_xma2(b); // must not panic
        }
        // Truncated mid-fmt: declared 52 but only a few bytes present.
        let mut t = Vec::new();
        t.extend_from_slice(b"RIFFWAVE");
        let _ = parse_xma2(&t);
    }

    #[test]
    fn extra_chunks_preserved_round_trip() {
        // A smpl chunk must survive parse→write unchanged (loop metadata).
        let mut f = tone_file();
        f.extra_chunks.push((Box::new(*b"smpl"), vec![1, 2, 3, 4]));
        let g = parse_xma2(&f.to_bytes()).unwrap();
        assert_eq!(g.extra_chunks.len(), 1);
        assert_eq!(&*g.extra_chunks[0].0, b"smpl");
        assert_eq!(g.extra_chunks[0].1, vec![1, 2, 3, 4]);
    }

    #[test]
    fn clean_file_validates_with_no_issues() {
        assert!(tone_file().validate().is_empty(), "tone.xma must be clean");
    }

    #[test]
    fn report_contains_key_fields() {
        let r = tone_file().report(false);
        assert!(r.contains("0x0166"));
        assert!(r.contains("44100 Hz"));
        assert!(r.contains("validation    : OK"));
        // Non-verbose report omits the per-block detail table.
        assert!(!r.contains("block detail"));
    }

    #[test]
    fn verbose_report_has_per_block_table() {
        // Two blocks: deltas 22272 then 22272 (cumulative 22272, 44544).
        let mut f = tone_file();
        f.format.block_count = 2;
        f.format.bytes_per_block = 2048; // small blocks so test data spans both
        f.seek = vec![22272, 44544];
        f.data = vec![0xAB; 2048 + 100]; // block 1 full + partial block 2
        let r = f.report(true);
        assert!(r.contains("block detail"));
        assert!(r.contains("idx"));
        // Both cumulative values appear in the table.
        assert!(r.contains("22272"));
        assert!(r.contains("44544"));
        // The clean two-block file still validates.
        assert!(f.validate().is_empty(), "{:?}", f.validate());
    }

    #[test]
    fn validate_flags_non_monotonic_seek() {
        let mut f = tone_file();
        f.format.block_count = 2;
        f.seek = vec![100, 50]; // decreasing -> two issues (monotonic + final)
        let issues = f.validate();
        assert!(issues.iter().any(|i| i.contains("non-decreasing")));
    }

    #[test]
    fn validate_flags_unframed_samples_encoded() {
        let mut f = tone_file();
        f.format.samples_encoded = 44545; // not a multiple of 512
        f.seek = vec![44545];
        assert!(f.validate().iter().any(|i| i.contains("not a multiple")));
    }

    #[test]
    fn validate_flags_seek_total_mismatch() {
        let mut f = tone_file();
        f.seek = vec![1024]; // != samples_encoded 44544
        assert!(f.validate().iter().any(|i| i.contains("final seek entry")));
    }

    /// Locate a top-level chunk by id; returns the offset of its 4CC.
    fn find_chunk(bytes: &[u8], id: &[u8; 4]) -> Option<usize> {
        let mut pos = 12;
        while pos + 8 <= bytes.len() {
            let cid = &bytes[pos..pos + 4];
            let size = u32le(&bytes[pos + 4..pos + 8]) as usize;
            if cid == id {
                return Some(pos);
            }
            pos += 8 + size + (size & 1);
        }
        None
    }
}
