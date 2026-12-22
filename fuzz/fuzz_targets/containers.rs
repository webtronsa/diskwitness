//! Damaged virtual disks, evidence images, encrypted volumes, shadow copies.
#![no_main]
use libfuzzer_sys::fuzz_target;
use rx_media::{BlockSource, FileSource};

fuzz_target!(|data: &[u8]| {
    let p = std::env::temp_dir().join(format!("dw-fuzz-{}.E01", std::process::id()));
    std::fs::write(&p, data).unwrap();
    if let Ok(s) = FileSource::open(&p) {
        for at in [0, 512, 65536, s.size() / 2, s.size().saturating_sub(4096)] {
            let _ = s.read_vec(at, 4096);
        }
    }
    let _ = rx_crypt::find(&p);
    let _ = rx_fs::vss::list(&p).map(|l| l.first().map(|s| rx_fs::vss::show(&p, s.number)));
    rx_fs::vss::hide(&p);
});
