// Fuzz the xWMA (RIFF/XWMA) parser: fmt/dpds/data chunk walking.
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = wmaencoders::xwma_decode::parse_xwma(data);
});
