//! Classification of file content, shared by the preview and the editor so
//! both decide "binary" the same way.

/// Content is binary if it contains a NUL byte or is not valid UTF-8.
///
/// `truncated` means `bytes` is only the start of a longer file (the preview
/// reads at most `PREVIEW_LIMIT` bytes). A UTF-8 sequence that is incomplete
/// only because the buffer was cut off right there is then not an error, so a
/// text file never looks binary because of the limit. For complete content
/// (`truncated == false`) an incomplete sequence at the end is invalid.
pub fn is_binary(bytes: &[u8], truncated: bool) -> bool {
    if bytes.contains(&0) {
        return true;
    }
    match std::str::from_utf8(bytes) {
        Ok(_) => false,
        // `error_len() == None`: unexpected end of input, i.e. the invalid
        // part is an incomplete sequence at the very end.
        Err(err) => !(truncated && err.error_len().is_none()),
    }
}

/// The longest valid UTF-8 prefix of `bytes`, e.g. without a multi-byte
/// character cut off at the end.
pub fn utf8_prefix(bytes: &[u8]) -> &str {
    match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(err) => std::str::from_utf8(&bytes[..err.valid_up_to()]).unwrap_or(""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::PREVIEW_LIMIT;

    /// Checks both truncation states.
    fn binary_either_way(bytes: &[u8]) -> bool {
        let complete = is_binary(bytes, false);
        assert_eq!(complete, is_binary(bytes, true));
        complete
    }

    #[test]
    fn plain_ascii_is_text() {
        assert!(!binary_either_way(b"hello world\n\ttabs\r\n"));
    }

    #[test]
    fn empty_is_text() {
        assert!(!binary_either_way(b""));
    }

    #[test]
    fn utf8_with_umlauts_and_emoji_is_text() {
        assert!(!binary_either_way("Größe 日本語 🦀👍🏽\n".as_bytes()));
    }

    #[test]
    fn nul_in_the_middle_is_binary() {
        assert!(binary_either_way(b"abc\0def"));
    }

    #[test]
    fn invalid_utf8_in_the_middle_is_binary() {
        assert!(binary_either_way(&[b'a', 0xff, 0xfe, b'b']));
        // A lead byte followed by a non-continuation byte.
        assert!(binary_either_way(&[b'a', 0xc3, b'b']));
    }

    #[test]
    fn incomplete_sequence_at_the_end() {
        let bytes = [b'a', 0xc3];
        assert!(is_binary(&bytes, false), "complete file: broken");
        assert!(!is_binary(&bytes, true), "cut off by the limit: fine");
    }

    #[test]
    fn character_cut_at_the_preview_limit_is_no_false_alarm() {
        let limit = PREVIEW_LIMIT as usize;
        let mut text = "x".repeat(limit - 1);
        text.push('€'); // 3 bytes: only the first one fits.
        let buf = &text.as_bytes()[..limit];
        assert!(!is_binary(buf, true));
        assert!(is_binary(buf, false));
        assert_eq!(utf8_prefix(buf).len(), limit - 1);
    }

    #[test]
    fn latin1_is_binary() {
        assert!(binary_either_way(b"Gr\xf6\xdfe\n"));
    }

    #[test]
    fn utf16_with_bom_is_binary() {
        assert!(binary_either_way(&[0xff, 0xfe, b'H', 0, b'i', 0]));
        assert!(binary_either_way(&[0xfe, 0xff, 0, b'H', 0, b'i']));
    }

    #[test]
    fn utf8_prefix_drops_only_the_incomplete_tail() {
        assert_eq!(utf8_prefix("Größe".as_bytes()), "Größe");
        assert_eq!(utf8_prefix(&[b'a', b'b', 0xe2, 0x82]), "ab");
        assert_eq!(utf8_prefix(b""), "");
    }
}
