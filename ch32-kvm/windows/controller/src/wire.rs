use std::fmt::Write;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event(pub u8, pub i32, pub i32);

impl Event {
    pub fn encode(self, sequence: u16) -> String {
        let body = format!("WK1,{},{},{},{}", sequence, self.0 as char, self.1, self.2);
        let crc = body.bytes().fold(0u8, |crc, byte| {
            (0..8).fold(crc ^ byte, |v, _| {
                (v << 1) ^ if v & 128 != 0 { 7 } else { 0 }
            })
        });
        format!("{body},{crc:02X}\n")
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |v, _| {
            (v >> 1) ^ ((0u32.wrapping_sub(v & 1)) & 0xedb88320)
        })
    })
}

pub fn encode_control(frame: &[u8; 64]) -> String {
    let mut line = String::with_capacity(141);
    line.push_str("C1,");
    for byte in frame {
        write!(line, "{byte:02x}").unwrap();
    }
    writeln!(line, ",{:08x}", crc32(frame)).unwrap();
    line
}

pub fn decode_control(line: &str) -> Option<[u8; 64]> {
    let fields: Vec<_> = line.strip_prefix("C1,")?.split(',').collect();
    if fields.len() != 2 || fields[0].len() != 128 || fields[1].len() != 8 || !line.is_ascii() {
        return None;
    }
    let mut out = [0; 64];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&fields[0][2 * i..2 * i + 2], 16).ok()?;
    }
    (u32::from_str_radix(fields[1], 16).ok()? == crc32(&out)).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn board_frames() {
        assert_eq!(crc32(b"123456789"), 0xcbf43926);
        let frame = [0xff; 64];
        let encoded = encode_control(&frame);
        assert_eq!(decode_control(encoded.trim_end()), Some(frame));
        assert!(decode_control(&encoded.replace("ff", "00")).is_none());
        assert!(decode_control(&"é".repeat(70)).is_none());
        assert_eq!(Event(b'P', 0, 0).encode(1), "WK1,1,P,0,0,01\n");
    }
}
