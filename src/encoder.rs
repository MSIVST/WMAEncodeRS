//! WMA encoder built on the Windows Media Format SDK (wmvcore.dll).
//! Mirrors WMAencoder.cpp / WMAencoder.h.
//!
//! This is the ONLY module permitted to use `unsafe` (the crate root denies it
//! everywhere else). All `unsafe` here is the unavoidable FFI/COM boundary of
//! the Windows Media Format SDK; each block is justified with a `SAFETY` note.
#![allow(unsafe_code)]

use windows::core::{Interface, PCWSTR};
use windows::Win32::Media::Audio::{WAVEFORMATEX, WAVEFORMATEXTENSIBLE};
use windows::Win32::Media::WindowsMediaFormat::*;
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW, VS_FIXEDFILEINFO,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
use windows::Win32::System::Threading::{GetCurrentProcess, SetPriorityClass, IDLE_PRIORITY_CLASS};

use crate::util::{guess_channel_mask, AppError, Result, ERROR_ENCODER};

/// RAII COM apartment guard. Initializes STA on creation, uninitializes on drop.
/// Must outlive every COM object used by the program.
pub struct ComGuard;

/// Initialize the COM apartment (single-threaded), mirroring the original
/// `XInit`/`CoInitialize`. The returned guard restores state when dropped.
pub fn initialize_com() -> Result<ComGuard> {
    // SAFETY: standard COM initialization; balanced by CoUninitialize in Drop.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .map_err(|_| AppError::new("COM initialization failed", ERROR_ENCODER))?;
    }
    Ok(ComGuard)
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        // SAFETY: balances the CoInitializeEx performed in initialize_com.
        unsafe { CoUninitialize() };
    }
}

/// Set the console output code page to UTF-8 so our UTF-8 text (filenames,
/// tag values, etc.) renders correctly instead of as mojibake on a legacy
/// code-page console. Harmless when output is redirected to a file/pipe.
pub fn set_console_utf8() {
    use windows::Win32::System::Console::SetConsoleOutputCP;
    const CP_UTF8: u32 = 65001;
    // SAFETY: SetConsoleOutputCP just sets a per-console attribute.
    unsafe {
        let _ = SetConsoleOutputCP(CP_UTF8);
    }
}

/// Lower this process to idle priority (mirrors setIdlePriority).
pub fn set_idle_priority() {
    // SAFETY: GetCurrentProcess yields a pseudo-handle; SetPriorityClass on it
    // cannot fail in a way we need to handle.
    unsafe {
        let _ = SetPriorityClass(GetCurrentProcess(), IDLE_PRIORITY_CLASS);
    }
}

pub const INVALID_INDEX: u32 = 0x7FFF_FFFF;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WmaCodec {
    Voice = 0xA,
    Standard = 0x161,
    Professional = 0x162,
    Lossless = 0x163,
}

/// Real or requested audio format (mirrors WMAencoder::Wformat).
#[derive(Clone, Copy, Default)]
pub struct Wformat {
    pub n_channels: u32,
    pub sample_rate: u32,
    pub bits_per_sample: u32,
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Two-step GetMediaType into an 8-byte-aligned buffer.
/// Returns the backing storage (keep alive) and a pointer to the media type.
pub(crate) unsafe fn read_media_type<F>(getf: F) -> Result<(Vec<u64>, *mut WM_MEDIA_TYPE)>
where
    F: Fn(*mut WM_MEDIA_TYPE, *mut u32) -> windows::core::Result<()>,
{
    let mut size: u32 = 0;
    getf(std::ptr::null_mut(), &mut size)?;
    let words = (size as usize).div_ceil(8);
    let mut buf = vec![0u64; words.max(1)];
    let p = buf.as_mut_ptr() as *mut WM_MEDIA_TYPE;
    let mut size2 = size;
    getf(p, &mut size2)?;
    Ok((buf, p))
}

pub struct WmaEncoder {
    profile_manager: IWMProfileManager,
    writer: Option<IWMWriter>,
    preprocess: Option<IWMWriterPreprocess>,

    sample_time: f64, // 100-ns running total
    sample_rate: u32,
    sample_size: u32, // channels * bytes/sample (input)
    convert_1ch_to_2: bool,
}

impl WmaEncoder {
    pub fn new() -> Result<Self> {
        let profile_manager: IWMProfileManager = unsafe { WMCreateProfileManager()? };
        Ok(WmaEncoder {
            profile_manager,
            writer: None,
            preprocess: None,
            sample_time: 0.0,
            sample_rate: 0,
            sample_size: 0,
            convert_1ch_to_2: false,
        })
    }

    fn channels_after_upconvert(&self, ch: u32) -> u32 {
        if self.convert_1ch_to_2 {
            2
        } else {
            ch
        }
    }

    pub fn open(
        &mut self,
        codec: WmaCodec,
        is_vbr: bool,
        num_passes: i32,
        qb: i32,
        wav: &Wformat,
        wma: &mut Wformat,
    ) -> Result<bool> {
        let codec_info: IWMCodecInfo3 = self.profile_manager.cast()?;

        let mut target_codec = INVALID_INDEX;
        let mut target_format = INVALID_INDEX;
        if !get_codec_format(
            &codec_info,
            codec,
            is_vbr,
            num_passes,
            qb,
            wma,
            &mut target_codec,
            &mut target_format,
        )? {
            return Ok(false);
        }

        if wav.n_channels == 1 && wma.n_channels == 2 {
            self.convert_1ch_to_2 = true;
        }

        let stream_config: IWMStreamConfig =
            unsafe { codec_info.GetCodecFormat(&WMMEDIATYPE_Audio, target_codec, target_format)? };
        unsafe { stream_config.SetStreamNumber(1)? };

        let profile: IWMProfile = unsafe { self.profile_manager.CreateEmptyProfile(WMT_VER_9_0)? };
        unsafe { profile.AddStream(&stream_config)? };

        let writer: IWMWriter = unsafe { WMCreateWriter(None)? };
        unsafe { writer.SetProfile(&profile)? };

        let input_count = unsafe { writer.GetInputCount()? };
        if input_count == 0 {
            return Err(AppError::new("WMA encoder: no inputs", ERROR_ENCODER));
        }

        let input_props: IWMInputMediaProps = unsafe { writer.GetInputProps(0)? };
        let (_storage, ptype) = unsafe { read_media_type(|p, c| input_props.GetMediaType(p, c)) }?;

        unsafe {
            if (*ptype).cbFormat < std::mem::size_of::<WAVEFORMATEX>() as u32 {
                return Err(AppError::new(
                    "WMA encoder: bad input media type",
                    ERROR_ENCODER,
                ));
            }
            let wave = (*ptype).pbFormat as *mut WAVEFORMATEX;

            let mut chg = false;
            let target_channels = self.channels_after_upconvert(wav.n_channels);
            if (*wave).nSamplesPerSec != wav.sample_rate
                || (*wave).wBitsPerSample as u32 != wav.bits_per_sample
                || (*wave).nChannels as u32 != target_channels
            {
                (*wave).nSamplesPerSec = wav.sample_rate;
                (*wave).wBitsPerSample = wav.bits_per_sample as u16;
                (*wave).nChannels = target_channels as u16;
                (*wave).nBlockAlign = ((*wave).wBitsPerSample / 8) * (*wave).nChannels;
                (*wave).nAvgBytesPerSec = (*wave).nBlockAlign as u32 * (*wave).nSamplesPerSec;
                chg = true;
            }
            if (*wave).wFormatTag == 0xFFFE /* WAVE_FORMAT_EXTENSIBLE */ && (*wave).cbSize >= 22 {
                let wave_ex = (*ptype).pbFormat as *mut WAVEFORMATEXTENSIBLE;
                (*wave_ex).dwChannelMask = guess_channel_mask((*wave).nChannels as u32);
                (*wave_ex).Samples.wValidBitsPerSample = (*wave).wBitsPerSample;
                chg = true;
            }
            if chg {
                input_props.SetMediaType(ptype)?;
                writer.SetInputProps(0, &input_props)?;
            }

            let fmt_count = writer.GetInputFormatCount(0)?;
            if fmt_count == 0 {
                return Err(AppError::new(
                    "WMA encoder: no input formats",
                    ERROR_ENCODER,
                ));
            }
        }

        self.sample_rate = wav.sample_rate;
        self.sample_size = wav.n_channels * (wav.bits_per_sample / 8);
        self.writer = Some(writer);
        Ok(true)
    }

    pub fn start(&mut self, filename: &str) -> Result<()> {
        let writer = self.writer.as_ref().expect("writer");
        let wfile = to_wide(filename);
        unsafe {
            writer.SetOutputFilename(PCWSTR(wfile.as_ptr()))?;
            writer.BeginWriting()?;
        }
        self.sample_time = 0.0;
        Ok(())
    }

    pub fn close(&mut self) -> Result<()> {
        if let Some(writer) = self.writer.take() {
            unsafe { writer.EndWriting()? };
        }
        Ok(())
    }

    pub fn start_preprocess(&mut self) -> Result<()> {
        let writer = self.writer.as_ref().expect("writer");
        let pp: IWMWriterPreprocess = writer.cast()?;
        unsafe {
            let _max = pp.GetMaxPreprocessingPasses(0, 0)?;
            pp.SetNumPreprocessingPasses(0, 0, 1)?;
            pp.BeginPreprocessingPass(0, 0)?;
        }
        self.preprocess = Some(pp);
        self.sample_time = 0.0;
        Ok(())
    }

    pub fn end_preprocess(&mut self) -> Result<()> {
        if let Some(pp) = self.preprocess.take() {
            unsafe { pp.EndPreprocessingPass(0, 0)? };
        }
        self.sample_time = 0.0;
        Ok(())
    }

    pub fn write(&mut self, arr: &[u8], n_samples: u32) -> Result<()> {
        self.xwrite(arr, n_samples, false)
    }

    pub fn preprocess(&mut self, arr: &[u8], n_samples: u32) -> Result<()> {
        self.xwrite(arr, n_samples, true)
    }

    fn xwrite(&mut self, arr: &[u8], n_samples: u32, preproc: bool) -> Result<()> {
        let writer = self.writer.as_ref().expect("writer");
        let mult = if self.convert_1ch_to_2 { 2 } else { 1 };
        let len = n_samples * self.sample_size * mult;

        unsafe {
            let pbuff: INSSBuffer = writer.AllocateSample(len)?;
            let buff = pbuff.GetBuffer()?;
            let ss = self.sample_size as usize;
            if self.convert_1ch_to_2 {
                for i in 0..n_samples as usize {
                    for b in 0..ss {
                        let src = *arr.get_unchecked(b + ss * i);
                        *buff.add(b + 2 * ss * i) = src;
                        *buff.add(b + ss + 2 * ss * i) = src;
                    }
                }
            } else {
                std::ptr::copy_nonoverlapping(arr.as_ptr(), buff, len as usize);
            }
            pbuff.SetLength(len)?;

            let cnstime = (self.sample_time + 0.5) as u64;
            if preproc {
                let pp = self.preprocess.as_ref().expect("preprocess");
                pp.PreprocessSample(0, cnstime, 0, &pbuff)?;
            } else {
                writer.WriteSample(0, cnstime, 0, &pbuff)?;
            }
        }

        self.sample_time += n_samples as f64 * 10_000_000.0 / self.sample_rate as f64;
        Ok(())
    }

    /// Add a string attribute (mirrors addTag). Fixes the original bug: the
    /// WMT_TYPE_STRING length now includes the terminating NUL.
    pub fn add_tag(&self, name: &str, value: &str) -> bool {
        let writer = match self.writer.as_ref() {
            Some(w) => w,
            None => return false,
        };
        let header_info: IWMHeaderInfo3 = match writer.cast() {
            Ok(h) => h,
            Err(_) => return false,
        };
        let wname = to_wide(name);
        let wvalue = to_wide(value); // includes trailing NUL
        let cb = (wvalue.len() * std::mem::size_of::<u16>()) as u16; // bug fix: +NUL
        let bytes =
            unsafe { std::slice::from_raw_parts(wvalue.as_ptr() as *const u8, cb as usize) };
        let mut index: u16 = 0;
        unsafe {
            writer.cast::<IWMHeaderInfo3>().ok();
            header_info
                .AddAttribute(
                    0,
                    PCWSTR(wname.as_ptr()),
                    &mut index,
                    WMT_TYPE_STRING,
                    0,
                    bytes,
                )
                .is_ok()
        }
    }

    pub fn print_formats() -> Result<()> {
        use std::fmt::Write as _;
        use std::io::Write as _;

        let pm: IWMProfileManager = unsafe { WMCreateProfileManager()? };
        let codec_info: IWMCodecInfo3 = pm.cast()?;
        let codec_count = unsafe { codec_info.GetCodecInfoCount(&WMMEDIATYPE_Audio)? };

        // Accumulate into a buffer and write once, so a closed pipe (e.g.
        // `--print-formats | head`) ends cleanly instead of panicking.
        let mut out = String::new();
        if let Some(runtime) = unsafe { windows_media_runtime_info() } {
            let _ = writeln!(out, "Windows Media runtime:");
            let _ = writeln!(out, "  DLL: {}", runtime.path);
            let _ = writeln!(
                out,
                "  File version: {}",
                runtime.version.as_deref().unwrap_or("unavailable")
            );
        } else {
            let _ = writeln!(
                out,
                "Windows Media runtime: wmvcore.dll (version unavailable)"
            );
        }
        let _ = writeln!(
            out,
            "  Source: codecs and profiles enumerated from this runtime via IWMCodecInfo3\n"
        );

        for codec_index in 0..codec_count {
            let name = unsafe { get_codec_name(&codec_info, codec_index)? };
            let _ = writeln!(out, "Codec: {name}");
            let _ = writeln!(
                out,
                "Mode  Passes  Rate/Q     Hz      Channels                 Bits  Flags"
            );
            let _ = writeln!(
                out,
                "----  ------  ---------  ------  -----------------------  ----  -----"
            );

            for i in 0..=1 {
                let is_vbr = i == 1;
                let fvbr: i32 = if is_vbr { 1 } else { 0 };
                for num_passes in 1u32..=2 {
                    unsafe {
                        let _ = codec_info.SetCodecEnumerationSetting(
                            &WMMEDIATYPE_Audio,
                            codec_index,
                            g_wszVBREnabled,
                            WMT_TYPE_BOOL,
                            &fvbr.to_ne_bytes(),
                        );
                        let _ = codec_info.SetCodecEnumerationSetting(
                            &WMMEDIATYPE_Audio,
                            codec_index,
                            g_wszNumPasses,
                            WMT_TYPE_DWORD,
                            &num_passes.to_ne_bytes(),
                        );
                    }
                    let fmt_count =
                        unsafe { codec_info.GetCodecFormatCount(&WMMEDIATYPE_Audio, codec_index)? };
                    if fmt_count == 0 {
                        continue;
                    }
                    // WMA Voice (tag 0x0A) ignores VBR/two-pass — its format list
                    // is identical across modes, so list it once (CBR 1-pass) only.
                    let tag = unsafe { get_format_tag(&codec_info, codec_index, 0)? };
                    if tag == WmaCodec::Voice as u16 && (is_vbr || num_passes > 1) {
                        continue;
                    }
                    for fmt_index in 0..fmt_count {
                        let desc =
                            unsafe { get_codec_format_desc(&codec_info, codec_index, fmt_index)? };
                        let format = unsafe {
                            get_codec_format_details(&codec_info, codec_index, fmt_index)?
                        }
                        .ok_or_else(|| {
                            AppError::new(
                                "The Windows Media runtime returned an invalid audio format",
                                ERROR_ENCODER,
                            )
                        })?;
                        let mode = if is_vbr { "VBR" } else { "CBR" };
                        let rate = format.rate_or_quality();
                        let channels = format.channel_label();
                        let flags = format.profile_flags(is_vbr, &desc);
                        let _ = writeln!(
                            out,
                            "{mode:<4}  {num_passes:>6}  {rate:<9}  {:>6}  {channels:<23}  {:>4}  {flags}",
                            format.sample_rate, format.bits_per_sample
                        );
                    }
                }
            }
            let _ = writeln!(out);
        }
        let _ = std::io::stdout().write_all(out.as_bytes());
        Ok(())
    }
}

const WAVEFORMATEX_BYTES: usize = 18;
const WMAUDIO3_VALID_BITS_OFFSET: usize = WAVEFORMATEX_BYTES;
const WMAUDIO3_CHANNEL_MASK_OFFSET: usize = WAVEFORMATEX_BYTES + 2;
const WMAUDIO3_MIN_BYTES: usize = WMAUDIO3_CHANNEL_MASK_OFFSET + 4;

const SPEAKER_MONO: u32 = 0x0004;
const SPEAKER_STEREO: u32 = 0x0003;
const SPEAKER_2POINT1: u32 = 0x000B;
const SPEAKER_3POINT0: u32 = 0x0007;
const SPEAKER_3POINT1: u32 = 0x000F;
const SPEAKER_QUAD: u32 = 0x0033;
const SPEAKER_SURROUND: u32 = 0x0107;
const SPEAKER_5POINT0_SURROUND: u32 = 0x0607;
const SPEAKER_5POINT1_BACK: u32 = 0x003F;
const SPEAKER_5POINT1_SURROUND: u32 = 0x060F;
const SPEAKER_7POINT0: u32 = 0x0637;
const SPEAKER_7POINT1_WIDE: u32 = 0x00FF;
const SPEAKER_7POINT1_SURROUND: u32 = 0x063F;

#[derive(Debug, PartialEq, Eq)]
struct CodecFormatDetails {
    format_tag: u16,
    channels: u16,
    sample_rate: u32,
    avg_bytes_per_sec: u32,
    bits_per_sample: u16,
    channel_mask: Option<u32>,
}

impl CodecFormatDetails {
    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < WAVEFORMATEX_BYTES {
            return None;
        }

        let format_tag = u16::from_le_bytes(bytes[0..2].try_into().ok()?);
        let channels = u16::from_le_bytes(bytes[2..4].try_into().ok()?);
        let sample_rate = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
        let avg_bytes_per_sec = u32::from_le_bytes(bytes[8..12].try_into().ok()?);
        let wave_bits = u16::from_le_bytes(bytes[14..16].try_into().ok()?);

        // WMA Pro and WMA Lossless use the WMAUDIO3 extra fields returned by
        // the runtime.  Accept a mask only when it names exactly nChannels;
        // otherwise report the layout as unspecified instead of guessing.
        let has_wmaudio3_fields = matches!(
            format_tag,
            x if x == WmaCodec::Professional as u16 || x == WmaCodec::Lossless as u16
        ) && bytes.len() >= WMAUDIO3_MIN_BYTES;
        let valid_bits = has_wmaudio3_fields.then(|| {
            u16::from_le_bytes([
                bytes[WMAUDIO3_VALID_BITS_OFFSET],
                bytes[WMAUDIO3_VALID_BITS_OFFSET + 1],
            ])
        });
        let channel_mask = has_wmaudio3_fields
            .then(|| {
                u32::from_le_bytes([
                    bytes[WMAUDIO3_CHANNEL_MASK_OFFSET],
                    bytes[WMAUDIO3_CHANNEL_MASK_OFFSET + 1],
                    bytes[WMAUDIO3_CHANNEL_MASK_OFFSET + 2],
                    bytes[WMAUDIO3_CHANNEL_MASK_OFFSET + 3],
                ])
            })
            .filter(|mask| *mask != 0 && mask.count_ones() == channels as u32);

        Some(Self {
            format_tag,
            channels,
            sample_rate,
            avg_bytes_per_sec,
            bits_per_sample: valid_bits.filter(|bits| *bits != 0).unwrap_or(wave_bits),
            channel_mask,
        })
    }

    fn quality(&self) -> Option<u8> {
        ((self.avg_bytes_per_sec & 0x7FFF_FF00) == 0x7FFF_FF00)
            .then_some((self.avg_bytes_per_sec & 0xFF) as u8)
    }

    fn bitrate_kbps(&self) -> u32 {
        ((self.avg_bytes_per_sec as u64 * 8 + 100) / 1000) as u32
    }

    fn rate_or_quality(&self) -> String {
        match self.quality() {
            Some(quality) => format!("Q{quality}"),
            None => format!("{} kbps", self.bitrate_kbps()),
        }
    }

    fn channel_label(&self) -> String {
        let layout = match self.channel_mask {
            Some(SPEAKER_MONO) => "mono",
            Some(SPEAKER_STEREO) => "stereo",
            Some(SPEAKER_2POINT1) => "2.1",
            Some(SPEAKER_3POINT0) => "3.0",
            Some(SPEAKER_3POINT1) => "3.1",
            Some(SPEAKER_QUAD) => "quad",
            Some(SPEAKER_SURROUND) => "surround",
            Some(SPEAKER_5POINT0_SURROUND) => "5.0",
            Some(SPEAKER_5POINT1_BACK) => "5.1 back",
            Some(SPEAKER_5POINT1_SURROUND) => "5.1 surround",
            Some(SPEAKER_7POINT0) => "7.0",
            Some(SPEAKER_7POINT1_WIDE) => "7.1 wide",
            Some(SPEAKER_7POINT1_SURROUND) => "7.1 surround",
            Some(mask) => return format!("{} (mask 0x{mask:08X})", self.channels),
            None if self.channels == 1 => "mono",
            None if self.channels == 2 => "stereo",
            None => return format!("{} (layout unspecified)", self.channels),
        };
        format!("{} ({layout})", self.channels)
    }

    fn profile_flags(&self, is_vbr: bool, desc: &str) -> String {
        let mut flags = Vec::new();
        let is_standard_or_pro = matches!(
            self.format_tag,
            x if x == WmaCodec::Standard as u16 || x == WmaCodec::Professional as u16
        );
        // Microsoft defines Standard/Pro low-delay profiles as CBR profiles
        // with odd-numbered bitrates (except the 5 kbps mono format).  Keep the
        // description check too, since the runtime explicitly labels them.
        let low_delay = desc.contains("Low Delay")
            || (!is_vbr
                && is_standard_or_pro
                && self.quality().is_none()
                && self.bitrate_kbps() > 5
                && self.bitrate_kbps() % 2 == 1);
        if low_delay {
            flags.push("Low Delay");
        }
        if desc.contains("(A/V)") {
            flags.push("A/V optimized");
        }
        if flags.is_empty() {
            "-".to_string()
        } else {
            flags.join(", ")
        }
    }
}

struct RuntimeInfo {
    path: String,
    version: Option<String>,
}

unsafe fn windows_media_runtime_info() -> Option<RuntimeInfo> {
    let dll = to_wide("wmvcore.dll");
    let module = GetModuleHandleW(PCWSTR(dll.as_ptr())).ok()?;
    let mut path_buf = vec![0u16; 32_768];
    let path_len = GetModuleFileNameW(module, &mut path_buf) as usize;
    if path_len == 0 || path_len >= path_buf.len() {
        return None;
    }
    let path = String::from_utf16_lossy(&path_buf[..path_len]);
    let wide_path = to_wide(&path);
    let info_size = GetFileVersionInfoSizeW(PCWSTR(wide_path.as_ptr()), None);
    let version = if info_size == 0 {
        None
    } else {
        let mut info_bytes = vec![0u8; info_size as usize];
        GetFileVersionInfoW(
            PCWSTR(wide_path.as_ptr()),
            0,
            info_size,
            info_bytes.as_mut_ptr().cast(),
        )
        .ok()?;
        let root = to_wide("\\");
        let mut fixed_ptr = std::ptr::null_mut();
        let mut fixed_len = 0u32;
        if !VerQueryValueW(
            info_bytes.as_ptr().cast(),
            PCWSTR(root.as_ptr()),
            &mut fixed_ptr,
            &mut fixed_len,
        )
        .as_bool()
            || fixed_ptr.is_null()
            || fixed_len < std::mem::size_of::<VS_FIXEDFILEINFO>() as u32
        {
            None
        } else {
            let fixed = std::ptr::read_unaligned(fixed_ptr.cast::<VS_FIXEDFILEINFO>());
            (fixed.dwSignature == 0xFEEF_04BD).then(|| {
                format!(
                    "{}.{}.{}.{}",
                    fixed.dwFileVersionMS >> 16,
                    fixed.dwFileVersionMS & 0xFFFF,
                    fixed.dwFileVersionLS >> 16,
                    fixed.dwFileVersionLS & 0xFFFF
                )
            })
        }
    };

    Some(RuntimeInfo { path, version })
}

unsafe fn get_codec_name(ci: &IWMCodecInfo3, idx: u32) -> Result<String> {
    let mut size: u32 = 0;
    ci.GetCodecName(
        &WMMEDIATYPE_Audio,
        idx,
        windows::core::PWSTR::null(),
        &mut size,
    )?;
    let mut buf = vec![0u16; size as usize];
    ci.GetCodecName(
        &WMMEDIATYPE_Audio,
        idx,
        windows::core::PWSTR(buf.as_mut_ptr()),
        &mut size,
    )?;
    Ok(String::from_utf16_lossy(&buf)
        .trim_end_matches('\0')
        .to_string())
}

/// Read the WAVEFORMATEX format tag of a codec's format (0 if unavailable).
unsafe fn get_format_tag(ci: &IWMCodecInfo3, cidx: u32, fidx: u32) -> Result<u16> {
    Ok(get_codec_format_details(ci, cidx, fidx)?.map_or(0, |format| format.format_tag))
}

unsafe fn get_codec_format_details(
    ci: &IWMCodecInfo3,
    cidx: u32,
    fidx: u32,
) -> Result<Option<CodecFormatDetails>> {
    let sc: IWMStreamConfig = ci.GetCodecFormat(&WMMEDIATYPE_Audio, cidx, fidx)?;
    let props: IWMMediaProps = sc.cast()?;
    let (_storage, ptype) = read_media_type(|p, c| props.GetMediaType(p, c))?;
    if (*ptype).pbFormat.is_null() {
        return Ok(None);
    }
    let bytes = std::slice::from_raw_parts((*ptype).pbFormat, (*ptype).cbFormat as usize);
    Ok(CodecFormatDetails::from_bytes(bytes))
}

unsafe fn get_codec_format_desc(ci: &IWMCodecInfo3, cidx: u32, fidx: u32) -> Result<String> {
    let mut size: u32 = 0;
    ci.GetCodecFormatDesc(
        &WMMEDIATYPE_Audio,
        cidx,
        fidx,
        std::ptr::null_mut(),
        windows::core::PWSTR::null(),
        &mut size,
    )?;
    let mut buf = vec![0u16; size as usize];
    ci.GetCodecFormatDesc(
        &WMMEDIATYPE_Audio,
        cidx,
        fidx,
        std::ptr::null_mut(),
        windows::core::PWSTR(buf.as_mut_ptr()),
        &mut size,
    )?;
    Ok(String::from_utf16_lossy(&buf)
        .trim_end_matches('\0')
        .to_string())
}

/// Find the codec/format indices matching the request (mirrors getCodecFormat).
#[allow(clippy::too_many_arguments)]
pub(crate) fn get_codec_format(
    ci: &IWMCodecInfo3,
    codec: WmaCodec,
    is_vbr: bool,
    num_passes: i32,
    qb: i32,
    req: &mut Wformat,
    target_codec: &mut u32,
    target_format: &mut u32,
) -> Result<bool> {
    let mut best = Wformat::default();
    *target_codec = INVALID_INDEX;
    *target_format = INVALID_INDEX;

    let fvbr: i32 = if is_vbr { 1 } else { 0 };
    let dw_passes = num_passes as u32;

    let codec_count = unsafe { ci.GetCodecInfoCount(&WMMEDIATYPE_Audio)? };

    'codecs: for codec_index in 0..codec_count {
        if codec != WmaCodec::Voice {
            unsafe {
                if ci
                    .SetCodecEnumerationSetting(
                        &WMMEDIATYPE_Audio,
                        codec_index,
                        g_wszVBREnabled,
                        WMT_TYPE_BOOL,
                        &fvbr.to_ne_bytes(),
                    )
                    .is_err()
                {
                    continue;
                }
                if ci
                    .SetCodecEnumerationSetting(
                        &WMMEDIATYPE_Audio,
                        codec_index,
                        g_wszNumPasses,
                        WMT_TYPE_DWORD,
                        &dw_passes.to_ne_bytes(),
                    )
                    .is_err()
                {
                    continue;
                }
            }
        }

        let format_count = unsafe { ci.GetCodecFormatCount(&WMMEDIATYPE_Audio, codec_index)? };

        for format_index in 0..format_count {
            let sc: IWMStreamConfig =
                unsafe { ci.GetCodecFormat(&WMMEDIATYPE_Audio, codec_index, format_index)? };
            let props: IWMMediaProps = sc.cast()?;
            let (_storage, ptype) = unsafe { read_media_type(|p, c| props.GetMediaType(p, c)) }?;

            let (curr, format_q) = unsafe {
                if (*ptype).cbFormat < std::mem::size_of::<WAVEFORMATEX>() as u32 {
                    break;
                }
                let wave = (*ptype).pbFormat as *const WAVEFORMATEX;
                if (*wave).wFormatTag != codec as u16 {
                    break;
                }
                *target_codec = codec_index;

                let avg = (*wave).nAvgBytesPerSec;
                let fq = if (avg & 0x7FFF_FF00) == 0x7FFF_FF00 {
                    (avg & 0x0000_00FF) as i32
                } else {
                    ((avg as i64 * 8 + 100) / 1000) as i32
                };
                (
                    Wformat {
                        sample_rate: (*wave).nSamplesPerSec,
                        n_channels: (*wave).nChannels as u32,
                        bits_per_sample: (*wave).wBitsPerSample as u32,
                    },
                    fq,
                )
            };

            if qb != format_q {
                continue;
            }

            if curr.sample_rate == req.sample_rate
                && curr.n_channels == req.n_channels
                && curr.bits_per_sample == req.bits_per_sample
            {
                *target_format = format_index;
                best = curr;
                break;
            }

            if codec == WmaCodec::Lossless {
                if curr.sample_rate != req.sample_rate || curr.bits_per_sample < req.bits_per_sample
                {
                    continue;
                }
                if curr.n_channels != req.n_channels
                    && !(curr.n_channels == 2 && req.n_channels == 1)
                {
                    continue;
                }
            }

            // sample rate preference
            if best.sample_rate == req.sample_rate && curr.sample_rate != req.sample_rate {
                continue;
            } else if best.sample_rate < req.sample_rate {
                if curr.sample_rate < best.sample_rate {
                    continue;
                }
                if curr.sample_rate > best.sample_rate {
                    *target_format = format_index;
                    best = curr;
                }
            } else {
                if curr.sample_rate < req.sample_rate {
                    continue;
                }
                if curr.sample_rate < best.sample_rate {
                    *target_format = format_index;
                    best = curr;
                }
            }

            // channel preference
            if best.n_channels == req.n_channels && curr.n_channels != req.n_channels {
                continue;
            } else if best.n_channels < req.n_channels {
                if curr.n_channels < best.n_channels {
                    continue;
                }
                if curr.n_channels > best.n_channels {
                    if curr.n_channels > req.n_channels
                        && !(curr.n_channels == 2 && req.n_channels == 1)
                    {
                        continue;
                    }
                    *target_format = format_index;
                    best = curr;
                }
            } else {
                // best.n_channels > req.n_channels : best=2, req=1
                if curr.n_channels == 1 {
                    *target_format = format_index;
                    best = curr;
                } else if curr.n_channels != 2 {
                    continue;
                }
            }

            // bit depth preference
            if best.bits_per_sample == req.bits_per_sample
                && curr.bits_per_sample != req.bits_per_sample
            {
                continue;
            } else if best.bits_per_sample < req.bits_per_sample {
                if curr.bits_per_sample < best.bits_per_sample {
                    continue;
                }
                if curr.bits_per_sample > best.bits_per_sample {
                    *target_format = format_index;
                    best = curr;
                }
            } else {
                if curr.bits_per_sample < req.bits_per_sample {
                    continue;
                }
                if curr.bits_per_sample < best.bits_per_sample {
                    *target_format = format_index;
                    best = curr;
                }
            }
        }

        if *target_codec != INVALID_INDEX {
            break 'codecs;
        }
    }

    if *target_codec == INVALID_INDEX || *target_format == INVALID_INDEX {
        return Ok(false);
    }
    *req = best;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format_bytes(tag: u16, channels: u16, rate: u32, avg: u32, bits: u16) -> Vec<u8> {
        let mut bytes = vec![0u8; WAVEFORMATEX_BYTES];
        bytes[0..2].copy_from_slice(&tag.to_le_bytes());
        bytes[2..4].copy_from_slice(&channels.to_le_bytes());
        bytes[4..8].copy_from_slice(&rate.to_le_bytes());
        bytes[8..12].copy_from_slice(&avg.to_le_bytes());
        bytes[14..16].copy_from_slice(&bits.to_le_bytes());
        bytes
    }

    #[test]
    fn parses_documented_wmaudio3_precision_and_channel_mask() {
        let mut bytes = format_bytes(WmaCodec::Lossless as u16, 6, 96_000, 0x7FFF_FF64, 24);
        bytes.extend_from_slice(&24u16.to_le_bytes());
        bytes.extend_from_slice(&SPEAKER_5POINT1_SURROUND.to_le_bytes());

        let format = CodecFormatDetails::from_bytes(&bytes).unwrap();
        assert_eq!(format.bits_per_sample, 24);
        assert_eq!(format.channel_mask, Some(SPEAKER_5POINT1_SURROUND));
        assert_eq!(format.channel_label(), "6 (5.1 surround)");
        assert_eq!(format.rate_or_quality(), "Q100");
    }

    #[test]
    fn does_not_guess_a_multichannel_layout_without_a_valid_mask() {
        let bytes = format_bytes(WmaCodec::Standard as u16, 6, 48_000, 24_000, 16);
        let format = CodecFormatDetails::from_bytes(&bytes).unwrap();
        assert_eq!(format.channel_label(), "6 (layout unspecified)");

        let mut mismatched = format_bytes(WmaCodec::Professional as u16, 8, 48_000, 24_000, 24);
        mismatched.extend_from_slice(&24u16.to_le_bytes());
        mismatched.extend_from_slice(&SPEAKER_5POINT1_SURROUND.to_le_bytes());
        let format = CodecFormatDetails::from_bytes(&mismatched).unwrap();
        assert_eq!(format.channel_mask, None);
        assert_eq!(format.channel_label(), "8 (layout unspecified)");
    }

    #[test]
    fn labels_documented_odd_cbr_profiles_as_low_delay() {
        let bytes = format_bytes(WmaCodec::Standard as u16, 2, 44_100, 23_875, 16);
        let format = CodecFormatDetails::from_bytes(&bytes).unwrap();
        assert_eq!(format.rate_or_quality(), "191 kbps");
        assert_eq!(format.profile_flags(false, ""), "Low Delay");
        assert_eq!(format.profile_flags(true, ""), "-");
    }

    #[test]
    fn preserves_a_v_profile_visibility_as_a_flag() {
        let bytes = format_bytes(WmaCodec::Professional as u16, 2, 48_000, 24_000, 24);
        let format = CodecFormatDetails::from_bytes(&bytes).unwrap();
        assert_eq!(
            format.profile_flags(false, "192 kbps, 48 kHz (A/V)"),
            "A/V optimized"
        );
    }
}
