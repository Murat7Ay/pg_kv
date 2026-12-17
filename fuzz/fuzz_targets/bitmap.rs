#![no_main]
libfuzzer_sys::fuzz_target!(|data: &[u8]| pg_kv_fuzz::bitmap::run(data));
