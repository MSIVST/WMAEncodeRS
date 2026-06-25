//! Decode xWMA (RIFF/XWMA) -> WAV.
//!
//! `IWMSyncReader` cannot open the RIFF/XWMA container, so we reconstruct an ASF
//! from the xWMA packets: pick the matching WMA2 stream config from the system
//! (it carries the codec private data the bare xWMA `fmt` omits) and write the
//! pre-compressed packets with `IWMWriterAdvanced::WriteStreamSample`. The
//! resulting ASF is then decoded to WAV by the normal WMA->WAV path.
//!
//! FFI/COM boundary -> `unsafe` is allowed here; blocks carry SAFETY notes.
#![allow(unsafe_code)]

use windows::core::{Interface, PCWSTR};
use windows::Win32::Media::WindowsMediaFormat::{
    WMCreateProfileManager, WMCreateWriter, IWMCodecInfo3, IWMProfile, IWMProfileManager,
    IWMStreamConfig, IWMWriter, IWMWriterAdvanced, INSSBuffer, WMMEDIATYPE_Audio, WMT_VER_9_0,
    WM_SF_CLEANPOINT,
};

use crate::encoder::{get_codec_format, Wformat, WmaCodec, INVALID_INDEX};
use crate::util::{AppError, Result, ERROR_CANNOT_OPEN_INFILE};

const WAVE_FORMAT_WMAUDIO2: u16 = 0x0161;

fn u16le(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}
fn u32le(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

pub struct XwmaFile {
    channels: u16,
    sample_rate: u32,
    avg_bytes_per_sec: u32,
    block_align: u16, // = WMA packet size
    dpds: Vec<u32>,
    data: Vec<u8>,
}

/// Parse a RIFF/XWMA byte slice into its fields (pure; fuzz/test entry point).
pub fn parse_xwma(bytes: &[u8]) -> Result<XwmaFile> {
    let bad = || AppError::new("Not a valid xWMA (RIFF/XWMA) file", ERROR_CANNOT_OPEN_INFILE);
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"XWMA" {
        return Err(bad());
    }
    let (mut channels, mut sample_rate, mut avg, mut block_align, mut tag) = (0u16, 0u32, 0u32, 0u16, 0u16);
    let mut dpds: Vec<u32> = Vec::new();
    let mut data: Vec<u8> = Vec::new();

    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let mut size = u32le(&bytes[pos + 4..pos + 8]) as usize;
        let body = pos + 8;
        if body + size > bytes.len() {
            size = bytes.len() - body; // tolerate truncated trailing chunk
        }
        let chunk = &bytes[body..body + size];
        if id == b"fmt " && size >= 16 {
            tag = u16le(&chunk[0..2]);
            channels = u16le(&chunk[2..4]);
            sample_rate = u32le(&chunk[4..8]);
            avg = u32le(&chunk[8..12]);
            block_align = u16le(&chunk[12..14]);
        } else if id == b"dpds" {
            dpds = chunk.chunks_exact(4).map(u32le).collect();
        } else if id == b"data" {
            data = chunk.to_vec();
        }
        pos = body + size + (size & 1); // chunks are word-aligned
    }

    if tag != WAVE_FORMAT_WMAUDIO2 {
        return Err(AppError::new(
            "xWMA input is not WMA2 (only standard xWMA is supported)",
            ERROR_CANNOT_OPEN_INFILE,
        ));
    }
    if channels == 0 || sample_rate == 0 || block_align == 0 || data.is_empty() {
        return Err(bad());
    }
    Ok(XwmaFile { channels, sample_rate, avg_bytes_per_sec: avg, block_align, dpds, data })
}

pub fn xwma_to_wav(input: &str, output: &str, verbose: bool) -> Result<()> {
    let bytes = std::fs::read(input)
        .map_err(|_| AppError::new("Cannot read xWMA input", ERROR_CANNOT_OPEN_INFILE))?;
    let x = parse_xwma(&bytes)?;

    let bitrate_kbps = (x.avg_bytes_per_sec as i64 * 8 / 1000) as i32;
    let pcm_block_align = (x.channels as u64) * 2; // xWMA decodes to 16-bit

    let pid = std::process::id();
    let asf = std::env::temp_dir()
        .join(format!("wmaenc_xdec_{pid}.wma"))
        .to_string_lossy()
        .into_owned();

    // SAFETY: standard WMF writer usage; objects are released on drop / EndWriting.
    unsafe {
        let pm: IWMProfileManager = WMCreateProfileManager()?;
        let ci: IWMCodecInfo3 = pm.cast()?;

        // Find the WMA2 CBR stream config matching the xWMA's rate/channels/bitrate.
        let mut req = Wformat {
            n_channels: x.channels as u32,
            sample_rate: x.sample_rate,
            bits_per_sample: 16,
        };
        let mut tc = INVALID_INDEX;
        let mut tf = INVALID_INDEX;
        if !get_codec_format(&ci, WmaCodec::Standard, false, 1, bitrate_kbps, &mut req, &mut tc, &mut tf)? {
            return Err(AppError::new(
                "No matching WMA2 format for this xWMA (rate/channels/bitrate)",
                ERROR_CANNOT_OPEN_INFILE,
            ));
        }
        let sc: IWMStreamConfig = ci.GetCodecFormat(&WMMEDIATYPE_Audio, tc, tf)?;
        sc.SetStreamNumber(1)?;

        let profile: IWMProfile = pm.CreateEmptyProfile(WMT_VER_9_0)?;
        profile.AddStream(&sc)?;

        let writer: IWMWriter = WMCreateWriter(None)?;
        writer.SetProfile(&profile)?;
        let adv: IWMWriterAdvanced = writer.cast()?;

        let wasf: Vec<u16> = asf.encode_utf16().chain(std::iter::once(0)).collect();
        writer.SetOutputFilename(PCWSTR(wasf.as_ptr()))?;
        writer.BeginWriting()?;

        let mut prev_bytes: u64 = 0;
        for (i, chunk) in x.data.chunks(x.block_align as usize).enumerate() {
            let cum = *x.dpds.get(i).unwrap_or(&0) as u64;
            let denom = pcm_block_align * x.sample_rate as u64;
            let start = (prev_bytes as u128 * 10_000_000u128 / denom as u128) as u64;
            let end = (cum as u128 * 10_000_000u128 / denom as u128) as u64;
            let dur = end.saturating_sub(start);

            let buf: INSSBuffer = writer.AllocateSample(chunk.len() as u32)?;
            let p = buf.GetBuffer()?;
            // SAFETY: p points at a buffer of at least chunk.len() bytes.
            std::ptr::copy_nonoverlapping(chunk.as_ptr(), p, chunk.len());
            buf.SetLength(chunk.len() as u32)?;
            adv.WriteStreamSample(1, start, 0, dur, WM_SF_CLEANPOINT.0 as u32, &buf)?;
            prev_bytes = cum;
        }
        writer.EndWriting()?;
    }

    crate::decode::wma_to_wav(&asf, output, verbose)?;
    let _ = std::fs::remove_file(&asf);
    Ok(())
}
