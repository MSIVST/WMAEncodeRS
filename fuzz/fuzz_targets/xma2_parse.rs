// Fuzz the XMA2 (RIFF/WAVE) parser: fmt/seek/data chunk walking + BE seek table.
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(file) = wmaencoders::xma2::parse_xma2(data) {
        let _ = wmaencoders::xma2_decode::split_paired_streams(&file);
        let _ = wmaencoders::xma2_decode::deframe(&file);
    }
});
