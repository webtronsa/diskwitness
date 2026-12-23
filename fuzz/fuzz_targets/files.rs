//! Damaged files: finding their length and reading their text.
#![no_main]
use libfuzzer_sys::fuzz_target;
use rx_media::MemSource;

fuzz_target!(|data: &[u8]| {
    let src = MemSource {
        name: "fuzz".into(),
        data: data.to_vec(),
    };
    for c in rx_carve::default_carvers() {
        if c.headers().iter().any(|h| data.starts_with(h)) {
            if let Some(n) = c.length(&src, 0) {
                let _ = c.ext_of(&src, 0, n);
            }
        }
    }
    let _ = rx_ai::text::parts(data);
    rx_fs::decmpfs::unpack_any(data);
});
