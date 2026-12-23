//! Damaged tape images: SIMH .tap, tar, LTFS and Microsoft Tape Format.
#![no_main]
use libfuzzer_sys::fuzz_target;
use rx_tape::{Entry, Options, Sink};

/// Takes the data like a disk that is soon full.
struct Nowhere(u64);

impl Sink for Nowhere {
    fn start(&mut self, _: &Entry) -> anyhow::Result<bool> {
        Ok(self.0 < 20 << 20)
    }
    fn write(&mut self, _: u64, data: &[u8]) -> anyhow::Result<()> {
        self.0 += data.len() as u64;
        anyhow::ensure!(self.0 < 200 << 20, "full");
        Ok(())
    }
    fn finish(&mut self, _: Option<u64>, _: Option<&str>) -> anyhow::Result<()> {
        Ok(())
    }
    fn note(&mut self, _: String) {}
}

fuzz_target!(|data: &[u8]| {
    let p = std::env::temp_dir().join(format!("dw-fuzz-{}.img", std::process::id()));
    std::fs::write(&p, data).unwrap();
    if let Ok(mut reels) = rx_tape::open(&p, 2048) {
        let _ = rx_tape::read(&mut reels, &Options { older: true }, &mut Nowhere(0));
    }
});
