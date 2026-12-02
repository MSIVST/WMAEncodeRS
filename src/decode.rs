//! Decode WMA (ASF) -> WAV PCM via `IWMSyncReader`, giving WMAEncodeRS a
//! bidirectional WMA <-> WAV capability.
//!
//! Only `.wma` (ASF) input is supported here: `IWMSyncReader` opens ASF, not the
//! RIFF/XWMA container, so `.xwma` decoding is rejected with a clear message.
//!
//! FFI/COM boundary -> `unsafe` is allowed here; blocks carry SAFETY notes.
#![allow(unsafe_code)]

use std::io::Write as _;

use windows::core::{HRESULT, PCWSTR};
use windows::Win32::Media::Audio::WAVEFORMATEX;
use windows::Win32::Media::WindowsMediaFormat::{
    INSSBuffer, IWMOutputMediaProps, IWMSyncReader, WMCreateSyncReader, WM_MEDIA_TYPE,
};

use crate::util::{AppError, Result, ERROR_CANNOT_OPEN_INFILE, ERROR_CANNOT_OPEN_OUTFILE};

const NS_E_NO_MORE_SAMPLES: HRESULT = HRESULT(0xC00D_0BCFu32 as i32);

pub struct PcmFormat {
    pub channels: u16,
    pub sample_rate: u32,
    pub bits: u16,
}

/// Decode `input` (.wma) to a PCM WAV at `output`. Returns the PCM format.
pub fn wma_to_wav(input: &str, output: &str, verbose: bool) -> Result<()> {
    if input.to_lowercase().ends_with(".xwma") {
        return Err(AppError::new(
            "xWMA decoding is not supported (only .wma input can be decoded)",
            ERROR_CANNOT_OPEN_INFILE,
        ));
    }

    let wpath: Vec<u16> = input.encode_utf16().chain(std::iter::once(0)).collect();

    // SAFETY: standard WMF sync-reader usage; `reader` owns the file and is
    // released on Close / when it drops.
    let (fmt, data) = unsafe {
        let reader: IWMSyncReader = WMCreateSyncReader(None, 0)
            .map_err(|_| AppError::new("Cannot create WMA reader", ERROR_CANNOT_OPEN_INFILE))?;
        reader
            .Open(PCWSTR(wpath.as_ptr()))
            .map_err(|_| AppError::new("Not a valid WMA/ASF file", ERROR_CANNOT_OPEN_INFILE))?;

        // Output 0 is the audio output; its default media type is PCM.
        let props: IWMOutputMediaProps = reader.GetOutputProps(0)?;
        let mut size: u32 = 0;
        props.GetMediaType(std::ptr::null_mut(), &mut size)?;
        let mut storage = vec![0u64; (size as usize).div_ceil(8)];
        let pmt = storage.as_mut_ptr() as *mut WM_MEDIA_TYPE;
        props.GetMediaType(pmt, &mut size)?;
        if (*pmt).cbFormat < std::mem::size_of::<WAVEFORMATEX>() as u32 {
            return Err(AppError::new(
                "WMA input has no PCM output format",
                ERROR_CANNOT_OPEN_INFILE,
            ));
        }
        let wave = (*pmt).pbFormat as *const WAVEFORMATEX;
        let fmt = PcmFormat {
            channels: (*wave).nChannels,
            sample_rate: (*wave).nSamplesPerSec,
            bits: (*wave).wBitsPerSample,
        };

        let mut data: Vec<u8> = Vec::new();
        loop {
            let mut sample: Option<INSSBuffer> = None;
            let (mut t, mut d, mut fl, mut on, mut sn) = (0u64, 0u64, 0u32, 0u32, 0u16);
            match reader.GetNextSample(1, &mut sample, &mut t, &mut d, &mut fl, &mut on, &mut sn) {
                Ok(()) => {}
                Err(e) if e.code() == NS_E_NO_MORE_SAMPLES => break,
                Err(e) => return Err(e.into()),
            }
            let buf = match sample {
                Some(b) => b,
                None => break,
            };
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut len: u32 = 0;
            buf.GetBufferAndLength(&mut ptr, &mut len)?;
            // SAFETY: ptr/len describe `buf`'s buffer for this scope.
            data.extend_from_slice(std::slice::from_raw_parts(ptr, len as usize));
        }
        reader.Close()?;
        (fmt, data)
    };

    write_wav(output, &fmt, &data)?;
    if verbose {
        let _ = writeln!(
            std::io::stderr(),
            "decoded: {} Hz, {} ch, {}-bit PCM, {} bytes",
            fmt.sample_rate,
            fmt.channels,
            fmt.bits,
            data.len()
        );
    }
    Ok(())
}

fn write_wav(path: &str, fmt: &PcmFormat, data: &[u8]) -> Result<()> {
    let block_align = (fmt.channels as u32) * (fmt.bits as u32 / 8);
    let avg = fmt.sample_rate * block_align;
    let data_size = data.len() as u32;

    let mut out: Vec<u8> = Vec::with_capacity(46 + data.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(38 + data_size).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&18u32.to_le_bytes()); // WAVEFORMATEX (incl. cbSize)
    out.extend_from_slice(&1u16.to_le_bytes()); // WAVE_FORMAT_PCM
    out.extend_from_slice(&fmt.channels.to_le_bytes());
    out.extend_from_slice(&fmt.sample_rate.to_le_bytes());
    out.extend_from_slice(&avg.to_le_bytes());
    out.extend_from_slice(&(block_align as u16).to_le_bytes());
    out.extend_from_slice(&fmt.bits.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // cbSize
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_size.to_le_bytes());
    out.extend_from_slice(data);

    std::fs::write(path, &out)
        .map_err(|_| AppError::new("Cannot write WAV output", ERROR_CANNOT_OPEN_OUTFILE))?;
    Ok(())
}
