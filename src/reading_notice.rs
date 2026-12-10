//! pmore replaces its range report ("目前顯示: 第 a~b 行") with a warning on
//! pages that show reader-dependent text (ESC*s, ESC*n) or cursor moves. The
//! page number and percent remain, but the line range exists only at the
//! station. This module recognizes those footers and infers the hidden range
//! from the confirmed page before and the one reading step the station
//! answered, following pmore's own paging. Rows the two pages share must
//! match; otherwise the range stays unknown rather than guessed.
use crate::{
    navigation::Context,
    screen::{Frame, Glyph, Style},
    text,
};

/// pmore's PMORE_MSG_WARN_FAKEUSERINFO and PMORE_MSG_WARN_MOVECMD.
const WARNINGS: [&str; 2] = [
    "▲此頁內容會依閱讀者不同,原文未必有您的資料",
    "▲此頁內容含移位碼,可能會顯示偽造的系統訊息",
];
/// Body rows above the footer of the 80x24 reader.
const BODY_ROWS: usize = 23;
/// pmore's MFNAV_PAGE (t_lines - 2), the divisor of its page number.
const NAV_PAGE: usize = 22;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Notice {
    pub page: usize,
    pub pages: Option<usize>,
    pub percent: u8,
}

/// A reader page whose footer carries a pmore warning instead of its range.
pub fn notice(frame: &Frame) -> Option<Notice> {
    if (frame.cols, frame.rows) != (80, 24) || !frame.control_complete || frame.cursor.1 != 23 {
        return None;
    }
    let rows = text::rows(frame)?;
    if rows.iter().any(|row| !row.mapped()) {
        return None;
    }
    let footer = &rows[23];
    if !footer.bar_text("瀏覽") {
        return None;
    }
    let text = compact(&footer.text);
    let rest = text.strip_prefix("瀏覽第")?;
    let (pages, rest) = rest.split_once("頁(")?;
    let (page, total) = match pages.split_once('/') {
        Some((page, total)) => (number(page)?, Some(number(total)?)),
        None => (number(pages)?, None),
    };
    if page == 0 || total.is_some_and(|total| page > total) {
        return None;
    }
    let (percent, rest) = rest.split_once("%)")?;
    let percent = u8::try_from(number(percent)?).ok().filter(|p| *p <= 100)?;
    let warning = WARNINGS
        .iter()
        .find(|warning| rest.starts_with(&compact(warning)))?;
    footer.bar_text(warning).then_some(Notice {
        page,
        pages: total,
        percent,
    })
}

/// One reading key the station answers with a predictable range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// A redraw (Ctrl+L) keeps the page.
    Redraw,
    /// pmore's Home, `0` and `g` go to line 1.
    Home,
    /// pmore's PageDown, Ctrl+F and space (before the end) start the next
    /// page at the previous page's last line.
    PageDown,
    /// pmore's `:` goto line, typed whole with Enter. It starts the page at
    /// that line unless the line lies past the last page start.
    Goto(usize),
}

pub fn step(bytes: &[u8]) -> Option<Step> {
    match bytes {
        b"\x0c" | b"\x0c\x0c" => Some(Step::Redraw),
        b"\x1b[H" | b"\x1b[1~" | b"\x1bOH" | b"0" | b"g" => Some(Step::Home),
        b"\x1b[6~" | b"\x06" | b" " => Some(Step::PageDown),
        // pmore reads at most seven characters for the line number.
        [b':', digits @ .., b'\r'] if (1..=7).contains(&digits.len()) => {
            std::str::from_utf8(digits)
                .ok()
                .filter(|digits| digits.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|digits| digits.parse().ok())
                .filter(|line| *line > 0)
                .map(Step::Goto)
        }
        _ => None,
    }
}

/// What the station showed before the notice page.
#[derive(Clone, Copy, Debug)]
pub enum Before<'a> {
    /// An article or document list: opening an article starts at line 1.
    List,
    /// A reader page with its confirmed or inferred range and percent.
    Reading(&'a Frame, (usize, usize, u8)),
}

/// The hidden range and percent of a notice page. `step` is the only reading
/// key sent after `before`; `None` means nothing was sent, so the page must
/// be the same one redrawn.
pub fn range(before: Before<'_>, step: Option<Step>, frame: &Frame) -> Option<(usize, usize, u8)> {
    let notice = notice(frame)?;
    let first = match (before, step) {
        (Before::List, _) | (_, Some(Step::Home)) => (notice.page == 1).then_some(1)?,
        (Before::Reading(previous, range), None | Some(Step::Redraw)) => {
            return ((0..BODY_ROWS).all(|row| same_row(previous, row, frame, row))
                && range.2 == notice.percent)
                .then_some(range);
        }
        (Before::Reading(previous, (first, last, percent)), Some(Step::PageDown)) => {
            if percent >= 100 || last <= first {
                return None;
            }
            // pmore moves dispedlines - 1 lines: the page starts at the
            // previous last line, or earlier when the move stops at the last
            // page start, which shows the end. Exactly one move must line the
            // shared rows up; repeated text that fits two moves stays unknown.
            let lines = last - first;
            let mut moves = (1..=lines)
                .filter(|moved| *moved == lines || notice.percent == 100)
                .filter(|moved| {
                    line_start(previous, *moved).is_some_and(|start| {
                        (start..BODY_ROWS).all(|row| same_row(previous, row, frame, row - start))
                    })
                });
            let moved = moves.next()?;
            if moves.next().is_some() {
                return None;
            }
            first + moved
        }
        (Before::Reading(..), Some(Step::Goto(line))) => {
            // mf_goto stops at the last page start, which always shows the
            // end; before the end the page starts at the line itself.
            if notice.percent >= 100 {
                return None;
            }
            line
        }
    };
    let lines = shown_lines(frame, notice.percent)?;
    let last = first + lines - 1;
    if notice.percent < 100
        && notice
            .pages
            .is_some_and(|pages| notice.page != ((first - 1 + lines / 2) / NAV_PAGE + 1).min(pages))
    {
        return None;
    }
    Some((first, last, notice.percent))
}

/// A notice page's inferred range, valid only for that frame of that session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub generation: u64,
    pub revision: u64,
    pub first_line: usize,
    pub last_line: usize,
    pub percent: u8,
}

/// `context` for `frame`, reading a notice page as the reader with its
/// inferred range. Any other frame keeps its own analysis.
pub fn context(
    context: Context,
    resolved: Option<Resolved>,
    generation: u64,
    frame: &Frame,
) -> Context {
    match (context, resolved) {
        (Context::Unknown { .. }, Some(range))
            if range.generation == generation && range.revision == frame.revision =>
        {
            Context::ArticleReading {
                first_line: range.first_line,
                last_line: range.last_line,
                percent: range.percent,
            }
        }
        (context, _) => context,
    }
}

enum Anchor {
    List,
    Reading(Frame, (usize, usize, u8)),
}
#[derive(Clone, Copy)]
enum Sent {
    Nothing,
    One(Step),
    Other,
}

/// The confirmed reading page and the keys sent after it. The connection
/// owns one trail; every command write and every settled frame pass here.
pub struct Trail {
    generation: u64,
    observed: Option<u64>,
    anchor: Option<Anchor>,
    /// The latest page this session confirmed at 100%, kept across lists so
    /// a later goto to the same end can be matched row for row.
    end: Option<(Frame, (usize, usize, u8))>,
    sent: Sent,
    resolved: Option<Resolved>,
}
impl Default for Trail {
    fn default() -> Self {
        Self {
            generation: 0,
            observed: None,
            anchor: None,
            end: None,
            sent: Sent::Nothing,
            resolved: None,
        }
    }
}
impl Trail {
    fn session(&mut self, generation: u64) {
        if generation != self.generation {
            *self = Self {
                generation,
                ..Self::default()
            };
        }
    }
    /// A goto that lands on the end is capped at the last page start, which
    /// is known only when the page repeats this session's confirmed end
    /// page row for row from the same line.
    fn goto_end(&self, line: usize, frame: &Frame) -> Option<(usize, usize, u8)> {
        let (end, known) = self.end.as_ref()?;
        range(Before::Reading(end, *known), Some(Step::Redraw), frame)
            .filter(|found| found.0 == line)
    }
    pub fn sent(&mut self, generation: u64, bytes: &[u8]) {
        self.session(generation);
        self.sent = match (self.sent, step(bytes)) {
            (Sent::Nothing, Some(step)) => Sent::One(step),
            _ => Sent::Other,
        };
    }
    /// Record a settled frame; returns the inferred range when the frame is
    /// a notice page that the trail can place.
    pub fn observe(&mut self, generation: u64, frame: &Frame) -> Option<Resolved> {
        self.session(generation);
        if self.observed == Some(frame.revision) {
            return self.resolved;
        }
        self.observed = Some(frame.revision);
        self.resolved = None;
        match &crate::navigation::analyze(frame) {
            Context::ArticleReading {
                first_line,
                last_line,
                percent,
            } => {
                let range = (*first_line, *last_line, *percent);
                // While a move is unanswered, the old range is the old page or
                // a partial redraw of the next one under the old footer.
                let waiting = !matches!(self.sent, Sent::Nothing | Sent::One(Step::Redraw))
                    && matches!(&self.anchor, Some(Anchor::Reading(_, known)) if *known == range);
                if !waiting {
                    if percent == &100 {
                        self.end = Some((frame.clone(), range));
                    }
                    self.anchor = Some(Anchor::Reading(frame.clone(), range));
                    self.sent = Sent::Nothing;
                }
            }
            Context::Unknown { .. } => {
                let moving = !matches!(self.sent, Sent::Nothing | Sent::One(Step::Redraw));
                if notice(frame).is_none()
                    || moving
                        && matches!(&self.anchor, Some(Anchor::Reading(previous, _))
                            if same_row(previous, BODY_ROWS, frame, BODY_ROWS))
                {
                    // Partial redraws, including rows drawn under the previous
                    // notice footer, keep the trail until the page settles.
                    return None;
                }
                let before = match &self.anchor {
                    Some(Anchor::List) => Some(Before::List),
                    Some(Anchor::Reading(frame, range)) => Some(Before::Reading(frame, *range)),
                    None => None,
                };
                let found = before.and_then(|before| match (before, self.sent) {
                    (Before::List, _) => range(before, None, frame),
                    (_, Sent::Nothing) => range(before, None, frame),
                    (_, Sent::One(Step::Goto(line))) => {
                        range(before, Some(Step::Goto(line)), frame)
                            .or_else(|| self.goto_end(line, frame))
                    }
                    (_, Sent::One(step)) => range(before, Some(step), frame),
                    (_, Sent::Other) => None,
                });
                self.sent = Sent::Nothing;
                if let Some(found) = found.filter(|found| found.2 == 100) {
                    self.end = Some((frame.clone(), found));
                }
                self.anchor = found.map(|range| Anchor::Reading(frame.clone(), range));
                self.resolved = found.map(|(first_line, last_line, percent)| Resolved {
                    generation,
                    revision: frame.revision,
                    first_line,
                    last_line,
                    percent,
                });
            }
            Context::ArticleList { .. } | Context::DocumentList { .. } => {
                self.anchor = Some(Anchor::List);
                self.sent = Sent::Nothing;
            }
            _ => {
                self.anchor = None;
                self.sent = Sent::Nothing;
            }
        }
        self.resolved
    }
}

/// pmore marks a wrapped row with a bright white backslash in the last
/// column. Rows wrapped by an exactly full line carry no mark and count as
/// lines, so a later page can only report fewer.
fn wrapped(frame: &Frame, row: usize) -> bool {
    let mark = Style {
        fg: 7,
        bg: 0,
        bright: true,
        inverse: false,
    };
    frame
        .glyphs
        .iter()
        .any(|g| g.row == row && g.col == 79 && g.width == 1 && g.text == "\\" && g.left == mark)
}
/// The row where the `index`th line of the page starts.
fn line_start(frame: &Frame, index: usize) -> Option<usize> {
    let mut line = 0;
    for row in 1..BODY_ROWS {
        if !wrapped(frame, row - 1) {
            line += 1;
            if line == index {
                return Some(row);
            }
        }
    }
    None
}
/// Lines (pmore's dispedlines) on the page. Before the end the page fills
/// the body; at the end it stops at its last written row.
fn shown_lines(frame: &Frame, percent: u8) -> Option<usize> {
    let rows = if percent < 100 {
        BODY_ROWS
    } else {
        frame
            .glyphs
            .iter()
            .filter(|g| g.row < BODY_ROWS && !blank(g))
            .map(|g| g.row + 1)
            .max()?
    };
    Some(rows - (1..rows).filter(|row| wrapped(frame, row - 1)).count())
}
fn blank(glyph: &Glyph) -> bool {
    glyph.text.chars().all(char::is_whitespace)
        && glyph.left.bg == 0
        && glyph.right.bg == 0
        && !glyph.left.inverse
        && !glyph.right.inverse
}
fn same_row(a: &Frame, a_row: usize, b: &Frame, b_row: usize) -> bool {
    let a = a.glyphs.iter().filter(|g| g.row == a_row);
    let b = b.glyphs.iter().filter(|g| g.row == b_row);
    a.map(|g| (g.col, g.width, &g.text, g.left, g.right, g.unmapped))
        .eq(b.map(|g| (g.col, g.width, &g.text, g.left, g.right, g.unmapped)))
}
fn compact(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}
fn number(text: &str) -> Option<usize> {
    (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

#[cfg(test)]
#[path = "reading_notice_tests.rs"]
mod tests;
