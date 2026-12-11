//! State of the full-screen help page: which mode's help it shows and how far
//! it is scrolled. Layout numbers, the key column width and the row striping
//! live here as pure functions so they can be tested without a terminal; the
//! drawing itself is in `ui.rs`.

use ratatui::style::Style;
use unicode_width::UnicodeWidthStr;

use crate::app::scrolled;
use crate::keymap::{self, Action, HelpItem, Mode};
use crate::theme::Theme;

/// Rows of the screen that are not table rows: the hint line at the bottom,
/// the frame's top and bottom border and the table header.
const CHROME_ROWS: u16 = 4;

/// Help page opened on top of `mode`. The mode below keeps its own state; the
/// page only remembers which help to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpPage {
    mode: Mode,
    offset: usize,
}

impl HelpPage {
    pub fn new(mode: Mode) -> Self {
        Self { mode, offset: 0 }
    }

    /// The mode the page was opened from (its help is shown).
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Index of the first table row shown.
    pub fn offset(&self) -> usize {
        self.offset
    }

    /// The table rows: every help entry of the mode, in table order.
    pub fn items(&self) -> Vec<HelpItem> {
        keymap::entries(self.mode)
    }

    /// Applies a scroll action for a table with `visible` rows. The offset
    /// never goes past the point where the last row is at the bottom, so
    /// when everything fits, scrolling does nothing. Other actions are
    /// ignored.
    pub fn scroll(&mut self, action: Action, visible: usize) {
        if let Some(offset) = scrolled(self.offset, action, self.items().len(), visible) {
            self.offset = offset;
        }
    }
}

/// Number of table rows that fit on a screen `height` rows high.
pub fn visible_rows(height: u16) -> usize {
    usize::from(height.saturating_sub(CHROME_ROWS))
}

/// Width of the key column: the widest key label in display cells, so all
/// keys of a mode line up.
pub fn key_column_width(items: &[HelpItem]) -> usize {
    items
        .iter()
        .map(|(keys, _)| keys.width())
        .max()
        .unwrap_or(0)
}

/// Stripe of the table header. Data row `index` is stripe `index + 1`, so the
/// header and the rows form one continuous zebra pattern.
const HEADER_STRIPE: usize = 0;

/// Style of stripe `stripe`: even stripes (starting with the header) get the
/// subtle background, odd stripes the normal one.
fn stripe_style(stripe: usize, theme: &Theme) -> Style {
    if stripe.is_multiple_of(2) {
        theme.help_row_alt
    } else {
        theme.help_row
    }
}

/// Style of the table header: stripe 0 plus the header's text style.
pub fn header_style(theme: &Theme) -> Style {
    stripe_style(HEADER_STRIPE, theme).patch(theme.help_header)
}

/// Style of table row `index` (counted in the table, not on screen), so the
/// stripes stay attached to their rows while scrolling.
pub fn row_style(index: usize, theme: &Theme) -> Style {
    stripe_style(index + 1, theme)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::THEME;

    #[test]
    fn opens_at_the_top_with_the_mode_s_entries() {
        let page = HelpPage::new(Mode::ViewerList);
        assert_eq!(page.mode(), Mode::ViewerList);
        assert_eq!(page.offset(), 0);
        assert_eq!(page.items(), keymap::entries(Mode::ViewerList));
    }

    #[test]
    fn scrolling_respects_the_bounds() {
        let mut page = HelpPage::new(Mode::ViewerList);
        let len = page.items().len();
        assert_eq!(len, 22);
        let visible = 3;
        let max = len - visible;

        page.scroll(Action::ScrollUp, visible);
        assert_eq!(page.offset(), 0);
        page.scroll(Action::ScrollDown, visible);
        assert_eq!(page.offset(), 1);
        for _ in 0..20 {
            page.scroll(Action::ScrollDown, visible);
        }
        assert_eq!(page.offset(), max);
        page.scroll(Action::ScrollUp, visible);
        assert_eq!(page.offset(), max - 1);

        page.scroll(Action::ScrollTop, visible);
        assert_eq!(page.offset(), 0);
        // Pages of 4 rows: 22 entries end with a shorter last page.
        let visible = 4;
        let max = len - visible;
        page.scroll(Action::PageDown, visible);
        assert_eq!(page.offset(), 4);
        page.scroll(Action::PageDown, visible);
        assert_eq!(page.offset(), 8);
        page.scroll(Action::PageDown, visible);
        assert_eq!(page.offset(), 12);
        page.scroll(Action::PageDown, visible);
        assert_eq!(page.offset(), 16);
        // The last page is shorter: clamped to the end.
        page.scroll(Action::PageDown, visible);
        assert_eq!(page.offset(), max);
        page.scroll(Action::PageUp, visible);
        assert_eq!(page.offset(), max - 4);
        page.scroll(Action::ScrollBottom, visible);
        assert_eq!(page.offset(), max);
    }

    #[test]
    fn scrolling_is_a_noop_when_everything_fits() {
        let mut page = HelpPage::new(Mode::ViewerList);
        let len = page.items().len();
        for visible in [len, len + 10] {
            for action in [
                Action::ScrollDown,
                Action::PageDown,
                Action::ScrollBottom,
                Action::ScrollUp,
            ] {
                page.scroll(action, visible);
                assert_eq!(page.offset(), 0, "{action:?}");
            }
        }
    }

    #[test]
    fn other_actions_do_not_scroll() {
        let mut page = HelpPage::new(Mode::ViewerList);
        page.scroll(Action::ScrollDown, 2);
        page.scroll(Action::Quit, 2);
        assert_eq!(page.offset(), 1);
    }

    #[test]
    fn zero_visible_rows_do_not_panic() {
        let mut page = HelpPage::new(Mode::Editor);
        page.scroll(Action::PageDown, 0);
        page.scroll(Action::ScrollBottom, 0);
        page.scroll(Action::PageUp, 0);
    }

    #[test]
    fn visible_rows_leave_room_for_frame_header_and_hints() {
        assert_eq!(visible_rows(24), 20);
        assert_eq!(visible_rows(4), 0);
        assert_eq!(visible_rows(0), 0);
    }

    #[test]
    fn key_column_uses_display_width() {
        // "j/k ↑/↓" is 7 cells but more bytes.
        assert_eq!(key_column_width(&[("j/k ↑/↓", "move"), ("q", "quit")]), 7);
        assert_eq!(key_column_width(&[]), 0);
    }

    #[test]
    fn header_is_the_first_stripe() {
        let header = header_style(&THEME);
        // Subtle background like the odd rows, text style of the header.
        assert_eq!(header.bg, THEME.help_row_alt.bg);
        assert_eq!(header.fg, THEME.help_header.fg);
        assert_eq!(header.add_modifier, THEME.help_header.add_modifier);
        // The first data row is the next stripe: normal background.
        assert_ne!(header.bg, row_style(0, &THEME).bg);
    }

    #[test]
    fn rows_alternate_between_two_theme_styles() {
        assert_eq!(row_style(0, &THEME), THEME.help_row);
        assert_eq!(row_style(1, &THEME), THEME.help_row_alt);
        assert_eq!(row_style(2, &THEME), THEME.help_row);
        assert_ne!(THEME.help_row.bg, THEME.help_row_alt.bg);
        // Same text color in both, only the background differs.
        assert_eq!(THEME.help_row.fg, THEME.help_row_alt.fg);
    }
}
