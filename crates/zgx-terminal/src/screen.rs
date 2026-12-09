//! A terminal's state as the bytes that make it again: fed to a terminal
//! of the same size and scrollback, whatever it held (they start by
//! resetting it, the palette too), they give the same cells (in
//! the scrollback, on the screen, and on the screen not shown), the same
//! cursor and pen, and the same modes, so output that follows reads the
//! same in both. A session host sends them to a window attaching to one of
//! its shells, then the shell's output as it comes.
//!
//! Half of a wide character whose other half was cut off (by inserting,
//! deleting or erasing characters) is carried, by writing the whole and
//! erasing, inserting or deleting the other half: output that follows treats
//! it as the original did.
//!
//! Not carried: the mark left by a wide character that wrapped anywhere but
//! a line's end, and such a half at the end of a wrapping line; the
//! screen's last line marked as wrapping (scrolling can leave it so, with no
//! line after it to have wrapped into), and the mark anywhere but a line's
//! end (inserting and deleting move it with its cell); tab stops
//! set by the program; the cursor DECSC saved where the cursor is outside
//! the scroll region in origin mode, or waiting to wrap in it (placing it
//! takes the slot); the cursor waiting to wrap on a line that wrapped since
//! (ESC 8 can leave it so); the title (the host reports it apart) and pictures.

use alacritty_terminal::{
    grid::{Cursor, Dimensions, Grid, Row},
    index::{Column, Line},
    term::{
        Term, TermMode,
        cell::{Cell, Flags, Hyperlink},
        color::COUNT,
    },
    vte::ansi::{CharsetIndex, Color, CursorShape, KeyboardModes, NamedColor, StandardCharset},
};
use std::io::Write;

/// The bytes that make `term`'s state again in a fresh terminal.
pub fn screen_bytes<T>(term: &Term<T>) -> Vec<u8> {
    let mut out = Vec::with_capacity(4096);
    out.extend_from_slice(b"\x1bc\x1b]104\x1b\\\x1b]110\x1b\\\x1b]111\x1b\\\x1b]112\x1b\\");
    let mode = *term.mode();
    let alt = mode.contains(TermMode::ALT_SCREEN);
    let (shown_stack, other_stack) = term.keyboard_mode_stacks();
    let (primary, primary_stack) =
        if alt { (term.inactive_grid(), other_stack) } else { (term.grid(), shown_stack) };

    out.extend_from_slice(b"\x1b[?2027l");
    if mode.contains(TermMode::GRAPHEME_CLUSTERING) {
        out.extend_from_slice(b"\x1b[?2027h");
    }
    write_colors(&mut out, term);
    if !alt {
        out.extend_from_slice(b"\x1b[?1049h");
        write_keyboard(&mut out, other_stack);
        let other = term.inactive_grid();
        write_cursor(&mut out, other, &other.saved_cursor, CharsetIndex::G0);
        out.extend_from_slice(b"\x1b[0m\x1b(B\x1b)B\x0f\x1b[?1049l");
    }
    write_lines(&mut out, primary, true);
    if alt {
        write_cursor(&mut out, primary, &primary.saved_cursor, CharsetIndex::G0);
        write_keyboard(&mut out, primary_stack);
        out.extend_from_slice(b"\x1b[?1049h\x1b[H\x1b[0m\x1b(B\x1b)B\x0f");
        write_lines(&mut out, term.grid(), false);
    }
    write_keyboard(&mut out, shown_stack);
    let grid = term.grid();
    write_cursor(&mut out, grid, &grid.saved_cursor, CharsetIndex::G0);
    let region = term.scroll_region();
    if region.start.0 != 0 || region.end.0 as usize != term.screen_lines() {
        let _ = write!(out, "\x1b[{};{}r", region.start.0 + 1, region.end.0);
    }
    write_modes(&mut out, mode, EARLY_MODES.difference(TermMode::ORIGIN));
    let cursor = &grid.cursor;
    let line = cursor.point.line;
    let inside = region.start <= line && line < region.end;
    if mode.contains(TermMode::ORIGIN) && inside && !cursor.input_needs_wrap {
        out.extend_from_slice(b"\x1b[?6h");
        let _ = write!(out, "\x1b[{};{}H", line.0 - region.start.0 + 1, cursor.point.column.0 + 1);
    } else {
        place(&mut out, grid, cursor);
        if mode.contains(TermMode::ORIGIN) {
            write_link(&mut out, None);
            write_cursor_pen(&mut out, cursor);
            write_charsets(&mut out, &cursor.charsets, CharsetIndex::G0);
            out.extend_from_slice(b"\x1b7\x1b[?6h\x1b8");
        }
    }
    if let Some(style) = term.program_cursor_style() {
        let shape = match style.shape {
            CursorShape::Block | CursorShape::HollowBlock | CursorShape::Hidden => 1,
            CursorShape::Underline => 3,
            CursorShape::Beam => 5,
        };
        let _ = write!(out, "\x1b[{} q", shape + u8::from(!style.blinking));
    }
    write_link(&mut out, None);
    write_cursor_pen(&mut out, cursor);
    write_charsets(&mut out, &cursor.charsets, term.active_charset());
    write_modes(&mut out, mode, LATE_MODES);
    out
}

/// How the line before ended, for the next.
#[derive(Clone, Copy, PartialEq)]
enum Carry {
    /// On a line of its own: the next starts after a line feed.
    Nothing,
    /// Wrapping: its last cell written, the wrap pending.
    Wrap,
    /// Wrapping a wide character that didn't fit: a placeholder for it was
    /// written at the next line's start, which the next erases first (writing over
    /// it would clear the mark it left).
    WideWrap,
}

/// Every line of `grid`, the scrollback's first when `history`, each
/// written to its last cell that isn't blank, ending on the screen's last.
/// The rest of each line is erased with the default pen: a line a wrap
/// scrolled in was filled with the pen's ground then (BCE).
fn write_lines(out: &mut Vec<u8>, grid: &Grid<Cell>, history: bool) {
    let columns = grid.columns();
    let top = if history { -(grid.history_size() as i32) } else { 0 };
    let bottom = grid.screen_lines() as i32 - 1;
    write_link(out, None);
    let mut link: Option<Hyperlink> = None;
    let mut carry = Carry::Nothing;
    for line in top..=bottom {
        let row = &grid[Line(line)];
        let last = &row[Column(columns - 1)];
        let wraps = last.flags.contains(Flags::WRAPLINE);
        let end = if wraps {
            columns
        } else {
            (0..columns)
                .rev()
                .find(|&column| !blank(&row[Column(column)], row.extra(Column(column)).is_some()))
                .map_or(0, |column| column + 1)
                .max(usize::from(carry == Carry::Wrap))
        };
        out.extend_from_slice(b"\x1b[0m");
        if carry == Carry::WideWrap {
            out.extend_from_slice(b"\r\x1b[2X");
        }
        // Where the cursor is, if known, and the column after the last
        // cell written.
        let mut cursor = Some(0);
        let mut next = 0;
        // The column after the last half of a wide character placed alone.
        let mut placed = 0;
        let flags = |column: usize| row[Column(column)].flags;
        let lone_spacer = |column: usize| {
            column < columns
                && flags(column).contains(Flags::WIDE_CHAR_SPACER)
                && (column == 0 || !flags(column - 1).contains(Flags::WIDE_CHAR))
        };
        let lone_wide = |column: usize| {
            flags(column).contains(Flags::WIDE_CHAR)
                && (column + 1 == columns || !flags(column + 1).contains(Flags::WIDE_CHAR_SPACER))
        };
        if end > 0 && lone_spacer(0) {
            write_in_pen(out, row, 0, None, "中");
            out.extend_from_slice(b"\r\x1b[P");
            link = None;
        } else if carry == Carry::Wrap {
            // The wrap made before anything moves the cursor, which would
            // cancel it; the cell is written again in its turn.
            write_in_pen(out, row, 0, None, " ");
            cursor = Some(1);
            link = None;
        }
        for column in 0..end {
            let cell = &row[Column(column)];
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                || (column + 1 == columns
                    && (cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) || lone_wide(column)))
            {
                continue;
            }
            let last_of = if cell.flags.contains(Flags::WIDE_CHAR) && !lone_wide(column) {
                column + 1
            } else {
                column
            };
            if lone_spacer(last_of + 1) {
                write_in_pen(out, row, last_of + 1, Some(last_of), "中");
                let _ = write!(out, "\x1b[{}G\x1b[X", last_of + 1);
                cursor = None;
                link = None;
                placed = last_of + 2;
            }
            if last_of + 2 == columns && lone_wide(columns - 1) {
                let wide = &row[Column(columns - 1)];
                let mut text = String::from(wide.c);
                text.extend(row.zerowidth(Column(columns - 1)).unwrap_or_default());
                write_in_pen(out, row, columns - 1, Some(last_of), &text);
                let _ = write!(out, "\x1b[{}G\x1b[@", last_of + 1);
                cursor = None;
                link = None;
                placed = columns;
            }
            if cursor != Some(column) {
                let _ = write!(out, "\x1b[{}G", column + 1);
            }
            let here = row.hyperlink(Column(column));
            if here != link {
                write_link(out, here.as_ref());
                link = here.clone();
            }
            write_pen(out, cell, None, row.underline_color(Column(column)));
            next = column + if cell.flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 };
            if cell.c == '\t' {
                let _ = write!(out, " \x1b[{}G\t", column + 1);
                cursor = None;
                next = column + 1;
                continue;
            }
            write_char(out, cell, row.zerowidth(Column(column)));
            cursor = Some(next);
            if lone_wide(column) && column + 1 < columns {
                let _ = write!(out, "\x1b[{}G\x1b[0m\x1b[X", column + 2);
                write_pen(out, cell, None, row.underline_color(Column(column)));
                next = column + 1;
                cursor = Some(next);
            }
        }
        if link.is_some() {
            write_link(out, None);
            link = None;
        }
        out.extend_from_slice(b"\x1b[0m");
        let next = next.max(placed);
        if next < columns {
            if cursor != Some(next) {
                let _ = write!(out, "\x1b[{}G", next + 1);
            }
            out.extend_from_slice(b"\x1b[K");
            cursor = Some(next);
        }
        carry = if !wraps {
            if line != bottom {
                out.extend_from_slice(b"\r\n");
            }
            Carry::Nothing
        } else if last.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) && line != bottom {
            write_in_pen(out, row, columns - 1, Some(columns - 1), "中");
            Carry::WideWrap
        } else {
            if cursor == Some(columns) {
            } else if lone_spacer(columns - 1) && columns > 2 {
                // Waiting to wrap after a whole wide character, saved, its
                // first half made what it was again, restored.
                write_in_pen(out, row, columns - 1, Some(columns - 2), "中");
                out.extend_from_slice(b"\x1b7");
                let _ = write!(out, "\x1b[{}G\x1b[X", columns - 1);
                let first = if flags(columns - 2).contains(Flags::WIDE_CHAR_SPACER) {
                    columns - 3
                } else {
                    columns - 2
                };
                let cell = &row[Column(first)];
                let mut text = String::from(cell.c);
                text.extend(row.zerowidth(Column(first)).unwrap_or_default());
                write_in_pen(out, row, first, Some(first), &text);
                out.extend_from_slice(b"\x1b8");
            } else {
                write_in_pen(out, row, columns - 1, Some(columns - 1), " ");
            }
            Carry::Wrap
        };
    }
}

/// `text` written from column `at` (where the cursor is if none: a wrap
/// pending stays so) in the pen of `row`'s cell at `column`, its link
/// closed after.
fn write_in_pen(out: &mut Vec<u8>, row: &Row<Cell>, column: usize, at: Option<usize>, text: &str) {
    let column = Column(column);
    let link = row.hyperlink(column);
    if let Some(at) = at {
        let _ = write!(out, "\x1b[{}G", at + 1);
    }
    write_link(out, link.as_ref());
    write_pen(out, &row[column], None, row.underline_color(column));
    out.extend_from_slice(text.as_bytes());
    if link.is_some() {
        write_link(out, None);
    }
    out.extend_from_slice(b"\x1b[0m");
}

/// A cell nothing marks: a space in the default colours, with no extra.
fn blank(cell: &Cell, extra: bool) -> bool {
    cell.c == ' '
        && !extra
        && cell.fg == Color::Named(NamedColor::Foreground)
        && cell.bg == Color::Named(NamedColor::Background)
        && (cell.flags - Flags::WRAPLINE).is_empty()
}

/// `cursor` of `grid` placed where it is, with its pen and character sets,
/// `active` the set in use.
/// Saved (DECSC) as it is: waiting to wrap on a line that has wrapped
/// since, the mark that writing the cell again cleared is made again by
/// wrapping onto the next line, then the cursor restored.
fn write_cursor(out: &mut Vec<u8>, grid: &Grid<Cell>, cursor: &Cursor<Cell>, active: CharsetIndex) {
    place(out, grid, cursor);
    write_link(out, None);
    write_cursor_pen(out, cursor);
    write_charsets(out, &cursor.charsets, active);
    out.extend_from_slice(b"\x1b7");
    let line = cursor.point.line;
    let last = grid[line][Column(grid.columns() - 1)].flags;
    if cursor.input_needs_wrap && last.contains(Flags::WRAPLINE) && line.0 + 1 < grid.screen_lines() as i32 {
        let row: &Row<Cell> = &grid[line + 1];
        let cell = &row[Column(0)];
        if last.contains(Flags::LEADING_WIDE_CHAR_SPACER) && cell.flags.contains(Flags::WIDE_CHAR) {
            // Wrapped from the last cell, not after it, onto cells that
            // hold nothing (writing over a wide character clears the mark).
            cup(out, line.0 + 1, 0);
            out.extend_from_slice(b"\x1b[0m\x1b[2X");
            cup(out, line.0, grid.columns() - 1);
        }
        write_link(out, None);
        write_pen(out, cell, row.hyperlink(Column(0)), row.underline_color(Column(0)));
        write_char(out, cell, row.zerowidth(Column(0)));
        write_link(out, None);
        out.extend_from_slice(b"\x1b8");
    }
}

/// `cursor`'s pen: what it writes cells with, link and underline colour too.
fn write_cursor_pen(out: &mut Vec<u8>, cursor: &Cursor<Cell>) {
    let extra = cursor.template_extra.as_deref();
    write_pen(
        out,
        &cursor.template,
        extra.and_then(|e| e.hyperlink()).cloned(),
        extra.and_then(|e| e.underline_color()),
    );
}

/// The cursor moved to where `cursor` of `grid` is; waiting to wrap there,
/// by writing the line's last cell again.
fn place(out: &mut Vec<u8>, grid: &Grid<Cell>, cursor: &Cursor<Cell>) {
    let line = cursor.point.line;
    if !cursor.input_needs_wrap {
        cup(out, line.0, cursor.point.column.0);
        return;
    }
    let last = grid.columns() - 1;
    let row = &grid[line];
    let cell = &row[Column(last)];
    let (column, cell) = if cell.flags.contains(Flags::WIDE_CHAR_SPACER) && last > 0 {
        (last - 1, &row[Column(last - 1)])
    } else {
        (last, cell)
    };
    cup(out, line.0, column);
    write_link(out, None);
    write_pen(out, cell, row.hyperlink(Column(column)), row.underline_color(Column(column)));
    write_char(out, cell, row.zerowidth(Column(column)));
    write_link(out, None);
}

fn cup(out: &mut Vec<u8>, line: i32, column: usize) {
    let _ = write!(out, "\x1b[{};{}H", line + 1, column + 1);
}

fn write_char(out: &mut Vec<u8>, cell: &Cell, zerowidth: Option<&[char]>) {
    let mut buffer = [0; 4];
    out.extend_from_slice(cell.c.encode_utf8(&mut buffer).as_bytes());
    for &c in zerowidth.unwrap_or_default() {
        out.extend_from_slice(c.encode_utf8(&mut buffer).as_bytes());
    }
}

fn write_link(out: &mut Vec<u8>, link: Option<&Hyperlink>) {
    match link {
        Some(link) => {
            let _ = write!(out, "\x1b]8;id={};{}\x1b\\", link.id(), link.uri());
        }
        None => out.extend_from_slice(b"\x1b]8;;\x1b\\"),
    }
}

/// SGR for `cell`'s colours and attributes, from a reset pen.
fn write_pen(out: &mut Vec<u8>, cell: &Cell, link: Option<Hyperlink>, underline: Option<Color>) {
    out.extend_from_slice(b"\x1b[0");
    let flags = cell.flags;
    for (flag, code) in [
        (Flags::BOLD, "1"),
        (Flags::DIM, "2"),
        (Flags::ITALIC, "3"),
        (Flags::INVERSE, "7"),
        (Flags::HIDDEN, "8"),
        (Flags::STRIKEOUT, "9"),
        (Flags::UNDERLINE, "4"),
        (Flags::DOUBLE_UNDERLINE, "4:2"),
        (Flags::UNDERCURL, "4:3"),
        (Flags::DOTTED_UNDERLINE, "4:4"),
        (Flags::DASHED_UNDERLINE, "4:5"),
    ] {
        if flags.contains(flag) {
            let _ = write!(out, ";{code}");
        }
    }
    write_color(out, cell.fg, 30);
    write_color(out, cell.bg, 40);
    if let Some(color) = underline {
        write_color(out, color, 50);
    }
    out.push(b'm');
    if let Some(link) = link {
        write_link(out, Some(&link));
    }
}

/// `;` and the SGR for `color` as a foreground (`base` 30), background (40)
/// or underline colour (50).
fn write_color(out: &mut Vec<u8>, color: Color, base: u16) {
    let extended = base + 8;
    match color {
        Color::Spec(rgb) => {
            let _ = write!(out, ";{extended};2;{};{};{}", rgb.r, rgb.g, rgb.b);
        }
        Color::Indexed(index) => {
            let _ = write!(out, ";{extended};5;{index}");
        }
        Color::Named(named) => {
            let index = named as usize;
            match (index, base) {
                (0..=7, 30 | 40) => {
                    let _ = write!(out, ";{}", base as usize + index);
                }
                (8..=15, 30 | 40) => {
                    let _ = write!(out, ";{}", base as usize + 60 + index - 8);
                }
                (0..=15, _) => {
                    let _ = write!(out, ";{extended};5;{index}");
                }
                _ => match named {
                    NamedColor::Foreground if base == 30 => {}
                    NamedColor::Background if base == 40 => {}
                    _ => {
                        let _ = write!(out, ";{}", base + 9);
                    }
                },
            }
        }
    }
}

fn write_colors<T>(out: &mut Vec<u8>, term: &Term<T>) {
    let colors = term.colors();
    for index in 0..COUNT {
        let Some(rgb) = colors[index] else {
            continue;
        };
        let code = match index {
            0..=255 => format!("4;{index};"),
            256 => "10;".into(),
            257 => "11;".into(),
            258 => "12;".into(),
            _ => continue,
        };
        let _ = write!(
            out,
            "\x1b]{code}rgb:{:02x}/{:02x}/{:02x}\x1b\\",
            rgb.r, rgb.g, rgb.b
        );
    }
}

fn write_charsets(
    out: &mut Vec<u8>,
    charsets: &alacritty_terminal::grid::Charsets,
    active: CharsetIndex,
) {
    for (index, designator) in [(CharsetIndex::G0, b'('), (CharsetIndex::G1, b')')] {
        let set = match charsets[index] {
            StandardCharset::Ascii => b'B',
            StandardCharset::SpecialCharacterAndLineDrawing => b'0',
        };
        out.extend_from_slice(&[0x1b, designator, set]);
    }
    out.push(if active == CharsetIndex::G1 { 0x0e } else { 0x0f });
}

/// The kitty keyboard modes: the stack emptied, then each pushed in order.
fn write_keyboard(out: &mut Vec<u8>, stack: &[KeyboardModes]) {
    if stack.is_empty() {
        return;
    }
    let _ = write!(out, "\x1b[<{}u", stack.len());
    for modes in stack {
        let _ = write!(out, "\x1b[>{}u", modes.bits());
    }
}

/// The modes set before the cursor is placed (origin mode places it
/// relative to the scroll region).
const EARLY_MODES: TermMode = TermMode::ANY
    .difference(TermMode::LINE_WRAP)
    .difference(TermMode::INSERT)
    .difference(TermMode::LINE_FEED_NEW_LINE);
/// The modes set last: writing the cursor's cell again (a wrap pending)
/// would insert, or not wrap, with them.
const LATE_MODES: TermMode = TermMode::LINE_WRAP
    .union(TermMode::INSERT)
    .union(TermMode::LINE_FEED_NEW_LINE);

/// Each of `which` that differs from a fresh terminal's, as DEC private
/// modes or ANSI modes set or reset.
fn write_modes(out: &mut Vec<u8>, mode: TermMode, which: TermMode) {
    let fresh = TermMode::default();
    for (flag, code) in [
        (TermMode::APP_CURSOR, "?1"),
        (TermMode::ORIGIN, "?6"),
        (TermMode::LINE_WRAP, "?7"),
        (TermMode::SHOW_CURSOR, "?25"),
        (TermMode::MOUSE_REPORT_CLICK, "?1000"),
        (TermMode::MOUSE_DRAG, "?1002"),
        (TermMode::MOUSE_MOTION, "?1003"),
        (TermMode::FOCUS_IN_OUT, "?1004"),
        (TermMode::UTF8_MOUSE, "?1005"),
        (TermMode::SGR_MOUSE, "?1006"),
        (TermMode::ALTERNATE_SCROLL, "?1007"),
        (TermMode::URGENCY_HINTS, "?1042"),
        (TermMode::BRACKETED_PASTE, "?2004"),
        (TermMode::INSERT, "4"),
        (TermMode::LINE_FEED_NEW_LINE, "20"),
    ] {
        if which.contains(flag) && mode.contains(flag) != fresh.contains(flag) {
            let set = if mode.contains(flag) { 'h' } else { 'l' };
            let _ = write!(out, "\x1b[{code}{set}");
        }
    }
    if which.contains(TermMode::APP_KEYPAD) && mode.contains(TermMode::APP_KEYPAD) {
        out.extend_from_slice(b"\x1b=");
    }
}

#[cfg(test)]
mod tests {
    use crate::{GridSize, Session, SessionOptions};
    use alacritty_terminal::{
        grid::{Dimensions, Grid},
        index::{Column, Line},
        term::{
            Term, TermMode,
            cell::{Cell, Flags},
        },
    };
    use alacritty_terminal::grid::Cursor;

    /// xorshift64*: the same streams on every run, without a dependency.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
        fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
            items[self.below(items.len() as u64) as usize]
        }
    }

    const COLUMNS: u16 = 20;
    const ROWS: u16 = 8;
    const SCROLLBACK: usize = 50;

    /// Output a program might write: text (wide, joined and emoji too),
    /// line moves, colours and attributes, erasing, inserting and deleting,
    /// scroll regions, the alternate screen, modes, character sets, links,
    /// cursor shapes, keyboard modes and palette changes.
    fn output(rng: &mut Rng, pieces: usize) -> Vec<u8> {
        let mut out = String::new();
        for _ in 0..pieces {
            match rng.below(16) {
                0..=4 => {
                    for _ in 0..1 + rng.below(24) {
                        out.push_str(rng.pick(&[
                            "a", "b", "Z", "0", " ", "-", "中", "é", "e\u{301}", "👍", "q",
                        ]));
                    }
                }
                5 => out.push_str(rng.pick(&["\r\n", "\n", "\r", "\x08", "\t"])),
                6 => {
                    let sgr = rng.pick(&[
                        "0", "1", "2", "3", "4", "4:3", "7", "8", "9", "22", "24", "31", "42",
                        "95", "104", "38;5;123", "48;2;10;200;30", "58;5;9", "39", "49",
                    ]);
                    out.push_str(&format!("\x1b[{sgr}m"));
                }
                7 => out.push_str(&format!(
                    "\x1b[{};{}H",
                    1 + rng.below(u64::from(ROWS)),
                    1 + rng.below(u64::from(COLUMNS) + 2)
                )),
                8 => {
                    let n = 1 + rng.below(4);
                    let code = rng.pick(&["A", "B", "C", "D", "J", "K", "X", "@", "P", "L", "M", "S", "T"]);
                    let n = if matches!(code, "J" | "K") { rng.below(4) } else { n };
                    out.push_str(&format!("\x1b[{n}{code}"));
                }
                9 => {
                    let top = 1 + rng.below(u64::from(ROWS) - 1);
                    let bottom = top + 1 + rng.below(u64::from(ROWS) - top);
                    out.push_str(rng.pick(&["\x1b[r", "", ""]));
                    out.push_str(&format!("\x1b[{top};{bottom}r"));
                }
                10 => out.push_str(rng.pick(&["\x1bM", "\x1bD", "\x1bE", "\x1b[?1049h", "\x1b[?1049l", "\x1b7", "\x1b8"])),
                11 => {
                    let mode = rng.pick(&[
                        "?1", "?6", "?7", "?25", "?1000", "?1002", "?1003", "?1004", "?1006",
                        "?1007", "?2004", "4", "20",
                    ]);
                    let set = rng.pick(&["h", "l"]);
                    out.push_str(&format!("\x1b[{mode}{set}"));
                }
                12 => out.push_str(rng.pick(&["\x1b(0", "\x1b(B", "\x1b)0", "\x0e", "\x0f", "\x1b=", "\x1b>"])),
                13 => out.push_str(rng.pick(&[
                    "\x1b]8;;https://a.example\x1b\\",
                    "\x1b]8;id=x;https://b.example\x1b\\",
                    "\x1b]8;;\x1b\\",
                ])),
                14 => out.push_str(rng.pick(&["\x1b[2 q", "\x1b[5 q", "\x1b[0 q", "\x1b[>1u", "\x1b[>3u", "\x1b[<u"])),
                _ => out.push_str(rng.pick(&["\x1b]4;3;rgb:12/34/56\x1b\\", "\x1b]11;rgb:01/02/03\x1b\\"])),
            }
        }
        out.into_bytes()
    }

    /// `text` with the ids the screen model numbers for links given none
    /// (`3_alacritty`) as one: each terminal counts its own; and an extra
    /// holding nothing as none, which a cell keeps once it had one.
    fn numbered_ids_as_one(text: String) -> String {
        let text = text.replace(
            "Some(CellExtra { zerowidth: [], underline_color: None, hyperlink: None })",
            "None",
        );
        let mut out = String::with_capacity(text.len());
        let mut rest = text.as_str();
        while let Some(at) = rest.find("_alacritty") {
            let digits = rest[..at].bytes().rev().take_while(u8::is_ascii_digit).count();
            out.push_str(&rest[..at - digits]);
            out.push_str("n_alacritty");
            rest = &rest[at + "_alacritty".len()..];
        }
        out.push_str(rest);
        out
    }

    fn session() -> Session {
        let options = SessionOptions {
            scrollback: SCROLLBACK,
            ..SessionOptions::default()
        };
        Session::replay(&options, GridSize::new(COLUMNS, ROWS), || {})
    }

    /// Where `a` and `b` differ, if they do: every cell with what joins it,
    /// the cursor, the pen, the modes and the rest a redraw carries.
    fn difference<T>(a: &Term<T>, b: &Term<T>) -> Option<String> {
        fn lines(a: &Grid<Cell>, b: &Grid<Cell>, which: &str) -> Option<String> {
            if a.history_size() != b.history_size() {
                return Some(format!("{which}: {} lines of scrollback, not {}", b.history_size(), a.history_size()));
            }
            for line in -(a.history_size() as i32)..a.screen_lines() as i32 {
                let (row_a, row_b) = (&a[Line(line)], &b[Line(line)]);
                for column in 0..a.columns() {
                    let (x, y) = (&row_a[Column(column)], &row_b[Column(column)]);
                    let c = |cell: &Cell| {
                        if cell.flags.contains(Flags::WIDE_CHAR_SPACER) && cell.c == '\t' { ' ' } else { cell.c }
                    };
                    let flags = |cell: &Cell| cell.flags;
                    let extra = (row_a.extra(Column(column)), row_b.extra(Column(column)));
                    let extra = (
                        numbered_ids_as_one(format!("{:?}", extra.0)),
                        numbered_ids_as_one(format!("{:?}", extra.1)),
                    );
                    if (c(x), x.fg, x.bg, flags(x)) != (c(y), y.fg, y.bg, flags(y)) || extra.0 != extra.1 {
                        let shape = |row: &alacritty_terminal::grid::Row<Cell>| {
                            (0..a.columns())
                                .map(|column| {
                                    let cell = &row[Column(column)];
                                    if cell.flags.contains(Flags::WIDE_CHAR) {
                                        format!("[{}]", cell.c)
                                    } else if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                                        "~".into()
                                    } else if cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
                                        "<".into()
                                    } else {
                                        cell.c.to_string()
                                    }
                                })
                                .collect::<String>()
                        };
                        return Some(format!(
                            "{which} line {line} column {column}: {:?} {:?} {:?} {:?} {:?}, not {:?} {:?} {:?} {:?} {:?}\n  redrawn  |{}|\n  original |{}|",
                            y.c, y.fg, y.bg, y.flags, extra.1, x.c, x.fg, x.bg, x.flags, extra.0,
                            shape(row_b), shape(row_a)
                        ));
                    }
                }
            }
            None
        }
        let alt = a.mode().contains(TermMode::ALT_SCREEN);
        let checks = [
            ("mode", format!("{:?}", a.mode()), format!("{:?}", b.mode())),
            ("scroll region", format!("{:?}", a.scroll_region()), format!("{:?}", b.scroll_region())),
            ("cursor", format!("{:?}", a.grid().cursor.point), format!("{:?}", b.grid().cursor.point)),
            ("wrap", format!("{}", a.grid().cursor.input_needs_wrap), format!("{}", b.grid().cursor.input_needs_wrap)),
            ("pen", format!("{:?} {:?} {:?}", a.grid().cursor.template.fg, a.grid().cursor.template.bg, a.grid().cursor.template.flags), format!("{:?} {:?} {:?}", b.grid().cursor.template.fg, b.grid().cursor.template.bg, b.grid().cursor.template.flags)),
            ("pen's extra", numbered_ids_as_one(format!("{:?}", a.grid().cursor.template_extra)), numbered_ids_as_one(format!("{:?}", b.grid().cursor.template_extra))),
            ("charsets", format!("{:?} {:?}", a.grid().cursor.charsets, a.active_charset()), format!("{:?} {:?}", b.grid().cursor.charsets, b.active_charset())),
            ("cursor style", format!("{:?}", a.program_cursor_style()), format!("{:?}", b.program_cursor_style())),
            ("keyboard", format!("{:?}", a.keyboard_mode_stacks()), format!("{:?}", b.keyboard_mode_stacks())),
            ("colors", format!("{:?}", (0..alacritty_terminal::term::color::COUNT).map(|i| a.colors()[i]).collect::<Vec<_>>()), format!("{:?}", (0..alacritty_terminal::term::color::COUNT).map(|i| b.colors()[i]).collect::<Vec<_>>())),
        ];
        for (what, x, y) in checks {
            if x != y {
                return Some(format!("{what}: {y}, not {x}"));
            }
        }
        let saved = |x: &Cursor<Cell>, y: &Cursor<Cell>, which: &str| {
            let pen = |c: &Cursor<Cell>| {
                numbered_ids_as_one(format!(
                    "{:?} {:?} {:?} {:?} {:?} {:?}",
                    c.point, c.template.fg, c.template.bg, c.template.flags, c.charsets, c.template_extra
                ))
            };
            (pen(x) != pen(y)).then(|| format!("{which} saved cursor: {}, not {}", pen(y), pen(x)))
        };
        if let Some(difference) = saved(&a.grid().saved_cursor, &b.grid().saved_cursor, "shown") {
            return Some(difference);
        }
        if alt {
            if let Some(difference) =
                saved(&a.inactive_grid().saved_cursor, &b.inactive_grid().saved_cursor, "primary")
            {
                return Some(difference);
            }
            lines(a.inactive_grid(), b.inactive_grid(), "primary").or_else(|| lines(a.grid(), b.grid(), "alternate"))
        } else {
            lines(a.grid(), b.grid(), "primary")
        }
    }

    /// What `term` holds that a redraw doesn't carry (the module's list),
    /// if anything.
    fn uncarried<T>(term: &Term<T>) -> Option<&'static str> {
        let cursor = &term.grid().cursor;
        let region = term.scroll_region();
        if term.mode().contains(TermMode::ORIGIN)
            && (cursor.input_needs_wrap || !(region.start <= cursor.point.line && cursor.point.line < region.end))
        {
            return Some("the cursor outside the region in origin mode");
        }
        let grid = term.grid();
        if cursor.input_needs_wrap
            && grid[cursor.point.line][Column(grid.columns() - 1)].flags.contains(Flags::WRAPLINE)
        {
            return Some("the cursor waiting to wrap on a line that wrapped");
        }
        let grids = [Some(term.grid()), term.mode().contains(TermMode::ALT_SCREEN).then(|| term.inactive_grid())];
        for grid in grids.into_iter().flatten() {
            let columns = grid.columns();
            for line in -(grid.history_size() as i32)..grid.screen_lines() as i32 {
                let row = &grid[Line(line)];
                for column in 0..columns {
                    let flags = row[Column(column)].flags;
                    let end = column + 1 == columns;
                    if flags.contains(Flags::WRAPLINE) && (!end || line + 1 == grid.screen_lines() as i32) {
                        return Some("a wrap mark mid-line or on the last line");
                    }
                    if flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) && !end {
                        return Some("a wide character's wrap mark mid-line");
                    }
                    if end
                        && flags.contains(Flags::WRAPLINE)
                        && flags.contains(Flags::WIDE_CHAR)
                    {
                        return Some("half a wide character ending a wrapping line");
                    }
                }
            }
        }
        None
    }

    #[test]
    fn a_redraw_makes_the_same_terminal_and_output_after_it_reads_the_same() {
        let mut skipped = std::collections::BTreeMap::<&str, usize>::new();
        let mut checked = 0;
        for seed in 1..=400u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
            let pieces = 10 + rng.below(120) as usize;
            let before = output(&mut rng, pieces);
            let after: Vec<Vec<u8>> = (0..40).map(|_| output(&mut rng, 1)).collect();
            let original = session();
            original.feed(&before);
            let redrawn = session();
            redrawn.feed(&output(&mut rng, 30));
            if let Some(what) = uncarried(&original.term()) {
                *skipped.entry(what).or_default() += 1;
                continue;
            }
            checked += 1;
            let redraw = original.screen_then(|bytes| bytes);
            redrawn.feed(&redraw);
            let context = || {
                format!(
                    "seed {seed}, output {:?}\nredraw {:?}",
                    String::from_utf8_lossy(&before),
                    String::from_utf8_lossy(&redraw)
                )
            };
            if let Some(difference) = difference(&original.term(), &redrawn.term()) {
                panic!("redrawn: {difference}\n{}", context());
            }
            for (piece, bytes) in after.iter().enumerate() {
                original.feed(bytes);
                redrawn.feed(bytes);
                if let Some(difference) = difference(&original.term(), &redrawn.term()) {
                    panic!(
                        "after more output {:?} then {:?}: {difference}\n{}",
                        String::from_utf8_lossy(&after[..piece].concat()),
                        String::from_utf8_lossy(bytes),
                        context()
                    );
                }
            }
        }
        assert!(checked >= 300, "only {checked} of 400 checked; left out: {skipped:?}");
    }
}
