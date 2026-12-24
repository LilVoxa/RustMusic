//! The arithmetic of the layout: how wide the margins are, how many cards, columns and cells
//! fit across a width and how large they are. Pure functions, so that they can be tested
//! without drawing anything.

/// Space between the floating panes and the edges of the window.
pub const SHELL_GAP: f32 = 10.0;
/// Width the sidebar takes from the window: its pane and the gap on its left.
pub const SIDEBAR_WIDTH: f32 = 240.0;
/// Width the queue takes from the window: its pane and the gap on its right.
pub const QUEUE_WIDTH: f32 = 330.0;
/// Where the content of a page starts, under the bar at the top of the window; it scrolls
/// under that bar.
pub const PAGE_TOP: f32 = crate::titlebar::HEIGHT + 12.0;

/// Narrowest and widest space around the content of the pages.
const MARGIN_MIN: f32 = 24.0;
const MARGIN_MAX: f32 = 48.0;

/// The space on each side of the content, for a main area `width` wide: 24 points in a small
/// window, growing with the window up to 48.
pub fn page_margin(width: f32) -> f32 {
    (width * 0.03).round().clamp(MARGIN_MIN, MARGIN_MAX)
}

/// Size of a page title for content `width` wide: from 28 points (narrow) to 40 (wide).
pub fn title_size(width: f32) -> f32 {
    let t = ((width - 500.0) / 1100.0).clamp(0.0, 1.0);
    (28.0 + 12.0 * t).round()
}

/// How much of the next card shows at the right end of a shelf that has more cards.
pub const SHELF_PEEK: f32 = 44.0;

/// A row of cards that scrolls sideways.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shelf {
    /// Cards fully in view.
    pub across: usize,
    /// Width of a card.
    pub card: f32,
    /// Space between two cards.
    pub gap: f32,
}

/// The cards of a shelf `width` wide, holding `count` cards, each close to `target` wide and
/// at least two across. The cards are stretched so that the row is filled exactly: by the
/// cards in view and [`SHELF_PEEK`] of the next one when there are more, by the cards alone
/// otherwise.
pub fn shelf(width: f32, target: f32, gap: f32, count: usize) -> Shelf {
    let width = width.max(1.0);
    let room = (width - SHELF_PEEK).max(1.0);
    let across = ((room / (target + gap)).round() as usize).max(2);
    let n = across as f32;
    let card = if count > across {
        (room - n * gap) / n
    } else {
        (width - (n - 1.0) * gap) / n
    };
    Shelf {
        across,
        card: card.max(40.0),
        gap,
    }
}

/// Columns that share a width evenly.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Columns {
    pub count: usize,
    pub width: f32,
    pub gap: f32,
}

impl Columns {
    /// The left edge of column `index`, from the left of the area.
    pub fn left(&self, index: usize) -> f32 {
        index as f32 * (self.width + self.gap)
    }
}

/// The columns of the tracks shelf of the home page in `width`: one to three, four when the
/// content is very wide, each at least 280 points.
pub fn track_columns(width: f32) -> Columns {
    let gap = 32.0;
    let min = 280.0;
    let most = if width >= 1400.0 { 4 } else { 3 };
    let count = (((width + gap) / (min + gap)).floor() as usize).clamp(1, most);
    let n = count as f32;
    Columns {
        count,
        width: ((width - (n - 1.0) * gap) / n).max(1.0),
        gap,
    }
}

/// The cells of a grid (albums, artists) `width` wide: as many as fit at about `target` wide,
/// never narrower than `min` (unless one column is all there is), stretched to fill the row.
pub fn grid_columns(width: f32, target: f32, min: f32, gap: f32) -> Columns {
    let width = width.max(1.0);
    let mut count = (((width + gap) / (target + gap)).round() as usize).max(1);
    let cell = |count: usize| (width - (count as f32 - 1.0) * gap) / count as f32;
    while count > 1 && cell(count) < min {
        count -= 1;
    }
    Columns {
        count,
        width: cell(count),
        gap,
    }
}

/// Below this content width, the album page puts its cover above its title instead of beside
/// it.
pub const ALBUM_STACK_BELOW: f32 = 560.0;
/// Space between the cover and the text of the album page's header.
pub const ALBUM_HEADER_GAP: f32 = 34.0;

/// The header of an album page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlbumHeader {
    /// The cover above the text (a narrow window) instead of beside it.
    pub stacked: bool,
    pub cover: f32,
    /// Size of the title and of the artist under it.
    pub title: f32,
    /// Width of the text block.
    pub text_width: f32,
}

/// The header of an album page `width` wide.
pub fn album_header(width: f32) -> AlbumHeader {
    if width < ALBUM_STACK_BELOW {
        let cover = width.clamp(1.0, 240.0);
        AlbumHeader {
            stacked: true,
            cover,
            title: 28.0,
            text_width: width.max(1.0),
        }
    } else {
        let cover = (width * 0.28).clamp(170.0, 280.0).round();
        AlbumHeader {
            stacked: false,
            cover,
            title: (cover * 0.125).clamp(26.0, 34.0).round(),
            text_width: width - cover - ALBUM_HEADER_GAP,
        }
    }
}

/// How much further out a row's rounded fill (hover, selection) reaches than the hairlines
/// between rows, on each side: the line sits inside the fill.
pub const ROW_FILL_OUTSET: f32 = 8.0;

/// Where the hairline under a row runs, from `left` to `right` (the row's fill), starting
/// `inset` after the left end (where the text starts) but never closer than
/// [`ROW_FILL_OUTSET`] to either end.
pub fn hairline_span(left: f32, right: f32, inset: f32) -> (f32, f32) {
    let start = left + inset.max(ROW_FILL_OUTSET);
    let end = (right - ROW_FILL_OUTSET).max(start);
    (start, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.01
    }

    #[test]
    fn margins_and_titles_grow_with_the_window() {
        assert!(close(page_margin(656.0), 24.0));
        assert!(close(page_margin(1036.0), 31.0));
        assert!(close(page_margin(1676.0), 48.0));
        assert!(close(page_margin(4000.0), 48.0));
        assert!(close(title_size(300.0), 28.0));
        assert!(title_size(972.0) > 30.0 && title_size(972.0) < 36.0);
        assert!(close(title_size(1580.0), 40.0));
    }

    #[test]
    fn the_album_shelf_fills_the_row_and_shows_the_next_card() {
        // About 1000 points: three across; 1920 wide: five; the smallest window: two.
        for (width, across) in [(972.0, 3), (1580.0, 5), (608.0, 2), (200.0, 2)] {
            let shelf = shelf(width, 300.0, 24.0, 12);
            assert_eq!(shelf.across, across, "{width}");
            let n = shelf.across as f32;
            let filled = n * (shelf.card + shelf.gap) + SHELF_PEEK;
            assert!(
                close(filled, width) || shelf.card <= 40.0,
                "{width}: {shelf:?}"
            );
            if width > 500.0 {
                assert!(
                    shelf.card > 240.0 && shelf.card < 330.0,
                    "{width}: {shelf:?}"
                );
            }
        }
        // With no more cards than fit, they fill the row alone.
        let few = shelf(972.0, 300.0, 24.0, 3);
        assert_eq!(few.across, 3);
        assert!(close(3.0 * few.card + 2.0 * few.gap, 972.0), "{few:?}");
    }

    #[test]
    fn the_tracks_shelf_has_one_to_four_even_columns() {
        for (width, count) in [
            (250.0, 1),
            (608.0, 2),
            (972.0, 3),
            (1300.0, 3),
            (1580.0, 4),
            (4000.0, 4),
        ] {
            let columns = track_columns(width);
            assert_eq!(columns.count, count, "{width}");
            let right = columns.left(columns.count - 1) + columns.width;
            assert!(close(right, width) || width < 280.0, "{width}: {columns:?}");
        }
    }

    #[test]
    fn grid_cells_fill_the_row() {
        for width in [280.0, 608.0, 972.0, 1268.0, 1580.0, 2400.0] {
            let columns = grid_columns(width, 210.0, 150.0, 24.0);
            let right = columns.left(columns.count - 1) + columns.width;
            assert!(close(right, width), "{width}: {columns:?}");
            assert!(columns.width >= 150.0 || columns.count == 1, "{width}");
            assert!(columns.width < 300.0 || columns.count == 1, "{width}");
        }
        assert_eq!(grid_columns(972.0, 210.0, 150.0, 24.0).count, 4);
        assert_eq!(grid_columns(1580.0, 210.0, 150.0, 24.0).count, 7);
        assert_eq!(grid_columns(100.0, 210.0, 150.0, 24.0).count, 1);
    }

    #[test]
    fn the_album_header_stacks_in_a_narrow_window() {
        let wide = album_header(972.0);
        assert!(!wide.stacked);
        assert!(wide.cover >= 260.0 && wide.cover <= 280.0, "{wide:?}");
        assert!(close(
            wide.cover + ALBUM_HEADER_GAP + wide.text_width,
            972.0
        ));
        assert!(album_header(1580.0).cover <= 280.0);
        // The smallest window keeps the cover beside the text, smaller.
        let small = album_header(608.0);
        assert!(!small.stacked);
        assert!(small.cover >= 170.0 && small.cover < 200.0, "{small:?}");
        let narrow = album_header(500.0);
        assert!(narrow.stacked);
        assert!(narrow.cover <= 240.0);
        let tiny = album_header(200.0);
        assert!(tiny.stacked && tiny.cover <= 200.0);
        // Just above the breakpoint the text still has room for the two buttons.
        let edge = album_header(ALBUM_STACK_BELOW);
        assert!(edge.text_width >= 300.0, "{edge:?}");
    }

    #[test]
    fn row_fills_reach_further_out_than_the_hairlines() {
        assert!((ROW_FILL_OUTSET - 8.0).abs() < f32::EPSILON);
        // A line across the whole row starts and ends 8 points inside the fill.
        assert_eq!(hairline_span(100.0, 900.0, 0.0), (108.0, 892.0));
        // A line that starts after a cover or a number keeps its start.
        assert_eq!(hairline_span(100.0, 900.0, 60.0), (160.0, 892.0));
        assert_eq!(hairline_span(100.0, 900.0, 5.0), (108.0, 892.0));
        // A row too narrow for a line gets none.
        let (start, end) = hairline_span(0.0, 10.0, 20.0);
        assert!(end <= start);
    }
}
