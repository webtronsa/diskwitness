//! Damaged files: finding their length, checking them, joining their pieces
//! and reading their text.
#![no_main]
use libfuzzer_sys::fuzz_target;
use rx_carve::join::{rejoin, Broken};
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
                let h = rx_carve::Hit {
                    offset: 0,
                    len: n,
                    format: c.name(),
                    ext: c.ext(),
                };
                let _ = rx_carve::quality::check(&src, &h);
            } else if Broken::joinable(c.name()) {
                let b = Broken {
                    offset: 0,
                    format: c.name(),
                    hit: None,
                };
                rejoin(&src, vec![b], &[], &Default::default(), |_| {}, |_, _| {});
            }
        }
    }
    let _ = rx_carve::classify::classify(&data[..data.len().min(4096)]);
    let _ = rx_ai::text::parts(data);
    rx_fs::decmpfs::unpack_any(data);
});
