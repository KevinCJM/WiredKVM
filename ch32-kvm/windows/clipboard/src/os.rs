//! Windows clipboard adapter. All calls belong to the companion worker thread.
//! Copies and menus select by the window-station sequence; no source app names.
#[cfg(any(windows, test))]
use super::payload::valid_png;
#[cfg(windows)]
use super::payload::Rep;
use super::payload::{invalid, Content};
use std::io;
pub(crate) trait Board {
    fn target_focus(&self) -> Option<u64> {
        None
    }
    fn replay(&self, _focus: u64, _revision: u64) -> bool {
        false
    }
    fn progressive(&self) -> bool {
        false
    }
    fn publish(&mut self, _rev: u64, _s: &crate::progressive::Selection) -> io::Result<u64> {
        Err(invalid())
    }
    fn revision(&self) -> u64;
    fn capture(&self, revision: u64) -> io::Result<Content>;
    fn apply(&mut self, revision: u64, value: &Content) -> io::Result<u64>;
}
#[cfg(any(not(windows), test))]
#[derive(Default)]
pub(crate) struct MemoryBoard {
    pub revision: u64,
    pub content: Content,
}
#[cfg(any(not(windows), test))]
impl Board for MemoryBoard {
    fn revision(&self) -> u64 {
        self.revision
    }
    fn capture(&self, r: u64) -> io::Result<Content> {
        if r != self.revision {
            return Err(invalid());
        }
        Ok(self.content.clone())
    }
    fn apply(&mut self, r: u64, v: &Content) -> io::Result<u64> {
        if r != self.revision {
            return Err(invalid());
        }
        self.content = v.clone();
        self.revision += 1;
        Ok(self.revision)
    }
}

#[cfg(any(windows, test))]
pub(crate) fn html_from_windows(d: &[u8]) -> io::Result<Vec<u8>> {
    let end = d.len().min(4096);
    let number = |key: &[u8]| -> Option<usize> {
        let pos = d[..end].windows(key.len()).position(|p| p == key)? + key.len();
        let len = d[pos..].iter().take_while(|c| c.is_ascii_digit()).count();
        std::str::from_utf8(&d[pos..pos + len]).ok()?.parse().ok()
    };
    let start = number(b"StartFragment:").ok_or_else(invalid)?;
    let stop = number(b"EndFragment:").ok_or_else(invalid)?;
    let f = d.get(start..stop).ok_or_else(invalid)?;
    std::str::from_utf8(f).map_err(|_| invalid())?;
    Ok(f.into())
}
#[cfg(any(windows, test))]
pub(crate) fn html_to_windows(d: &[u8]) -> io::Result<Vec<u8>> {
    std::str::from_utf8(d).map_err(|_| invalid())?;
    let before = b"<html><body><!--StartFragment-->";
    let after = b"<!--EndFragment--></body></html>";
    let head = |a, b, c, e| {
        format!("Version:1.0\r\nStartHTML:{a:010}\r\nEndHTML:{b:010}\r\nStartFragment:{c:010}\r\nEndFragment:{e:010}\r\n")
    };
    let a = head(0, 0, 0, 0).len();
    let c = a + before.len();
    let e = c + d.len();
    let b = e + after.len();
    let mut out = head(a, b, c, e).into_bytes();
    out.extend(before);
    out.extend(d);
    out.extend(after);
    out.push(0);
    Ok(out)
}

#[cfg(any(windows, test))]
pub(crate) fn dib_to_png(d: &[u8]) -> io::Result<Vec<u8>> {
    if d.len() < 40 {
        return Err(invalid());
    }
    let u = |i| u32::from_le_bytes(d[i..i + 4].try_into().unwrap());
    let header = u(0) as usize;
    let w = u(4) as i32;
    let height = u(8) as i32;
    let h = height.unsigned_abs();
    let bits = u16::from_le_bytes([d[14], d[15]]);
    let compression = u(16);
    if !matches!(header, 40 | 52 | 56 | 108 | 124)
        || header > d.len()
        || w <= 0
        || w > 8192
        || h == 0
        || h > 8192
        || w as u32 * h > 16_777_216
        || d[12..14] != [1, 0]
        || !matches!(bits, 24 | 32)
        || !matches!(compression, 0 | 3)
        || u(32) != 0
    {
        return Err(invalid());
    }
    let mut offset = header;
    let mut alpha = false;
    if compression == 3 {
        if bits != 32 || d.len() < 52 || u(40) != 0xff0000 || u(44) != 0xff00 || u(48) != 0xff {
            return Err(invalid());
        }
        if header == 40 {
            offset += 12
        } else if header >= 56 {
            alpha = u(52) == 0xff000000
        }
    }
    // Embedded ICC profiles cannot be treated as pixels.
    if header == 124 && (u(112) != 0 || u(116) != 0) {
        return Err(invalid());
    }
    let bytes = usize::from(bits / 8);
    let stride = (w as usize * bytes + 3) & !3;
    let pixels = d
        .get(offset..offset + stride * h as usize)
        .ok_or_else(invalid)?;
    let mut rgba = Vec::with_capacity(w as usize * h as usize * 4);
    for y in 0..h as usize {
        let row = if height > 0 { h as usize - 1 - y } else { y };
        for p in pixels[row * stride..row * stride + w as usize * bytes].chunks_exact(bytes) {
            rgba.extend([p[2], p[1], p[0], if alpha { p[3] } else { 255 }])
        }
    }
    let mut out = vec![];
    {
        let mut e = png::Encoder::new(&mut out, w as u32, h);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        e.write_header()?.write_image_data(&rgba)?;
    }
    Ok(out)
}
#[cfg(any(windows, test))]
pub(crate) fn png_to_dib(b: &[u8]) -> io::Result<Vec<u8>> {
    if !valid_png(b) {
        return Err(invalid());
    }
    let mut d = png::Decoder::new(b);
    d.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = d.read_info()?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf)?;
    let mut out = vec![0; 124];
    out[..4].copy_from_slice(&124u32.to_le_bytes());
    out[4..8].copy_from_slice(&info.width.to_le_bytes());
    out[8..12].copy_from_slice(&(-(info.height as i32)).to_le_bytes());
    out[12] = 1;
    out[14] = 32;
    out[16] = 3;
    out[20..24].copy_from_slice(&(info.width * info.height * 4).to_le_bytes());
    for (i, v) in [0xff0000u32, 0xff00, 0xff, 0xff000000, 0x73524742]
        .into_iter()
        .enumerate()
    {
        out[40 + 4 * i..44 + 4 * i].copy_from_slice(&v.to_le_bytes())
    }
    for p in buf[..info.buffer_size()].chunks_exact(info.color_type.samples()) {
        let (r, g, b, a) = match info.color_type {
            png::ColorType::Rgba => (p[0], p[1], p[2], p[3]),
            png::ColorType::Rgb => (p[0], p[1], p[2], 255),
            png::ColorType::Grayscale => (p[0], p[0], p[0], 255),
            png::ColorType::GrayscaleAlpha => (p[0], p[0], p[0], p[1]),
            _ => return Err(invalid()),
        };
        out.extend([b, g, r, a])
    }
    Ok(out)
}
#[cfg(any(windows, test))]
fn valid_rtf(bytes: &[u8]) -> bool {
    bytes.starts_with(br"{\rtf") && bytes.get(5).is_some_and(u8::is_ascii_digit)
}

// A Windows clipboard object can advertise one value per public format.
// Preserve text from every item and the first usable rich value in source order.
#[cfg(any(windows, test))]
#[derive(Default)]
struct PublicFormats<'a> {
    unicode: Option<Vec<u8>>,
    html: Option<Vec<u8>>,
    rtf: Option<Vec<u8>>,
    image: Option<(&'a [u8], Vec<u8>)>,
}
#[cfg(any(windows, test))]
impl<'a> PublicFormats<'a> {
    fn from_content(content: &'a Content) -> Self {
        let mut result = Self::default();
        let mut texts = Vec::new();
        for rep in content.items.iter().flatten().filter(|r| r.validate()) {
            match rep.kind.as_str() {
                "text" => {
                    if let Ok(value) = std::str::from_utf8(&rep.body) {
                        if !value.contains('\0') {
                            texts.push(value);
                        }
                    }
                }
                "html" if result.html.is_none() && !rep.body.contains(&0) => {
                    result.html = html_to_windows(&rep.body).ok();
                }
                "rtf" if result.rtf.is_none() && valid_rtf(&rep.body) => {
                    let mut bytes = rep.body.clone();
                    bytes.push(0);
                    result.rtf = Some(bytes);
                }
                "png" if result.image.is_none() => {
                    if let Ok(dib) = png_to_dib(&rep.body) {
                        result.image = Some((&rep.body, dib));
                    }
                }
                _ => {}
            }
        }
        if !texts.is_empty() {
            let native = texts.join("\n").replace("\r\n", "\n").replace('\n', "\r\n");
            result.unicode = Some(
                native
                    .encode_utf16()
                    .chain([0])
                    .flat_map(u16::to_le_bytes)
                    .collect(),
            );
        }
        result
    }
}
#[cfg(any(windows, test))]
fn captured_unicode(d: &[u8]) -> io::Result<Vec<u8>> {
    let end = d
        .chunks_exact(2)
        .position(|pair| pair == [0, 0])
        .ok_or_else(invalid)?;
    let units: Vec<_> = d[..end * 2]
        .chunks_exact(2)
        .map(|p| u16::from_le_bytes([p[0], p[1]]))
        .collect();
    let bytes = String::from_utf16(&units)
        .map_err(|_| invalid())?
        .replace("\r\n", "\n")
        .into_bytes();
    if bytes.len() > 1 << 20 {
        return Err(invalid());
    }
    Ok(bytes)
}
#[cfg(any(windows, test))]
fn captured_rtf(mut value: Vec<u8>) -> io::Result<Vec<u8>> {
    // RTF \bin data can contain interior NULs; trim the HGLOBAL terminator/padding only.
    value.truncate(value.iter().rposition(|b| *b != 0).map_or(0, |p| p + 1));
    if !valid_rtf(&value) || value.len() > 1 << 20 {
        return Err(invalid());
    }
    Ok(value)
}
#[cfg(any(windows, test))]
fn captured_png(mut value: Vec<u8>) -> io::Result<Vec<u8>> {
    let end = value
        .windows(12)
        .rposition(|v| v == b"\0\0\0\0IEND\xaeB\x60\x82")
        .ok_or_else(invalid)?
        + 12;
    value.truncate(end);
    if value.len() > 64 << 20 {
        return Err(invalid());
    }
    png_to_dib(&value)?;
    Ok(value)
}
#[cfg(windows)]
mod win;
#[cfg(windows)]
pub(crate) use win::SystemBoard;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_projects_multi_item_text_and_first_valid_alternate_formats() {
        use crate::payload::Rep;
        let rtf = br"{\rtf1 test}".to_vec();
        let mut image = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut image, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&[1, 2, 3, 255])
                .unwrap();
        }
        let mut broken = image.clone();
        broken.truncate(36);
        let value = Content {
            items: vec![
                vec![
                    Rep::new("text", "第一\nline".as_bytes().into()),
                    Rep::new("html", vec![255]),
                    Rep::new("rtf", b"invalid".into()),
                    Rep::new("png", broken),
                ],
                vec![
                    Rep::new("text", b"second".into()),
                    Rep::new("html", b"<b>first valid</b>".into()),
                    Rep::new("rtf", rtf.clone()),
                    Rep::new("png", image.clone()),
                ],
                vec![Rep::new("html", b"<i>later</i>".into())],
            ],
            files: vec![],
        };
        let public = PublicFormats::from_content(&value);
        assert_eq!(
            captured_unicode(&public.unicode.unwrap()).unwrap(),
            "第一\nline\nsecond".as_bytes()
        );
        assert_eq!(
            html_from_windows(&public.html.unwrap()).unwrap(),
            b"<b>first valid</b>"
        );
        assert_eq!(captured_rtf(public.rtf.unwrap()).unwrap(), rtf);
        let (png, dib) = public.image.unwrap();
        assert_eq!(captured_png(png.to_vec()).unwrap(), image);
        assert_eq!(&dib[124..], &[3, 2, 1, 255]);
    }
    #[test]
    fn file_paths_keep_order_and_optional_bad_representations_preserve_text() {
        use crate::payload::Rep;
        let v = Content {
            items: vec![
                vec![
                    Rep::file(1),
                    Rep::new("text", b"first caption".into()),
                    Rep::new("rtf", b"broken".into()),
                    Rep::new("html", vec![255]),
                    Rep::new("png", vec![]),
                ],
                vec![Rep::file(0)],
            ],
            files: vec![],
        };
        assert_eq!(v.file_order(2).unwrap(), vec![1, 0]);
        assert!(!v.pure_files(2));
        assert!(v.file_order(1).is_err());
        let public = PublicFormats::from_content(&v);
        assert_eq!(
            captured_unicode(&public.unicode.unwrap()).unwrap(),
            b"first caption"
        );
        assert!(public.rtf.is_none() && public.html.is_none() && public.image.is_none());
        assert!(captured_unicode(&[65, 0]).is_err());
        assert!(captured_rtf(b"bad\0".to_vec()).is_err());
        assert_eq!(
            captured_rtf(b"{\\rtf1 \\bin3 A\0B}\0\0".to_vec()).unwrap(),
            b"{\\rtf1 \\bin3 A\0B}"
        );
    }
    #[test]
    fn dibv5_roundtrip_preserves_top_down_pixels_and_alpha() {
        let mut b = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut b, 2, 2);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header()
                .unwrap()
                .write_image_data(&[1, 2, 3, 4, 17, 39, 0, 0, 255, 1, 32, 255, 0, 0, 3, 7])
                .unwrap();
        }
        let dib = png_to_dib(&b).unwrap();
        let out = dib_to_png(&dib).unwrap();
        assert_eq!(png_to_dib(&out).unwrap(), dib);
        assert_eq!(dib[124..128], [3, 2, 1, 4]);
    }
}
