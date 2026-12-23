//! Damaged volumes: listing and recovering files must never crash or hang.
//! The input is a list of changes to one of the seed volumes, so that the
//! changes land inside real structures instead of in empty space.
#![no_main]
use libfuzzer_sys::fuzz_target;
use rx_fs::undelete::{recover, scan_source, Options};
use rx_media::MemSource;
use std::sync::OnceLock;

static SEEDS: OnceLock<Vec<Vec<u8>>> = OnceLock::new();

fuzz_target!(|data: &[u8]| {
    let seeds = SEEDS.get_or_init(|| {
        let dir = std::env::var("SEED_IMAGES").expect("SEED_IMAGES: folder of small volumes");
        let mut names: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
        names.sort();
        names.iter().map(|p| std::fs::read(p).unwrap()).collect()
    });
    let Some((&which, changes)) = data.split_first() else {
        return;
    };
    let mut d = seeds[which as usize % seeds.len()].clone();
    // Changes go to blocks that hold something.
    let used: Vec<usize> = (0..d.len() / 512)
        .filter(|&i| d[i * 512..i * 512 + 512].iter().any(|&b| b != 0))
        .collect();
    for c in changes.chunks_exact(5) {
        let at = used[u16::from_le_bytes([c[0], c[1]]) as usize % used.len()] * 512;
        let at = at + u16::from_le_bytes([c[2], c[3]]) as usize % 512;
        d[at] = c[4];
    }
    let src = MemSource {
        name: "fuzz".into(),
        data: d,
    };
    let opts = Options {
        include_live: true,
        ..Default::default()
    };
    let r = scan_source(&src, &opts, &mut |_, _, _| {});
    for e in r.entries.iter().filter(|e| e.size < 1 << 20).take(50) {
        let _ = recover(&src, e, &mut std::io::sink());
    }
    let _ = rx_partition::volumes(&src);
    let _ = rx_repair::volume::check(&src, 0, rx_media::BlockSource::size(&src));
    use rx_repair::partition::{plan, Op, Size};
    for op in [
        Op::ToGpt,
        Op::ToMbr,
        Op::Resize {
            index: 1,
            size: Size::Min,
        },
    ] {
        let _ = plan(&src, &op);
    }
});
