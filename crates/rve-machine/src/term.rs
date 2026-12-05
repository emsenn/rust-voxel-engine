//! The text screen of a machine.

use serde::{Deserialize, Serialize};

/// The sixteen colours, in ANSI order.
pub const COLORS: [&str; 16] = [
    "black",
    "red",
    "green",
    "yellow",
    "blue",
    "magenta",
    "cyan",
    "white",
    "gray",
    "bright-red",
    "bright-green",
    "bright-yellow",
    "bright-blue",
    "bright-magenta",
    "bright-cyan",
    "bright-white",
];

pub const DEFAULT_FG: u8 = 7;
pub const DEFAULT_BG: u8 = 0;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Cell {
    pub ch: char,
    pub fg: u8,
    pub bg: u8,
}

const BLANK: Cell = Cell { ch: ' ', fg: DEFAULT_FG, bg: DEFAULT_BG };

/// A grid of coloured characters with a cursor. Positions are zero-based,
/// column first.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Terminal {
    width: u16,
    height: u16,
    cells: Vec<Cell>,
    cursor: (u16, u16),
    pub cursor_visible: bool,
    pub fg: u8,
    pub bg: u8,
    /// Incremented by every visible change.
    revision: u64,
}

impl Terminal {
    pub fn new(width: u16, height: u16) -> Terminal {
        Terminal {
            width,
            height,
            cells: vec![BLANK; width as usize * height as usize],
            cursor: (0, 0),
            cursor_visible: false,
            fg: DEFAULT_FG,
            bg: DEFAULT_BG,
            revision: 0,
        }
    }

    pub fn size(&self) -> (u16, u16) {
        (self.width, self.height)
    }

    pub fn cursor(&self) -> (u16, u16) {
        self.cursor
    }

    pub fn cells(&self) -> &[Cell] {
        &self.cells
    }

    /// Changes whenever the screen does; compare to know when to redraw.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn touch(&mut self) {
        self.revision += 1;
    }

    /// Clears the screen to the current background and homes the cursor.
    pub fn clear(&mut self) {
        let blank = Cell { ch: ' ', fg: self.fg, bg: self.bg };
        self.cells.fill(blank);
        self.cursor = (0, 0);
        self.touch();
    }

    /// Back to the state of a machine just switched on.
    pub fn reset(&mut self) {
        self.fg = DEFAULT_FG;
        self.bg = DEFAULT_BG;
        self.cursor_visible = false;
        self.clear();
    }

    /// Clears from the cursor to the end of its row.
    pub fn clear_line(&mut self) {
        let (x, y) = self.cursor;
        let blank = Cell { ch: ' ', fg: self.fg, bg: self.bg };
        let row = y as usize * self.width as usize;
        self.cells[row + x as usize..row + self.width as usize].fill(blank);
        self.touch();
    }

    pub fn move_to(&mut self, x: i64, y: i64) {
        self.cursor = (x.clamp(0, self.width as i64 - 1) as u16, y.clamp(0, self.height as i64 - 1) as u16);
        self.touch();
    }

    /// Moves the contents up by `rows`, blanking what is uncovered.
    pub fn scroll(&mut self, rows: u16) {
        let rows = rows.min(self.height) as usize;
        let width = self.width as usize;
        self.cells.drain(..rows * width);
        let blank = Cell { ch: ' ', fg: self.fg, bg: self.bg };
        self.cells.extend(std::iter::repeat_n(blank, rows * width));
        self.touch();
    }

    fn newline(&mut self) {
        self.cursor.0 = 0;
        if self.cursor.1 + 1 < self.height {
            self.cursor.1 += 1;
        } else {
            self.scroll(1);
        }
    }

    /// Writes text at the cursor, wrapping at the right edge and scrolling
    /// at the bottom. `\n` starts a new line, `\r` returns to column 0.
    pub fn write(&mut self, text: &str) {
        for ch in text.chars() {
            match ch {
                '\n' => self.newline(),
                '\r' => self.cursor.0 = 0,
                '\t' => {
                    let stop = (self.cursor.0 / 4 + 1) * 4;
                    while self.cursor.0 < stop.min(self.width) {
                        self.put(' ');
                    }
                }
                ch if ch.is_control() => {}
                ch => self.put(ch),
            }
        }
        self.touch();
    }

    fn put(&mut self, ch: char) {
        if self.cursor.0 >= self.width {
            self.newline();
        }
        let at = self.cursor.1 as usize * self.width as usize + self.cursor.0 as usize;
        self.cells[at] = Cell { ch, fg: self.fg, bg: self.bg };
        // The cursor may rest just past the last column; the next character
        // wraps. This lets a full row be written without scrolling.
        self.cursor.0 += 1;
    }

    /// The text of one row, without trailing spaces.
    pub fn row(&self, y: u16) -> String {
        let width = self.width as usize;
        let cells = &self.cells[y as usize * width..(y as usize + 1) * width];
        cells.iter().map(|cell| cell.ch).collect::<String>().trim_end().to_string()
    }

    /// The whole screen as text, one line per row, without trailing blank
    /// rows. For tests and logs.
    pub fn text(&self) -> String {
        let rows: Vec<String> = (0..self.height).map(|y| self.row(y)).collect();
        rows.join("\n").trim_end().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_and_scrolls() {
        let mut term = Terminal::new(5, 3);
        term.write("abcdefg\nxy\n12");
        assert_eq!(term.text(), "fg\nxy\n12");
        assert_eq!(term.cursor(), (2, 2));
        term.write("\n");
        assert_eq!(term.text(), "xy\n12");
    }

    #[test]
    fn a_full_row_does_not_scroll_until_more_is_written() {
        let mut term = Terminal::new(3, 2);
        term.move_to(0, 1);
        term.write("abc");
        assert_eq!(term.text(), "\nabc");
        term.write("d");
        assert_eq!(term.text(), "abc\nd");
    }

    #[test]
    fn clears_lines_and_keeps_colours() {
        let mut term = Terminal::new(4, 2);
        term.fg = 2;
        term.write("abcd");
        term.move_to(1, 0);
        term.clear_line();
        assert_eq!(term.row(0), "a");
        assert_eq!(term.cells()[0], Cell { ch: 'a', fg: 2, bg: 0 });
    }
}
