//! Turning file bytes into editor text and back without changing what the
//! person did not touch: byte order mark and line endings survive.

const BOM: &[u8] = b"\xef\xbb\xbf";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    /// Every line ends in `\r\n`; the editor works with `\n`.
    CrLf,
    /// Both kinds. The text keeps every byte as it is.
    Mixed,
}

impl LineEnding {
    pub fn label(self) -> &'static str {
        match self {
            Self::Lf => "LF",
            Self::CrLf => "CRLF",
            Self::Mixed => t!("смешанные"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    pub bom: bool,
    pub ending: LineEnding,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NotText {
    #[default]
    Binary,
    NotUtf8,
}

pub fn decode(bytes: &[u8]) -> Result<(String, Format), NotText> {
    let bom = bytes.starts_with(BOM);
    let body = if bom { &bytes[BOM.len()..] } else { bytes };
    if body.contains(&0) {
        return Err(NotText::Binary);
    }
    let text = std::str::from_utf8(body).map_err(|_| NotText::NotUtf8)?;
    let lines = text.matches('\n').count();
    let crlf = text.matches("\r\n").count();
    let ending = match crlf {
        0 => LineEnding::Lf,
        n if n == lines => LineEnding::CrLf,
        _ => LineEnding::Mixed,
    };
    let text = match ending {
        LineEnding::CrLf => text.replace("\r\n", "\n"),
        _ => text.to_string(),
    };
    Ok((text, Format { bom, ending }))
}

pub fn encode(text: &str, format: Format) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() + BOM.len());
    if format.bom {
        out.extend_from_slice(BOM);
    }
    match format.ending {
        // Pasted text may bring its own `\r\n`; do not double it.
        LineEnding::CrLf => {
            let text = text.replace("\r\n", "\n").replace('\n', "\r\n");
            out.extend_from_slice(text.as_bytes());
        }
        _ => out.extend_from_slice(text.as_bytes()),
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_bytes() {
        for bytes in [
            &b"a\nb\n"[..],
            b"a\r\nb\r\n",
            b"a\r\nb",
            b"\xef\xbb\xbfa\r\n",
            b"a\r\nb\nc\r\n",
            b"a\rb",
            b"",
            "привет\n".as_bytes(),
        ] {
            let (text, format) = decode(bytes).unwrap();
            assert_eq!(encode(&text, format), bytes, "{bytes:?}");
        }
        let (text, format) = decode(b"a\r\nb\r\n").unwrap();
        assert_eq!((text.as_str(), format.ending), ("a\nb\n", LineEnding::CrLf));
        assert_eq!(encode("x\r\ny\n", format), b"x\r\ny\r\n");
    }

    #[test]
    fn refuses_binary_and_other_encodings() {
        assert_eq!(decode(b"\x7fELF\0\0").unwrap_err(), NotText::Binary);
        assert_eq!(decode(b"\xcf\xf0\xe8").unwrap_err(), NotText::NotUtf8);
    }
}
