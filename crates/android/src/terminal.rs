//! A terminal: what programs wrote to it, as it looks, and what somebody types for them.
//!
//! The emulation is that of Alacritty. This turns it into something that a phone can draw, touch and copy from.

use alacritty_terminal::{
    event::{Event, EventListener, WindowSize},
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point, Side},
    selection::{Selection, SelectionType},
    term::{Config, Term, TermMode, cell::Flags, viewport_to_point},
    vte::ansi::{Color, CursorShape, NamedColor, Processor, Rgb},
};
use std::{
    io::{Read, Write},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    time::Instant,
};

/// The sixteen colours of a terminal.
const PALETTE: [u32; 16] = [
    0x1d2230, 0xe5626f, 0x7ad69a, 0xe6c56f, 0x6ea8f2, 0xc38df0, 0x5ed3d1, 0xc9d3e2, 0x56617a, 0xff8a94, 0x9df0b7,
    0xffe08f, 0x94c2ff, 0xdcb1ff, 0x8beeea, 0xffffff,
];
pub const PAPER: u32 = 0x0b0e14;
const INK: u32 = 0xc9d3e2;
const CURSOR: u32 = 0x68e6c0;
const CHOSEN: u32 = 0x2f4a6d;
/// How many earlier lines are kept.
const HISTORY: usize = 10_000;
/// Where a word ends. A colon does not end one, so that a link is chosen as a whole.
const ENDS: &str = ",│`|\"' ()[]{}<>\t";

/// A place in what is shown, from the corner at the top left.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Spot {
    pub row: usize,
    pub column: usize,
}

/// One character as it is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub at: Spot,
    pub sign: char,
    pub ink: u32,
    pub paper: u32,
    pub underline: bool,
    pub strike: bool,
    /// It takes the place of two.
    pub wide: bool,
}

/// What programs want to know about keys, fingers and pasted text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode(TermMode);

impl Mode {
    /// Arrow keys send what they send in full screen programs.
    pub fn has_own_arrows(self) -> bool {
        self.0.contains(TermMode::APP_CURSOR)
    }

    /// A program wants to hear of clicks.
    pub fn wants_clicks(self) -> bool {
        self.0.intersects(TermMode::MOUSE_MODE)
    }

    /// A program fills the screen, so there are no earlier lines.
    pub fn is_full_screen(self) -> bool {
        self.0.contains(TermMode::ALT_SCREEN)
    }
}

/// Which way something moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    Up,
    Down,
}

/// What came up while the output of programs was read.
#[derive(Default)]
struct Heard {
    title: String,
    copied: Option<String>,
}

struct Ears {
    heard: Arc<Mutex<Heard>>,
    input: mpsc::SyncSender<Vec<u8>>,
    size: Arc<Mutex<Size>>,
}

/// Rows and columns.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Size(usize, usize);

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.0
    }

    fn screen_lines(&self) -> usize {
        self.0
    }

    fn columns(&self) -> usize {
        self.1
    }
}

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|e| e.into_inner())
}

impl EventListener for Ears {
    fn send_event(&self, event: Event) {
        let answer = |text: String| drop(self.input.try_send(text.into_bytes()));
        match event {
            Event::PtyWrite(text) => answer(text),
            Event::Title(title) => lock(&self.heard).title = title.chars().take(80).collect(),
            Event::ResetTitle => lock(&self.heard).title.clear(),
            Event::ClipboardStore(_, text) => lock(&self.heard).copied = Some(text),
            Event::ColorRequest(index, format) => {
                let [_, r, g, b] = usual(index).to_be_bytes();
                answer(format(Rgb { r, g, b }));
            }
            Event::TextAreaSizeRequest(format) => {
                let Size(rows, columns) = *lock(&self.size);
                let (num_lines, num_cols) = (rows as u16, columns as u16);
                answer(format(WindowSize { num_lines, num_cols, cell_width: 10, cell_height: 20 }));
            }
            _ => {}
        }
    }
}

struct Screen {
    term: Term<Ears>,
    parser: Processor,
}

pub struct Terminal {
    screen: Mutex<Screen>,
    heard: Arc<Mutex<Heard>>,
    size: Arc<Mutex<Size>>,
    changes: AtomicU32,
    input: mpsc::SyncSender<Vec<u8>>,
}

/// The colour with this number, as long as no program changed it.
fn usual(index: usize) -> u32 {
    let index = match index {
        n if n == NamedColor::Foreground as usize || n == NamedColor::BrightForeground as usize => return INK,
        n if n == NamedColor::Background as usize => return PAPER,
        n if n == NamedColor::Cursor as usize => return CURSOR,
        n if n >= NamedColor::DimBlack as usize => {
            return faded(PALETTE[(n - NamedColor::DimBlack as usize).min(7)]);
        }
        n => n as u32,
    };
    match index {
        0..=15 => PALETTE[index as usize],
        16..=231 => {
            let level = |v: u32| if v == 0 { 0 } else { 55 + v * 40 };
            let index = index - 16;
            level(index / 36) << 16 | level(index / 6 % 6) << 8 | level(index % 6)
        }
        _ => (8 + (index.min(255) - 232) * 10) * 0x010101,
    }
}

fn faded(color: u32) -> u32 {
    // Two thirds of each part.
    let part = |shift: u32| ((color >> shift & 0xff) * 2 / 3) << shift;
    part(16) | part(8) | part(0)
}

impl Terminal {
    /// Gives a terminal, and where what is typed in it comes out.
    pub fn new(rows: u16, columns: u16) -> (Arc<Self>, mpsc::Receiver<Vec<u8>>) {
        let (input, typed) = mpsc::sync_channel(1024);
        let size = Size(rows.max(1).into(), columns.max(2).into());
        let (heard, shared) = (Arc::<Mutex<Heard>>::default(), Arc::new(Mutex::new(size)));
        let ears = Ears { heard: heard.clone(), input: input.clone(), size: shared.clone() };
        let config = Config { scrolling_history: HISTORY, semantic_escape_chars: ENDS.into(), ..Config::default() };
        let screen = Mutex::new(Screen { term: Term::new(config, &size, ears), parser: Processor::new() });
        (Arc::new(Self { screen, heard, size: shared, changes: AtomicU32::new(0), input }), typed)
    }

    /// A terminal between two files. `ended` is called when nothing more will come.
    pub fn connect(
        mut output: impl Read + Send + 'static,
        mut input: impl Write + Send + 'static,
        (rows, columns): (u16, u16),
        ended: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<Arc<Self>> {
        let (terminal, typed) = Self::new(rows, columns);
        let weak = Arc::downgrade(&terminal);
        std::thread::Builder::new().name("terminal output".into()).spawn(move || {
            let mut bytes = [0; 16 * 1024];
            // A terminal whose last program has ended gives an error, and that is no news.
            while let Ok(n @ 1..) = output.read(&mut bytes) {
                let Some(terminal) = weak.upgrade() else { break };
                terminal.feed(&bytes[..n]);
            }
            ended();
        })?;
        std::thread::Builder::new().name("terminal input".into()).spawn(move || {
            for bytes in typed {
                if input.write_all(&bytes).and_then(|()| input.flush()).is_err() {
                    break;
                }
            }
        })?;
        Ok(terminal)
    }

    /// Shows what programs wrote.
    pub fn feed(&self, bytes: &[u8]) {
        let Screen { term, parser } = &mut *lock(&self.screen);
        parser.advance(term, bytes);
        self.changed();
    }

    fn changed(&self) {
        self.changes.fetch_add(1, Ordering::Release);
    }

    /// Grows whenever something looks different.
    pub fn changes(&self) -> u32 {
        // A program can ask to be shown only once it is done with a picture. It may forget to say that it is.
        if let Ok(mut screen) = self.screen.try_lock() {
            let Screen { term, parser } = &mut *screen;
            if parser.sync_timeout().sync_timeout().is_some_and(|until| until < Instant::now()) {
                parser.stop_sync(term);
                self.changed();
            }
        }
        self.changes.load(Ordering::Acquire)
    }

    /// Rows and columns.
    pub fn size(&self) -> (usize, usize) {
        let Size(rows, columns) = *lock(&self.size);
        (rows, columns)
    }

    /// Changes how much fits. Lines that were broken because they were too long are broken anew.
    pub fn resize(&self, rows: u16, columns: u16) {
        let size = Size(rows.max(1).into(), columns.max(2).into());
        *lock(&self.size) = size;
        lock(&self.screen).term.resize(size);
        self.changed();
    }

    pub fn mode(&self) -> Mode {
        Mode(*lock(&self.screen).term.mode())
    }

    /// What the program in it calls itself.
    pub fn title(&self) -> String {
        lock(&self.heard).title.clone()
    }

    /// What a program wants to have on the clipboard, once.
    pub fn take_copied(&self) -> Option<String> {
        lock(&self.heard).copied.take()
    }

    /// Hands something to the program as if it was typed.
    pub fn send(&self, bytes: Vec<u8>) {
        let _ = self.input.try_send(bytes);
    }

    /// Hands over a text in one piece, so that a shell does not run every line of it at once.
    pub fn paste(&self, text: &str) {
        let marked = self.mode().0.contains(TermMode::BRACKETED_PASTE);
        // Nothing in the text may say that the text is over.
        let text: String = text.replace("\r\n", "\n").chars().filter(|c| *c != '\x1b' && *c != '\x03').collect();
        let bytes = if marked { format!("\x1b[200~{text}\x1b[201~") } else { text.replace('\n', "\r") };
        self.send(bytes.into_bytes());
    }

    /// Tells a program that wants to know where a finger was.
    pub fn click(&self, at: Spot) {
        self.button(0, at, true);
        self.button(0, at, false);
    }

    /// Turns the wheel, or presses the arrow keys for programs that know no wheel.
    pub fn wheel(&self, at: Spot, way: Way, steps: usize) {
        let mode = self.mode();
        for _ in 0..steps {
            if mode.wants_clicks() {
                self.button(if way == Way::Up { 64 } else { 65 }, at, true);
            } else {
                let lead = if mode.has_own_arrows() { "\x1bO" } else { "\x1b[" };
                self.send(format!("{lead}{}", if way == Way::Up { 'A' } else { 'B' }).into_bytes());
            }
        }
    }

    fn button(&self, button: u8, Spot { row, column }: Spot, down: bool) {
        let mode = self.mode().0;
        if mode.contains(TermMode::SGR_MOUSE) {
            let end = if down { 'M' } else { 'm' };
            self.send(format!("\x1b[<{button};{};{}{end}", column + 1, row + 1).into_bytes());
        } else if row < 223 && column < 223 {
            // The old way can only say that some button went up, and has no numbers for far away places.
            let button = if down { button } else { 3 };
            self.send(vec![0x1b, b'[', b'M', 32 + button, 33 + column as u8, 33 + row as u8]);
        }
    }

    /// Shows earlier lines for a positive number, and later ones for a negative number.
    pub fn scroll(&self, lines: i32) {
        lock(&self.screen).term.scroll_display(Scroll::Delta(lines));
        self.changed();
    }

    /// Shows the end again.
    pub fn follow(&self) {
        let mut screen = lock(&self.screen);
        if screen.term.grid().display_offset() != 0 {
            screen.term.scroll_display(Scroll::Bottom);
            self.changed();
        }
    }

    /// How many lines it was moved back.
    pub fn back(&self) -> usize {
        lock(&self.screen).term.grid().display_offset()
    }

    /// Where the next character goes, whether that can be seen or not.
    pub fn cursor(&self) -> Spot {
        let screen = lock(&self.screen);
        let at = screen.term.grid().cursor.point;
        Spot { row: at.line.0.max(0) as usize, column: at.column.0 }
    }

    fn select(&self, change: impl FnOnce(&mut Term<Ears>)) {
        change(&mut lock(&self.screen).term);
        self.changed();
    }

    /// Chooses the word at a place.
    pub fn choose(&self, Spot { row, column }: Spot) {
        self.select(|term| {
            let at = viewport_to_point(term.grid().display_offset(), Point::new(row, Column(column)));
            term.selection = Some(Selection::new(SelectionType::Semantic, at, Side::Left));
        });
    }

    /// Chooses everything from there to here.
    pub fn choose_to(&self, Spot { row, column }: Spot) {
        self.select(|term| {
            let at = viewport_to_point(term.grid().display_offset(), Point::new(row, Column(column)));
            if let Some(chosen) = &mut term.selection {
                chosen.update(at, Side::Right);
            }
        });
    }

    pub fn choose_all(&self) {
        self.select(|term| {
            let last = Point::new(term.bottommost_line(), term.last_column());
            let mut all = Selection::new(SelectionType::Lines, Point::new(term.topmost_line(), Column(0)), Side::Left);
            all.update(last, Side::Right);
            term.selection = Some(all);
        });
    }

    pub fn choose_nothing(&self) {
        self.select(|term| term.selection = None);
    }

    pub fn chosen(&self) -> Option<String> {
        let text = lock(&self.screen).term.selection_to_string()?;
        let text = text.trim_end_matches('\n');
        (!text.trim().is_empty()).then(|| text.to_owned())
    }

    /// Everything that is there, with the lines that have left the screen.
    pub fn text(&self) -> String {
        let screen = lock(&self.screen);
        let term = &screen.term;
        let last = Point::new(term.bottommost_line(), term.last_column());
        term.bounds_to_string(Point::new(term.topmost_line(), Column(0)), last).trim_end().to_owned()
    }

    /// Shows all characters to somebody who draws them, line by line. Gives the place of the cursor when it can be seen.
    pub fn draw(&self, mut each: impl FnMut(Cell)) -> Option<Spot> {
        let screen = lock(&self.screen);
        let content = screen.term.renderable_content();
        let back = content.display_offset as i32;
        let spot = |point: Point| {
            let row = usize::try_from(point.line.0 + back).ok()?;
            Some(Spot { row, column: point.column.0 })
        };
        let cursor = Some(content.cursor).filter(|c| c.shape != CursorShape::Hidden).and_then(|c| spot(c.point));
        let cursor = cursor.filter(|c| c.row < screen.term.screen_lines());
        let color = |color: Color, bold: bool| {
            let index = match color {
                Color::Spec(Rgb { r, g, b }) => return u32::from_be_bytes([0, r, g, b]),
                Color::Named(name) => name as usize,
                Color::Indexed(index) => index as usize,
            };
            // Bold text is written in the brighter one of two colours, as terminals always did.
            let index = if bold && index < 8 { index + 8 } else { index };
            content.colors[index].map_or_else(|| usual(index), |Rgb { r, g, b }| u32::from_be_bytes([0, r, g, b]))
        };
        for cell in content.display_iter {
            let Some(at) = spot(cell.point) else { continue };
            let flags = cell.flags;
            if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let (mut ink, mut paper) = (color(cell.fg, flags.contains(Flags::BOLD)), color(cell.bg, false));
            if flags.contains(Flags::DIM) {
                ink = faded(ink);
            }
            if flags.contains(Flags::INVERSE) {
                (ink, paper) = (paper, ink);
            }
            if content.selection.is_some_and(|chosen| chosen.contains(cell.point)) {
                paper = CHOSEN;
            }
            if cursor == Some(at) {
                (ink, paper) = (PAPER, CURSOR);
            }
            each(Cell {
                at,
                sign: if flags.contains(Flags::HIDDEN) { ' ' } else { cell.c },
                ink,
                paper,
                underline: flags.intersects(Flags::ALL_UNDERLINES),
                strike: flags.contains(Flags::STRIKEOUT),
                wide: flags.contains(Flags::WIDE_CHAR),
            });
        }
        cursor
    }

    /// The line of the cursor on the screen as text, for tests and for those who cannot see it.
    pub fn line(&self, row: usize) -> String {
        let screen = lock(&self.screen);
        let line = Line(row as i32 - screen.term.grid().display_offset() as i32);
        let end = Point::new(line, screen.term.last_column());
        screen.term.bounds_to_string(Point::new(line, Column(0)), end).trim_end().to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(typed: &mpsc::Receiver<Vec<u8>>) -> String {
        typed.try_iter().map(|bytes| String::from_utf8(bytes).unwrap()).collect()
    }

    #[test]
    fn programs_get_answers_to_their_questions() {
        let (terminal, typed) = Terminal::new(24, 80);
        terminal.feed(b"ab\x1b[6n");
        assert_eq!(said(&typed), "\x1b[1;3R", "where the cursor is");
        // Some shells wait for this one before they show anything.
        terminal.feed(b"\x1b[c");
        assert!(said(&typed).starts_with("\x1b[?"));
        terminal.feed(b"\x1b]11;?\x07");
        assert_eq!(said(&typed), "\x1b]11;rgb:0b0b/0e0e/1414\x07");
        terminal.feed(b"\x1b]0;vim notes\x07\x1b]52;c;aGVsbG8=\x07");
        assert_eq!((terminal.title().as_str(), terminal.take_copied().as_deref()), ("vim notes", Some("hello")));
        assert_eq!(terminal.take_copied(), None);
    }

    #[test]
    fn frames_are_lines_and_not_letters() {
        let (terminal, _typed) = Terminal::new(3, 10);
        terminal.feed(b"\x1b(0lqk\x1b(B\r\n=\x1b[5b");
        assert_eq!((terminal.line(0), terminal.line(1)), ("┌─┐".to_owned(), "======".to_owned()));
    }

    #[test]
    fn long_lines_are_broken_anew() {
        let (terminal, _typed) = Terminal::new(4, 10);
        terminal.feed(b"0123456789abcde\r\n$ ");
        assert_eq!((terminal.line(0), terminal.line(1)), ("0123456789".to_owned(), "abcde".to_owned()));
        terminal.resize(4, 20);
        assert_eq!((terminal.line(0), terminal.size()), ("0123456789abcde".to_owned(), (4, 20)));
    }

    #[test]
    fn text_can_be_chosen_and_pasted() {
        let (terminal, typed) = Terminal::new(4, 30);
        terminal.feed(b"see /etc/passwd now\r\nmore");
        terminal.choose(Spot { row: 0, column: 8 });
        assert_eq!(terminal.chosen().as_deref(), Some("/etc/passwd"));
        terminal.choose_to(Spot { row: 1, column: 1 });
        assert_eq!(terminal.chosen().as_deref(), Some("/etc/passwd now\nmore"));
        terminal.choose_all();
        assert_eq!(terminal.chosen().as_deref(), Some("see /etc/passwd now\nmore"));
        terminal.choose_nothing();
        assert_eq!(terminal.chosen(), None);
        terminal.paste("a\nb");
        assert_eq!(said(&typed), "a\rb");
        terminal.feed(b"\x1b[?2004h");
        terminal.paste("a\nb\x1b[201~c");
        assert_eq!(said(&typed), "\x1b[200~a\nb[201~c\x1b[201~");
    }

    #[test]
    fn fingers_reach_programs_that_ask_for_them() {
        let (terminal, typed) = Terminal::new(24, 80);
        assert!(!terminal.mode().wants_clicks());
        terminal.feed(b"\x1b[?1049h\x1b[?1h");
        terminal.wheel(Spot::default(), Way::Down, 2);
        assert_eq!(said(&typed), "\x1bOB\x1bOB");
        terminal.feed(b"\x1b[?1000h\x1b[?1006h");
        terminal.click(Spot { row: 4, column: 9 });
        terminal.wheel(Spot { row: 4, column: 9 }, Way::Up, 1);
        assert_eq!(said(&typed), "\x1b[<0;10;5M\x1b[<0;10;5m\x1b[<64;10;5M");
        terminal.feed(b"\x1b[?1006l");
        terminal.click(Spot { row: 0, column: 0 });
        assert_eq!(said(&typed), "\x1b[M !!\x1b[M#!!");
    }

    #[test]
    fn colours_and_widths_are_what_programs_meant() {
        let (terminal, _typed) = Terminal::new(2, 12);
        terminal.feed("\x1b[1;31mA\x1b[0;7mB\x1b[0;4;38;2;1;2;3m漢\x1b[0m".as_bytes());
        let mut cells = Vec::new();
        assert_eq!(terminal.draw(|cell| cells.push(cell)), Some(Spot { row: 0, column: 4 }));
        assert_eq!((cells[0].sign, cells[0].ink, cells[0].paper), ('A', PALETTE[9], PAPER));
        assert_eq!((cells[1].sign, cells[1].ink, cells[1].paper), ('B', PAPER, INK));
        assert_eq!((cells[2].sign, cells[2].ink, cells[2].wide, cells[2].underline), ('漢', 0x010203, true, true));
        assert_eq!((cells[3].at.column, cells[3].paper), (4, CURSOR), "the second half of a wide one is not drawn");
    }

    #[test]
    fn earlier_lines_can_be_read_again() {
        let (terminal, _typed) = Terminal::new(3, 20);
        let lines: String = (0..10).map(|n| format!("line {n}\r\n")).collect();
        terminal.feed(lines.as_bytes());
        terminal.scroll(4);
        assert_eq!((terminal.back(), terminal.line(0)), (4, "line 4".to_owned()));
        terminal.follow();
        assert_eq!((terminal.back(), terminal.line(0)), (0, "line 8".to_owned()));
        assert!(terminal.text().starts_with("line 0\nline 1"));
    }
}
