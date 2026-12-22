//! Camera, time and place from photos (EXIF in JPEG, HEIC and TIFF-based raw
//! files).

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Photo {
    pub camera: String,
    /// When it was taken, by the camera's own clock.
    pub taken: String,
    /// Latitude and longitude in degrees.
    pub place: Option<(f64, f64)>,
}

struct Tiff<'a> {
    b: &'a [u8],
    big: bool,
}

struct Field {
    kind: u16,
    count: usize,
    at: usize,
}

impl Tiff<'_> {
    fn u16(&self, o: usize) -> Option<u16> {
        let v = self.b.get(o..o.checked_add(2)?)?.try_into().ok()?;
        Some(if self.big {
            u16::from_be_bytes(v)
        } else {
            u16::from_le_bytes(v)
        })
    }
    fn u32(&self, o: usize) -> Option<u32> {
        let v = self.b.get(o..o.checked_add(4)?)?.try_into().ok()?;
        Some(if self.big {
            u32::from_be_bytes(v)
        } else {
            u32::from_le_bytes(v)
        })
    }
    fn field(&self, ifd: usize, tag: u16) -> Option<Field> {
        let n = self.u16(ifd)? as usize;
        (0..n).map(|i| ifd + 2 + i * 12).find_map(|e| {
            if self.u16(e)? != tag {
                return None;
            }
            let (kind, count) = (self.u16(e + 2)?, self.u32(e + 4)? as usize);
            let size = match kind {
                3 => 2,
                4 | 9 => 4,
                5 | 10 => 8,
                _ => 1,
            };
            let at = if count.checked_mul(size)? <= 4 {
                e + 8
            } else {
                self.u32(e + 8)? as usize
            };
            Some(Field { kind, count, at })
        })
    }
    fn text(&self, ifd: usize, tag: u16) -> Option<String> {
        let f = self
            .field(ifd, tag)
            .filter(|f| f.kind == 2 && f.count < 4096)?;
        let b = self.b.get(f.at..f.at + f.count)?;
        let b = b.split(|&c| c == 0).next()?;
        Some(String::from_utf8_lossy(b).trim().to_string()).filter(|s| !s.is_empty())
    }
    fn degrees(&self, ifd: usize, tag: u16) -> Option<f64> {
        let f = self
            .field(ifd, tag)
            .filter(|f| f.kind == 5 && f.count == 3)?;
        let mut v = 0.0;
        for i in 0..3 {
            let (n, d) = (
                self.u32(f.at + i * 8)? as f64,
                self.u32(f.at + i * 8 + 4)? as f64,
            );
            if d == 0.0 {
                if n == 0.0 && i > 0 {
                    continue;
                }
                return None;
            }
            v += n / d / 60f64.powi(i as i32);
        }
        Some(v)
    }
}

/// `head` is the first part of the file; 1 MiB is plenty.
pub fn read(head: &[u8]) -> Option<Photo> {
    let tiff = |b: &[u8]| b.starts_with(b"II*\0") || b.starts_with(b"MM\0*");
    let body = if tiff(head) {
        head
    } else if head.starts_with(&[0xFF, 0xD8]) || head.get(4..8) == Some(b"ftyp") {
        let at = head
            .windows(10)
            .position(|w| w.starts_with(b"Exif\0\0") && tiff(&w[6..]))?;
        &head[at + 6..]
    } else {
        return None;
    };
    let t = Tiff {
        big: body[0] == b'M',
        b: body,
    };
    let main = t.u32(4)? as usize;
    let make = t.text(main, 0x010F).unwrap_or_default();
    let model = t.text(main, 0x0110).unwrap_or_default();
    let mut p = Photo {
        camera: if model.starts_with(&make) {
            model
        } else {
            format!("{make} {model}").trim().into()
        },
        ..Default::default()
    };
    let link = |tag| {
        t.field(main, tag)
            .and_then(|f| t.u32(f.at))
            .map(|o| o as usize)
    };
    let detail = link(0x8769);
    if let Some(s) = detail
        .and_then(|e| t.text(e, 0x9003))
        .or_else(|| t.text(main, 0x0132))
    {
        // 2024:07:01 12:30:00 → 2024-07-01 12:30:00
        p.taken = s.replacen(':', "-", 2);
        if let Some(z) = detail.and_then(|e| t.text(e, 0x9011)) {
            p.taken = format!("{} {z}", p.taken);
        }
    }
    if let Some(g) = link(0x8825) {
        if let (Some(la), Some(lo)) = (t.degrees(g, 2), t.degrees(g, 4)) {
            let south = t.text(g, 1).is_some_and(|r| r == "S");
            let west = t.text(g, 3).is_some_and(|r| r == "W");
            if la <= 90.0 && lo <= 180.0 && (la, lo) != (0.0, 0.0) {
                p.place = Some((if south { -la } else { la }, if west { -lo } else { lo }));
            }
        }
    }
    (p != Photo::default()).then_some(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn garbage_does_not_panic() {
        assert!(read(b"").is_none());
        assert!(read(&[0xFF, 0xD8, 0xFF]).is_none());
        for fill in [0u8, 1, 0xFF] {
            let mut b = b"II*\0".to_vec();
            b.resize(300, fill);
            let _ = read(&b);
        }
    }
}
