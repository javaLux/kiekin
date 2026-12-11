//! Hexdump in the style of `hexdump -C` for the preview of binary files,
//! colored by byte class. Pure functions without I/O; builds styled lines but
//! draws nothing.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::theme::Theme;

/// Bytes per line. A full line is 78 characters wide (see the tests).
const BYTES_PER_LINE: usize = 16;

/// Kind of a byte, decides its color in the hex and the ASCII column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ByteClass {
    /// 0x00.
    Null,
    /// 0x09, 0x0a, 0x0d, 0x20.
    Whitespace,
    /// 0x21..=0x7e.
    Printable,
    /// Other bytes below 0x80 (0x01..=0x1f without whitespace, 0x7f).
    Control,
    /// 0x80..=0xff.
    High,
}

fn classify(byte: u8) -> ByteClass {
    match byte {
        0x00 => ByteClass::Null,
        b'\t' | b'\n' | b'\r' | b' ' => ByteClass::Whitespace,
        0x21..=0x7e => ByteClass::Printable,
        0x80..=0xff => ByteClass::High,
        _ => ByteClass::Control,
    }
}

fn class_style(class: ByteClass, theme: &Theme) -> Style {
    match class {
        ByteClass::Null => theme.hex_null,
        ByteClass::Whitespace => theme.hex_space,
        ByteClass::Printable => theme.hex_ascii,
        ByteClass::Control => theme.hex_control,
        ByteClass::High => theme.hex_high,
    }
}

/// Formats `bytes` as hexdump lines, 16 bytes each:
///
/// ```text
/// 00000000  7f 45 4c 46 02 01 01 00  00 00 00 00 00 00 00 00  |.ELF............|
/// ```
///
/// Offset in 8 hex digits, two groups of 8 bytes, ASCII column with "." for
/// non-printable bytes (only 0x20..=0x7e are printable). On a short last line
/// the hex area is padded so the ASCII column stays aligned; the ASCII column
/// itself is not padded (like `hexdump -C`). No bytes, no lines.
///
/// Styles from `theme`: offset `hex_offset`; each byte in the hex and the
/// ASCII column in the color of its class (`hex_null`, `hex_space`,
/// `hex_ascii`, `hex_control`, `hex_high`), "." placeholders additionally
/// dimmed; "|", group gap and padding `hex_separator`. Neighboring spans of
/// the same style are merged, so a run of zeros is one span.
pub fn hexdump(bytes: &[u8], theme: &Theme) -> Vec<Line<'static>> {
    bytes
        .chunks(BYTES_PER_LINE)
        .enumerate()
        .map(|(i, chunk)| line(i * BYTES_PER_LINE, chunk, theme))
        .collect()
}

fn line(offset: usize, chunk: &[u8], theme: &Theme) -> Line<'static> {
    let mut spans = Vec::new();
    push(&mut spans, &format!("{offset:08x} "), theme.hex_offset);
    for slot in 0..BYTES_PER_LINE {
        if slot == BYTES_PER_LINE / 2 {
            push(&mut spans, " ", theme.hex_separator);
        }
        match chunk.get(slot) {
            Some(&byte) => push(
                &mut spans,
                &format!(" {byte:02x}"),
                class_style(classify(byte), theme),
            ),
            None => push(&mut spans, "   ", theme.hex_separator),
        }
    }
    push(&mut spans, "  |", theme.hex_separator);
    for &byte in chunk {
        let style = class_style(classify(byte), theme);
        if (0x20..=0x7e).contains(&byte) {
            push(&mut spans, char::from(byte).encode_utf8(&mut [0; 4]), style);
        } else {
            push(&mut spans, ".", style.add_modifier(Modifier::DIM));
        }
    }
    push(&mut spans, "|", theme.hex_separator);
    Line::from(spans)
}

/// Appends `text` with `style`, extending the last span if it has the same
/// style.
fn push(spans: &mut Vec<Span<'static>>, text: &str, style: Style) {
    match spans.last_mut() {
        Some(last) if last.style == style => last.content.to_mut().push_str(text),
        _ => spans.push(Span::styled(text.to_string(), style)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::THEME;

    /// Width of a full line in characters.
    const LINE_WIDTH: usize = 78;

    /// The text of the lines, without styles.
    fn plain(bytes: &[u8]) -> Vec<String> {
        hexdump(bytes, &THEME)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    /// Style of the character in column `col` (0-based) of `line`.
    fn style_at(line: &Line, col: usize) -> Style {
        let mut start = 0;
        for span in &line.spans {
            let len = span.content.chars().count();
            if col < start + len {
                return span.style;
            }
            start += len;
        }
        panic!("column {col} beyond {line:?}");
    }

    /// Column of the first hex digit of byte `slot` (0..16).
    fn hex_col(slot: usize) -> usize {
        10 + 3 * slot + usize::from(slot >= BYTES_PER_LINE / 2)
    }

    /// Column of byte `slot` in the ASCII column.
    fn ascii_col(slot: usize) -> usize {
        61 + slot
    }

    #[test]
    fn exactly_16_bytes() {
        let bytes = [
            0x7f, 0x45, 0x4c, 0x46, 0x02, 0x01, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        let lines = plain(&bytes);
        assert_eq!(
            lines,
            ["00000000  7f 45 4c 46 02 01 01 00  00 00 00 00 00 00 00 00  |.ELF............|"]
        );
        assert_eq!(lines[0].len(), LINE_WIDTH);
        assert_eq!(hexdump(&bytes, &THEME)[0].width(), LINE_WIDTH);
    }

    #[test]
    fn one_byte_is_padded() {
        assert_eq!(
            plain(b"A"),
            ["00000000  41                                                |A|"]
        );
    }

    #[test]
    fn seventeen_bytes_keep_the_ascii_column_aligned() {
        let lines = plain(b"0123456789abcdefg");
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines[0],
            "00000000  30 31 32 33 34 35 36 37  38 39 61 62 63 64 65 66  |0123456789abcdef|"
        );
        assert_eq!(
            lines[1],
            "00000010  67                                                |g|"
        );
        assert_eq!(lines[0].find('|'), lines[1].find('|'));
    }

    #[test]
    fn padding_after_the_group_gap() {
        let lines = plain(b"0123456789");
        assert_eq!(
            lines[0],
            "00000000  30 31 32 33 34 35 36 37  38 39                    |0123456789|"
        );
        assert_eq!(lines[0].find('|'), Some(60));
    }

    #[test]
    fn no_bytes_no_lines() {
        assert!(hexdump(&[], &THEME).is_empty());
    }

    #[test]
    fn non_printable_bytes_become_dots() {
        let lines = plain(&[0x00, 0x1f, 0x20, 0x7e, 0x7f, 0x80, 0xff]);
        assert_eq!(
            lines[0],
            "00000000  00 1f 20 7e 7f 80 ff                              |.. ~...|"
        );
    }

    #[test]
    fn offsets_over_several_lines() {
        let bytes: Vec<u8> = (0..=255).cycle().take(16 * 3 + 5).collect();
        let lines = plain(&bytes);
        assert_eq!(lines.len(), 4);
        let offsets: Vec<&str> = lines.iter().map(|l| &l[..8]).collect();
        assert_eq!(offsets, ["00000000", "00000010", "00000020", "00000030"]);
        assert!(lines[..3].iter().all(|l| l.len() == LINE_WIDTH));
        assert!(lines[1].starts_with("00000010  10 11 12 13 14 15 16 17  18 19 1a 1b"));
    }

    #[test]
    fn large_offsets_use_lowercase_hex() {
        let lines = plain(&vec![b'x'; 64 * 1024]);
        assert_eq!(lines.len(), 4096);
        assert!(lines[4095].starts_with("0000fff0  "));
    }

    #[test]
    fn bytes_are_classified() {
        let cases = [
            (0x00, ByteClass::Null),
            (b'\t', ByteClass::Whitespace),
            (b'\n', ByteClass::Whitespace),
            (b'\r', ByteClass::Whitespace),
            (b' ', ByteClass::Whitespace),
            (b'!', ByteClass::Printable),
            (b'A', ByteClass::Printable),
            (b'~', ByteClass::Printable),
            (0x01, ByteClass::Control),
            (0x1f, ByteClass::Control),
            (0x7f, ByteClass::Control),
            (0x80, ByteClass::High),
            (0xff, ByteClass::High),
        ];
        for (byte, class) in cases {
            assert_eq!(classify(byte), class, "{byte:#04x}");
        }
    }

    #[test]
    fn hex_digits_have_the_style_of_their_class() {
        let bytes = [0x00, b'A', 0x0a, 0x01, 0xff];
        let expected = [
            THEME.hex_null,
            THEME.hex_ascii,
            THEME.hex_space,
            THEME.hex_control,
            THEME.hex_high,
        ];
        let line = &hexdump(&bytes, &THEME)[0];
        for (slot, style) in expected.into_iter().enumerate() {
            assert_eq!(style_at(line, hex_col(slot)), style, "slot {slot}");
            assert_eq!(style_at(line, hex_col(slot) + 1), style, "slot {slot}");
        }
    }

    #[test]
    fn ascii_column_follows_the_class_and_dims_the_dots() {
        let line = &hexdump(&[0x00, b'A', 0x0a, b' ', 0x01, 0xff], &THEME)[0];
        let dim = |style: Style| style.add_modifier(Modifier::DIM);
        let expected = [
            dim(THEME.hex_null),
            THEME.hex_ascii,
            dim(THEME.hex_space),
            THEME.hex_space,
            dim(THEME.hex_control),
            dim(THEME.hex_high),
        ];
        for (slot, style) in expected.into_iter().enumerate() {
            assert_eq!(style_at(line, ascii_col(slot)), style, "slot {slot}");
        }
    }

    #[test]
    fn offset_and_separators_are_dimmed() {
        let line = &hexdump(&[b'A'; 16], &THEME)[0];
        for col in 0..9 {
            assert_eq!(style_at(line, col), THEME.hex_offset, "col {col}");
        }
        // Gap between the two groups and both bars around the ASCII column.
        for col in [hex_col(8) - 2, 60, LINE_WIDTH - 1] {
            assert_eq!(style_at(line, col), THEME.hex_separator, "col {col}");
        }
    }

    #[test]
    fn short_last_line_pads_in_the_separator_style() {
        let lines = hexdump(b"0123456789abcdefg", &THEME);
        let last = &lines[1];
        // Hex area padded up to the bar at 60, then "|g|".
        assert_eq!(last.width(), 63);
        assert_eq!(style_at(last, hex_col(0)), THEME.hex_ascii);
        assert_eq!(style_at(last, hex_col(1)), THEME.hex_separator);
        assert_eq!(style_at(last, 60), THEME.hex_separator);
        assert_eq!(style_at(last, ascii_col(0)), THEME.hex_ascii);
    }

    #[test]
    fn neighboring_spans_of_one_style_are_merged() {
        let line = &hexdump(&[0; 16], &THEME)[0];
        let contents: Vec<&str> = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(
            contents,
            [
                "00000000 ",
                " 00 00 00 00 00 00 00 00",
                " ",
                " 00 00 00 00 00 00 00 00",
                "  |",
                "................",
                "|",
            ]
        );
    }
}
