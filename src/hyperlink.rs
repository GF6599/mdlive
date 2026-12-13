use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
use unicode_width::UnicodeWidthStr;

const CLOSE: &str = "\x1b]8;;\x1b\\";

/// The text of a link on screen and the address it opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkArea {
    pub area: Rect,
    pub id: usize,
    pub url: String,
}

/// A file, share or app address behind link text that hides it would start a program or mount a
/// share on one click, so only these open.
const OPENABLE_SCHEMES: [&str; 3] = ["http", "https", "mailto"];

/// Whether a click may open the address: it is a web or mail address, and it holds no control
/// character that could end the escape sequence it travels in.
pub fn is_openable(url: &str) -> bool {
    url.split_once(':').is_some_and(|(scheme, _)| {
        OPENABLE_SCHEMES
            .iter()
            .any(|known| scheme.eq_ignore_ascii_case(known))
    }) && !url.chars().any(char::is_control)
}

/// The cells to write after a frame so the terminal links them: the cells of each link inside
/// OSC 8 codes, and the cells of a link that left the screen without them. ratatui skips control
/// characters in the text it lays out, so the codes ride in the symbols of these cells.
pub fn hyperlink_cells(
    buffer: &Buffer,
    now: &[LinkArea],
    before: &[LinkArea],
) -> Vec<(u16, u16, Cell)> {
    let mut cells = Vec::new();
    for old in before.iter().filter(|old| !now.contains(old)) {
        cells.extend(cells_in(buffer, old.area));
    }
    for link in now {
        let mut linked = cells_in(buffer, link.area);
        if let Some((_, _, first)) = linked.first_mut() {
            let symbol = format!("\x1b]8;id={};{}\x1b\\{}", link.id, link.url, first.symbol());
            first.set_symbol(&symbol);
        }
        if let Some((_, _, last)) = linked.last_mut() {
            let symbol = format!("{}{CLOSE}", last.symbol());
            last.set_symbol(&symbol);
        }
        cells.extend(linked);
    }
    cells
}

/// The cells of one row of `area`, without the cell a wide character covers beside itself.
fn cells_in(buffer: &Buffer, area: Rect) -> Vec<(u16, u16, Cell)> {
    let area = area.intersection(buffer.area);
    let mut cells = Vec::new();
    let mut x = area.x;
    while x < area.right() {
        let cell = buffer[(x, area.y)].clone();
        let width = u16::try_from(cell.symbol().width().max(1)).unwrap_or(1);
        cells.push((x, area.y, cell));
        x = x.saturating_add(width);
    }
    cells
}

/// `None` for a `%` that two hex digits do not follow, which no browser sends.
pub(crate) fn percent_decode(text: &str) -> Option<Vec<u8>> {
    let mut bytes = text.bytes();
    let mut decoded = Vec::with_capacity(text.len());
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = hex_digit(bytes.next()?)?;
            let low = hex_digit(bytes.next()?)?;
            decoded.push(high << 4 | low);
        } else {
            decoded.push(byte);
        }
    }
    Some(decoded)
}

fn hex_digit(byte: u8) -> Option<u8> {
    char::from(byte)
        .to_digit(16)
        .and_then(|digit| u8::try_from(digit).ok())
}
