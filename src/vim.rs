//! Basic Vim keys for a text area: insert, normal and visual mode.

use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    style::{Color, Modifier, Style},
};
use ratatui_textarea::{CursorMove, TextArea};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Insert,
    Normal,
    Visual,
    VisualLine,
    VisualBlock,
}

/// What the yanked text is, which says how p puts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Yank {
    Chars,
    /// Whole lines, which go on lines of their own.
    Lines,
    /// A block's piece of each line, which go in the same column of the lines below each other.
    Block,
}

/// Text typed at the start of a block, or after its end, that goes on the block's other lines
/// too when insert mode ends.
struct BlockInsert {
    /// The line it is typed on, and the other lines.
    top: usize,
    bottom: usize,
    col: usize,
    /// The length of the line it is typed on before.
    len: usize,
    /// After the block, where lines that are too short get blanks.
    append: bool,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Insert => "INSERT",
            Self::Normal => "NORMAL",
            Self::Visual => "VISUAL",
            Self::VisualLine => "V-LINE",
            Self::VisualBlock => "V-BLOCK",
        }
    }
}

pub struct Vim {
    pub mode: Mode,
    /// The first of two keys, such as the d of dw or the g of gg.
    pending: Option<char>,
    /// The i or a of a text object, such as the i of diw. In visual mode, without an operator.
    scope: Option<char>,
    /// The line where a line-wise selection started.
    line_anchor: usize,
    /// The line and column where a block selection started.
    block_anchor: (usize, usize),
    /// The column of the block's other corner, which stays when the cursor is on a shorter line.
    block_col: usize,
    block_insert: Option<BlockInsert>,
    yanked: Yank,
}

impl Vim {
    /// Starts in insert mode, to type right away.
    pub fn new() -> Self {
        Self {
            mode: Mode::Insert,
            pending: None,
            scope: None,
            line_anchor: 0,
            block_anchor: (0, 0),
            block_col: 0,
            block_insert: None,
            yanked: Yank::Chars,
        }
    }

    /// Handle a key, and say whether it was. Insert mode leaves all keys but `esc` to the text
    /// area, and the other modes leave `enter`, `tab`, and `esc` with nothing to cancel, to the
    /// caller.
    pub fn key(&mut self, key: KeyEvent, ta: &mut TextArea) -> bool {
        if self.mode == Mode::Insert {
            if key.code != KeyCode::Esc {
                return false;
            }
            self.set(Mode::Normal, ta);
            if let Some(insert) = self.block_insert.take() {
                insert_in_block(&insert, ta);
            } else if ta.cursor().1 > 0 {
                ta.move_cursor(CursorMove::Back);
            }
            return true;
        }
        match key.code {
            KeyCode::Enter | KeyCode::Tab | KeyCode::BackTab => {
                self.leave(ta);
                return false;
            }
            KeyCode::Esc
                if self.mode == Mode::Normal && self.pending.is_none() && self.scope.is_none() =>
            {
                return false;
            }
            _ => {}
        }
        self.normal(key, ta);
        match self.mode {
            Mode::Insert => {}
            Mode::VisualLine => self.select_lines(ta),
            _ => clamp(ta),
        }
        true
    }

    /// Stop selecting and forget a half-typed command, as the text area loses the focus.
    pub fn leave(&mut self, ta: &mut TextArea) {
        self.pending = None;
        self.scope = None;
        if self.is_visual() {
            ta.cancel_selection();
            self.set(Mode::Normal, ta);
        }
    }

    fn set(&mut self, mode: Mode, ta: &mut TextArea) {
        self.mode = mode;
        let style = Style::default().add_modifier(Modifier::REVERSED);
        ta.set_cursor_style(match mode {
            Mode::Insert => style,
            Mode::Normal => style.fg(Color::Blue),
            Mode::Visual | Mode::VisualLine | Mode::VisualBlock => style.fg(Color::Yellow),
        });
    }

    fn is_visual(&self) -> bool {
        matches!(
            self.mode,
            Mode::Visual | Mode::VisualLine | Mode::VisualBlock
        )
    }

    /// The first and last line, and the first and last column, of the selected block.
    pub fn block(&self, ta: &TextArea) -> Option<(usize, usize, usize, usize)> {
        if self.mode != Mode::VisualBlock {
            return None;
        }
        let ((r1, c1), (r2, c2)) = (self.block_anchor, (ta.cursor().0, self.block_col));
        Some((r1.min(r2), r1.max(r2), c1.min(c2), c1.max(c2)))
    }

    /// The first and last line of a line-wise selection.
    fn line_range(&self, ta: &TextArea) -> (usize, usize) {
        let row = ta.cursor().0;
        (row.min(self.line_anchor), row.max(self.line_anchor))
    }

    /// Select the whole lines from the anchor to the cursor's line.
    fn select_lines(&self, ta: &mut TextArea) {
        let (row, anchor) = (ta.cursor().0, self.line_anchor);
        ta.cancel_selection();
        if row >= anchor {
            jump(ta, anchor, 0);
            ta.start_selection();
            jump(ta, row, line_len(ta, row));
        } else {
            jump(ta, anchor, line_len(ta, anchor));
            ta.start_selection();
            jump(ta, row, 0);
        }
    }

    fn insert(&mut self, ta: &mut TextArea) {
        ta.cancel_selection();
        self.set(Mode::Insert, ta);
    }

    fn normal(&mut self, key: KeyEvent, ta: &mut TextArea) {
        let c = match key.code {
            KeyCode::Char(c) => c,
            KeyCode::Left => 'h',
            KeyCode::Right => 'l',
            KeyCode::Up => 'k',
            KeyCode::Down => 'j',
            KeyCode::Home => '0',
            KeyCode::End => '$',
            KeyCode::Esc => {
                self.leave(ta);
                return;
            }
            _ => return,
        };
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            self.pending = None;
            self.scope = None;
            match c {
                'r' => drop(ta.redo()),
                'v' if self.mode == Mode::VisualBlock => self.set(Mode::Normal, ta),
                'v' => {
                    let (row, col) = (ta.cursor().0, ta.cursor().1);
                    self.block_anchor = match self.mode {
                        Mode::Visual => anchor(ta),
                        Mode::VisualLine => (self.line_anchor, col),
                        _ => (row, col),
                    };
                    self.block_col = col;
                    // The block is drawn by the caller, not as the text area's selection.
                    ta.cancel_selection();
                    self.set(Mode::VisualBlock, ta);
                }
                _ => {}
            }
            return;
        }
        if let Some(scope) = self.scope.take() {
            let op = self.pending.take();
            return self.object(op, scope, c, ta);
        }
        if let Some(first) = self.pending.take() {
            return self.second(first, c, ta);
        }
        if self.mode == Mode::VisualBlock {
            return self.visual_block(c, ta);
        }
        if self.is_visual() {
            return self.visual(c, ta);
        }
        let (row, col) = (ta.cursor().0, ta.cursor().1);
        let len = line_len(ta, row);
        match c {
            'i' => self.insert(ta),
            'a' => {
                if len > 0 {
                    ta.move_cursor(CursorMove::Forward);
                }
                self.insert(ta);
            }
            'I' => {
                first_non_blank(ta);
                self.insert(ta);
            }
            'A' => {
                ta.move_cursor(CursorMove::End);
                self.insert(ta);
            }
            'o' => {
                ta.move_cursor(CursorMove::End);
                ta.insert_newline();
                self.insert(ta);
            }
            'O' => {
                ta.move_cursor(CursorMove::Head);
                ta.insert_newline();
                ta.move_cursor(CursorMove::Up);
                self.insert(ta);
            }
            'x' if col < len => {
                ta.start_selection();
                ta.move_cursor(CursorMove::Forward);
                self.cut(ta);
            }
            'X' if col > 0 => {
                ta.start_selection();
                ta.move_cursor(CursorMove::Back);
                self.cut(ta);
            }
            'D' | 'C' => {
                ta.start_selection();
                ta.move_cursor(CursorMove::End);
                self.cut(ta);
                if c == 'C' {
                    self.insert(ta);
                }
            }
            's' => {
                if col < len {
                    ta.start_selection();
                    ta.move_cursor(CursorMove::Forward);
                    self.cut(ta);
                }
                self.insert(ta);
            }
            'S' => self.second('c', 'c', ta),
            'J' if row + 1 < ta.lines().len() => {
                ta.move_cursor(CursorMove::End);
                ta.start_selection();
                jump(ta, row + 1, 0);
                ta.cut();
                ta.insert_char(' ');
                ta.move_cursor(CursorMove::Back);
            }
            'p' => self.put(true, ta),
            'P' => self.put(false, ta),
            'u' => drop(ta.undo()),
            'v' => {
                ta.start_selection();
                self.set(Mode::Visual, ta);
            }
            'V' => {
                self.line_anchor = row;
                self.set(Mode::VisualLine, ta);
            }
            'd' | 'c' | 'y' | 'g' | 'r' => self.pending = Some(c),
            _ => drop(motion(c, ta)),
        }
    }

    /// The second key of a command.
    fn second(&mut self, first: char, c: char, ta: &mut TextArea) {
        let row = ta.cursor().0;
        if first == 'r'
            && let Some((top, bottom, left, right)) = self.block(ta)
        {
            for r in top..=bottom {
                let end = (right + 1).min(line_len(ta, r));
                if left < end {
                    jump(ta, r, left);
                    ta.start_selection();
                    jump(ta, r, end);
                    ta.cut();
                    ta.insert_str(c.to_string().repeat(end - left));
                }
            }
            jump(ta, top, left);
            return self.set(Mode::Normal, ta);
        }
        match (first, c) {
            ('g', 'g') => {
                ta.move_cursor(CursorMove::Top);
                first_non_blank(ta);
            }
            ('r', c) if ta.cursor().1 < line_len(ta, row) => {
                ta.start_selection();
                ta.move_cursor(CursorMove::Forward);
                ta.cut();
                ta.insert_char(c);
                ta.move_cursor(CursorMove::Back);
            }
            ('d', 'd') => self.delete_lines(row, row, ta),
            ('c', 'c') => self.change_lines(row, row, ta),
            ('y', 'y') => {
                let line = ta.lines()[row].clone();
                self.yank_lines(line, ta);
            }
            (op @ ('d' | 'c' | 'y'), scope @ ('i' | 'a')) => {
                self.pending = Some(op);
                self.scope = Some(scope);
            }
            (op @ ('d' | 'c' | 'y'), m) => {
                // cw changes to the end of the word, as in Vim.
                let m = if op == 'c' && m == 'w' { 'e' } else { m };
                let start = ta.cursor();
                ta.start_selection();
                if !motion(m, ta) {
                    ta.cancel_selection();
                    return;
                }
                if m == 'w' && ta.cursor().0 != start.0 {
                    // dw stops at the end of the line.
                    jump(ta, start.0, line_len(ta, start.0));
                }
                if m == 'e' {
                    ta.move_cursor(CursorMove::Forward);
                }
                if op == 'y' {
                    ta.copy();
                    self.yanked = Yank::Chars;
                    let start = start.min(ta.cursor());
                    jump(ta, start.0, start.1);
                } else {
                    self.cut(ta);
                }
                if op == 'c' {
                    self.insert(ta);
                }
            }
            _ => {}
        }
    }

    fn visual(&mut self, c: char, ta: &mut TextArea) {
        let lines = self.mode == Mode::VisualLine;
        let (row, col) = (ta.cursor().0, ta.cursor().1);
        match c {
            'v' | 'V' if (c == 'V') == lines => {
                ta.cancel_selection();
                self.set(Mode::Normal, ta);
            }
            'v' => {
                let anchor = self.line_anchor;
                ta.cancel_selection();
                jump(ta, anchor, 0);
                ta.start_selection();
                jump(ta, row, col);
                self.set(Mode::Visual, ta);
            }
            'V' => {
                self.line_anchor = anchor(ta).0;
                self.set(Mode::VisualLine, ta);
            }
            'o' if lines => {
                jump(ta, self.line_anchor, 0);
                self.line_anchor = row;
            }
            'o' => {
                let other = anchor(ta);
                ta.cancel_selection();
                ta.start_selection();
                jump(ta, other.0, other.1);
            }
            // Whole lines, as the cursor may be on a wrapped part of one.
            'j' if lines => jump(ta, row + 1, 0),
            'k' if lines => jump(ta, row.saturating_sub(1), 0),
            'y' | 'd' | 'x' | 'c' | 's' | 'p' if lines => {
                let (top, bottom) = self.line_range(ta);
                ta.cancel_selection();
                match c {
                    'y' => {
                        self.yank_lines(ta.lines()[top..=bottom].join("\n"), ta);
                        jump(ta, top, 0);
                        first_non_blank(ta);
                    }
                    'c' | 's' => return self.change_lines(top, bottom, ta),
                    'p' => {
                        let (text, kind) = (ta.yank_text(), self.yanked);
                        let last = bottom + 1 == ta.lines().len();
                        self.delete_lines(top, bottom, ta);
                        ta.set_yank_text(text);
                        self.yanked = kind;
                        // The lines after are where they were, unless there were none.
                        if kind == Yank::Lines {
                            self.put(last && top > 0, ta);
                        } else {
                            ta.move_cursor(CursorMove::Head);
                            self.put(false, ta);
                        }
                    }
                    _ => self.delete_lines(top, bottom, ta),
                }
                self.set(Mode::Normal, ta);
            }
            'y' | 'd' | 'x' | 'c' | 's' | 'p' => {
                let Some((start, end)) = ta.selection_range() else {
                    return;
                };
                // Vim selects the character under the cursor too.
                ta.cancel_selection();
                jump(ta, start.0, start.1);
                ta.start_selection();
                jump(ta, end.0, end.1);
                ta.move_cursor(CursorMove::Forward);
                match c {
                    'y' => {
                        ta.copy();
                        self.yanked = Yank::Chars;
                        jump(ta, start.0, start.1);
                    }
                    'p' => {
                        // What was yanked stays, to put it again.
                        let text = ta.yank_text();
                        ta.cut();
                        ta.set_yank_text(text.clone());
                        match self.yanked {
                            Yank::Lines => drop(ta.insert_str(format!("\n{text}\n"))),
                            Yank::Block => self.put(false, ta),
                            Yank::Chars => {
                                if ta.paste() {
                                    ta.move_cursor(CursorMove::Back);
                                }
                            }
                        }
                    }
                    _ => self.cut(ta),
                }
                if matches!(c, 'c' | 's') {
                    self.insert(ta);
                } else {
                    self.set(Mode::Normal, ta);
                }
            }
            'g' => self.pending = Some('g'),
            'i' | 'a' => self.scope = Some(c),
            c => drop(motion(c, ta)),
        }
    }

    fn visual_block(&mut self, c: char, ta: &mut TextArea) {
        let (row, col) = (ta.cursor().0, self.block_col);
        let Some((top, bottom, left, right)) = self.block(ta) else {
            return;
        };
        match c {
            'v' => {
                jump(ta, self.block_anchor.0, self.block_anchor.1);
                ta.start_selection();
                jump(ta, row, col);
                self.set(Mode::Visual, ta);
            }
            'V' => {
                self.line_anchor = self.block_anchor.0;
                self.set(Mode::VisualLine, ta);
            }
            'o' => {
                jump(ta, self.block_anchor.0, self.block_anchor.1);
                self.block_col = self.block_anchor.1;
                self.block_anchor = (row, col);
            }
            'O' => {
                jump(ta, row, self.block_anchor.1);
                self.block_col = self.block_anchor.1;
                self.block_anchor.1 = col;
            }
            // Whole lines, as the cursor may be on a wrapped part of one.
            'j' => jump(ta, row + 1, col),
            'k' => jump(ta, row.saturating_sub(1), col),
            'y' => {
                let pieces = block_pieces(ta, top, bottom, left, right);
                ta.set_yank_text(pieces.join("\n"));
                self.yanked = Yank::Block;
                jump(ta, top, left);
                self.set(Mode::Normal, ta);
            }
            'd' | 'x' | 'c' | 's' => {
                let pieces = block_pieces(ta, top, bottom, left, right);
                for r in top..=bottom {
                    let end = (right + 1).min(line_len(ta, r));
                    if left < end {
                        jump(ta, r, left);
                        ta.start_selection();
                        jump(ta, r, end);
                        ta.cut();
                    }
                }
                ta.set_yank_text(pieces.join("\n"));
                self.yanked = Yank::Block;
                if matches!(c, 'c' | 's') {
                    self.block_insert(top, bottom, left, false, ta);
                } else {
                    jump(ta, top, left);
                    self.set(Mode::Normal, ta);
                }
            }
            'I' => self.block_insert(top, bottom, left, false, ta),
            'A' => self.block_insert(top, bottom, right + 1, true, ta),
            'r' => self.pending = Some('r'),
            'g' => self.pending = Some('g'),
            c => {
                if motion(c, ta) {
                    self.block_col = ta.cursor().1;
                }
            }
        }
    }

    /// Type at this column of the block's first line, for all its lines.
    fn block_insert(
        &mut self,
        top: usize,
        bottom: usize,
        col: usize,
        append: bool,
        ta: &mut TextArea,
    ) {
        if append {
            pad(ta, top, col);
        }
        jump(ta, top, col);
        self.block_insert = Some(BlockInsert {
            top,
            bottom,
            col: ta.cursor().1,
            len: line_len(ta, top),
            append,
        });
        self.insert(ta);
    }

    /// Delete whole lines, and yank them.
    fn delete_lines(&mut self, top: usize, bottom: usize, ta: &mut TextArea) {
        let text = ta.lines()[top..=bottom].join("\n");
        let last = ta.lines().len() - 1;
        if bottom < last {
            jump(ta, top, 0);
            ta.start_selection();
            jump(ta, bottom + 1, 0);
        } else if top > 0 {
            jump(ta, top - 1, line_len(ta, top - 1));
            ta.start_selection();
            jump(ta, bottom, line_len(ta, bottom));
        } else {
            jump(ta, 0, 0);
            ta.start_selection();
            jump(ta, bottom, line_len(ta, bottom));
        }
        ta.cut();
        first_non_blank(ta);
        self.yank_lines(text, ta);
    }

    /// Replace whole lines with an empty one to type on, and yank them.
    fn change_lines(&mut self, top: usize, bottom: usize, ta: &mut TextArea) {
        let text = ta.lines()[top..=bottom].join("\n");
        jump(ta, top, 0);
        ta.start_selection();
        jump(ta, bottom, line_len(ta, bottom));
        ta.cut();
        self.yank_lines(text, ta);
        self.insert(ta);
    }

    /// Apply an operator to a text object, such as diw, or select it in visual mode.
    fn object(&mut self, op: Option<char>, scope: char, c: char, ta: &mut TextArea) {
        let Some((start, end)) = text_object(ta, scope == 'a', c, op == Some('c')) else {
            return;
        };
        let (from, to) = (position(ta, start), position(ta, end));
        match op {
            None => {
                // The cursor is on the last character of a selection.
                ta.cancel_selection();
                jump(ta, from.0, from.1);
                ta.start_selection();
                let last = position(ta, end.saturating_sub(1).max(start));
                jump(ta, last.0, last.1);
                self.set(Mode::Visual, ta);
            }
            Some(op) => {
                jump(ta, from.0, from.1);
                if start < end {
                    ta.start_selection();
                    jump(ta, to.0, to.1);
                    if op == 'y' {
                        ta.copy();
                        self.yanked = Yank::Chars;
                        jump(ta, from.0, from.1);
                    } else {
                        self.cut(ta);
                    }
                }
                if op == 'c' {
                    self.insert(ta);
                }
            }
        }
    }

    fn cut(&mut self, ta: &mut TextArea) {
        ta.cut();
        self.yanked = Yank::Chars;
    }

    fn yank_lines(&mut self, line: String, ta: &mut TextArea) {
        ta.set_yank_text(line);
        self.yanked = Yank::Lines;
    }

    /// Put the yanked text after the cursor, or before it.
    fn put(&mut self, after: bool, ta: &mut TextArea) {
        if self.yanked == Yank::Block {
            let (row, col) = (ta.cursor().0, ta.cursor().1);
            let col = if after && line_len(ta, row) > 0 {
                col + 1
            } else {
                col
            };
            for (i, piece) in ta.yank_text().split('\n').enumerate() {
                if row + i == ta.lines().len() {
                    ta.move_cursor(CursorMove::Bottom);
                    ta.move_cursor(CursorMove::End);
                    ta.insert_newline();
                }
                pad(ta, row + i, col);
                jump(ta, row + i, col);
                ta.insert_str(piece);
            }
            jump(ta, row, col);
            return;
        }
        if self.yanked == Yank::Lines {
            let text = ta.yank_text();
            if after {
                ta.move_cursor(CursorMove::End);
                ta.insert_newline();
                ta.insert_str(&text);
            } else {
                ta.move_cursor(CursorMove::Head);
                ta.insert_str(format!("{text}\n"));
                ta.move_cursor(CursorMove::Up);
            }
            first_non_blank(ta);
            return;
        }
        if after && line_len(ta, ta.cursor().0) > 0 {
            ta.move_cursor(CursorMove::Forward);
        }
        if ta.paste() {
            ta.move_cursor(CursorMove::Back);
        }
    }
}

/// Move the cursor as a motion key says, or say that it isn't one.
fn motion(c: char, ta: &mut TextArea) -> bool {
    let (row, col) = (ta.cursor().0, ta.cursor().1);
    let m = match c {
        'h' if col == 0 => return true,
        'h' => CursorMove::Back,
        'l' if col >= line_len(ta, row) => return true,
        'l' => CursorMove::Forward,
        'j' => CursorMove::Down,
        'k' => CursorMove::Up,
        'w' => CursorMove::WordForward,
        'b' => CursorMove::WordBack,
        'e' => CursorMove::WordEnd,
        '0' => CursorMove::Head,
        '$' => CursorMove::End,
        'G' => CursorMove::Bottom,
        '^' => {
            first_non_blank(ta);
            return true;
        }
        _ => return false,
    };
    ta.move_cursor(m);
    true
}

/// What a block has of each of its lines.
fn block_pieces(
    ta: &TextArea,
    top: usize,
    bottom: usize,
    left: usize,
    right: usize,
) -> Vec<String> {
    let piece = |line: &String| line.chars().skip(left).take(right + 1 - left).collect();
    ta.lines()[top..=bottom].iter().map(piece).collect()
}

/// Put what was typed on a block's first line on its other lines too.
fn insert_in_block(insert: &BlockInsert, ta: &mut TextArea) {
    let BlockInsert {
        top,
        bottom,
        col,
        len,
        append,
    } = *insert;
    let typed = line_len(ta, top).saturating_sub(len);
    if ta.cursor().0 == top && typed > 0 && ta.lines().len() > bottom {
        let text: String = ta.lines()[top].chars().skip(col).take(typed).collect();
        for r in top + 1..=bottom {
            // Lines too short for the block go without, unless it is typed after the block.
            if append {
                pad(ta, r, col);
            } else if line_len(ta, r) < col {
                continue;
            }
            jump(ta, r, col);
            ta.insert_str(&text);
        }
    }
    jump(ta, top, col);
}

/// Add blanks to a line that is shorter than this.
fn pad(ta: &mut TextArea, row: usize, len: usize) {
    let short = len.saturating_sub(line_len(ta, row));
    if short > 0 {
        jump(ta, row, line_len(ta, row));
        ta.insert_str(" ".repeat(short));
    }
}

/// The end of a character-wise selection that the cursor isn't at.
fn anchor(ta: &TextArea) -> (usize, usize) {
    let cursor = (ta.cursor().0, ta.cursor().1);
    match ta.selection_range() {
        Some((start, end)) if start == cursor => end,
        Some((start, _)) => start,
        None => cursor,
    }
}

/// Where a text object starts and ends, as indexes into the text with its line breaks. `around`
/// is a rather than i. A change keeps the line breaks of a block on lines of its own.
fn text_object(ta: &TextArea, around: bool, c: char, change: bool) -> Option<(usize, usize)> {
    let (row, col) = (ta.cursor().0, ta.cursor().1);
    let line: Vec<char> = ta.lines()[row].chars().collect();
    let base = index(ta, (row, 0));
    let on_line = |(s, e): (usize, usize)| (base + s, base + e);
    match c {
        'w' | 'W' => word(&line, col, around, c == 'W').map(on_line),
        '"' | '\'' | '`' => quoted(&line, col, around, c).map(on_line),
        '(' | ')' | 'b' => block(ta, around, '(', ')', change),
        '[' | ']' => block(ta, around, '[', ']', change),
        '{' | '}' | 'B' => block(ta, around, '{', '}', change),
        '<' | '>' => block(ta, around, '<', '>', change),
        _ => None,
    }
}

/// A word, a run of punctuation or a run of blanks, and with a the blanks after it, or else
/// before it. A WORD is anything between blanks.
fn word(line: &[char], col: usize, around: bool, big: bool) -> Option<(usize, usize)> {
    if col >= line.len() {
        return None;
    }
    let class = |i: usize| {
        let c: char = line[i];
        if c.is_whitespace() {
            0
        } else if big || c.is_alphanumeric() || c == '_' {
            1
        } else {
            2
        }
    };
    let run = |mut s: usize, mut e: usize, k| {
        while s > 0 && class(s - 1) == k {
            s -= 1;
        }
        while e < line.len() && class(e) == k {
            e += 1;
        }
        (s, e)
    };
    let (mut s, mut e) = run(col, col + 1, class(col));
    if around {
        if class(col) == 0 {
            if e < line.len() {
                e = run(e, e + 1, class(e)).1;
            }
        } else if e < line.len() && class(e) == 0 {
            e = run(e, e + 1, 0).1;
        } else if s > 0 && class(s - 1) == 0 {
            s = run(s - 1, s, 0).0;
        }
    }
    Some((s, e))
}

/// The quotes around the cursor on its line, or else the next ones. With a, they and the blanks
/// after them, or else before them.
fn quoted(line: &[char], col: usize, around: bool, quote: char) -> Option<(usize, usize)> {
    let at: Vec<usize> = (0..line.len())
        .filter(|&i| line[i] == quote && (i == 0 || line[i - 1] != '\\'))
        .collect();
    let pairs = at.as_chunks::<2>().0.iter().map(|&[o, c]| (o, c));
    let (open, close) = pairs
        .clone()
        .find(|&(o, c)| o <= col && col <= c)
        .or_else(|| pairs.clone().find(|&(o, _)| o > col))?;
    if !around {
        return Some((open + 1, close));
    }
    let (mut s, mut e) = (open, close + 1);
    if e < line.len() && line[e].is_whitespace() {
        while e < line.len() && line[e].is_whitespace() {
            e += 1;
        }
    } else {
        while s > 0 && line[s - 1].is_whitespace() {
            s -= 1;
        }
    }
    Some((s, e))
}

/// The brackets around the cursor, over lines too. With i, what is between them: of a block on
/// lines of its own, its whole lines.
fn block(
    ta: &TextArea,
    around: bool,
    open: char,
    close: char,
    change: bool,
) -> Option<(usize, usize)> {
    let text: Vec<char> = ta.lines().join("\n").chars().collect();
    let at = index(ta, (ta.cursor().0, ta.cursor().1)).min(text.len().checked_sub(1)?);
    let mut depth = 0;
    let mut o = None;
    let from = if text[at] == close {
        at.checked_sub(1)?
    } else {
        at
    };
    for i in (0..=from).rev() {
        if text[i] == close {
            depth += 1;
        } else if text[i] == open {
            if depth == 0 {
                o = Some(i);
                break;
            }
            depth -= 1;
        }
    }
    let o = o?;
    depth = 0;
    let c = (o + 1..text.len()).find(|&i| {
        if text[i] == open {
            depth += 1;
        } else if text[i] == close {
            if depth == 0 {
                return true;
            }
            depth -= 1;
        }
        false
    })?;
    if around {
        return Some((o, c + 1));
    }
    let (mut s, mut e) = (o + 1, c);
    if text.get(s) == Some(&'\n')
        && let Some(nl) = (s..c).rev().find(|&i| text[i] == '\n')
        && text[nl + 1..c].iter().all(|c| c.is_whitespace())
    {
        s += 1;
        e = if change { nl } else { nl + 1 };
    }
    Some((s, e.max(s)))
}

/// Where a line and column are in the text with its line breaks.
fn index(ta: &TextArea, (row, col): (usize, usize)) -> usize {
    let before: usize = ta.lines()[..row]
        .iter()
        .map(|l| l.chars().count() + 1)
        .sum();
    before + col
}

/// The line and column of an index into the text with its line breaks.
fn position(ta: &TextArea, mut at: usize) -> (usize, usize) {
    for (row, line) in ta.lines().iter().enumerate() {
        let len = line.chars().count();
        if at <= len {
            return (row, at);
        }
        at -= len + 1;
    }
    let last = ta.lines().len() - 1;
    (last, line_len(ta, last))
}

/// Keep the cursor on a character, as normal mode has no place after the last one.
fn clamp(ta: &mut TextArea) {
    let (row, col) = (ta.cursor().0, ta.cursor().1);
    let len = line_len(ta, row);
    if len > 0 && col >= len {
        jump(ta, row, len - 1);
    }
}

fn first_non_blank(ta: &mut TextArea) {
    let row = ta.cursor().0;
    let col = ta.lines()[row]
        .chars()
        .take_while(|c| c.is_whitespace())
        .count();
    jump(ta, row, col);
}

fn line_len(ta: &TextArea, row: usize) -> usize {
    ta.lines()[row].chars().count()
}

fn jump(ta: &mut TextArea, row: usize, col: usize) {
    let fit = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
    ta.move_cursor(CursorMove::Jump(fit(row), fit(col)));
}
