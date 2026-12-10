//! Bounded, filtered reading history. Absolute article lines belong to Rust;
//! the renderer only lays out this projection and scrolls within it.
use super::presentation::Paint;
use crate::{
    connection::{Phase, View},
    mouse::input::Route,
    navigation::Context,
    screen::{Frame, Glyph, Style, hyperlinks::Hyperlink},
};
use serde::Serialize;
use std::{collections::BTreeMap, sync::Arc};
use tokio::time::{Duration, Instant};

const MAX_FETCH_STEPS: usize = 14;
const MAX_LINK_BYTES: usize = 512 * 1024;
pub const MAX_FULL_LINES: usize = 4096;
/// Maximum body rows materialized by a single native viewport tile.
pub const MAX_WINDOW_ROWS: usize = 256;
pub const MAX_FULL_BYTES: usize = 32 * 1024 * 1024;
const LOAD_RESPONSE_TIMEOUT: Duration = Duration::from_secs(6);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LoadState {
    Loading,
    Complete,
    Cancelled,
    Stopped,
    Changed,
    Limit,
}
#[derive(Default)]
struct Loader {
    state: Option<LoadState>,
    awaiting: Option<(u64, usize, usize, bool, Instant)>,
    steps: usize,
    at_head: bool,
}

#[derive(Clone, Serialize)]
pub struct Reading {
    pub id: u64,
    pub first_line: usize,
    pub last_line: usize,
    pub end: bool,
    pub load: Option<LoadState>,
    pub next_segment: bool,
    pub reply_count: usize,
    pub percent_cells: Option<std::ops::Range<usize>>,
    pub page_cells: Option<std::ops::Range<usize>>,
    pub range_cells: Option<ReadingRangeCells>,
    pub pages: Vec<ReadingPage>,
}
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct ReadingRangeCells {
    pub first: std::ops::Range<usize>,
    pub last: std::ops::Range<usize>,
}
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct ReadingPage {
    pub line: usize,
    pub number: usize,
    pub styles: Vec<Style>,
    /// The station showed this page at the confirmed article end, so its
    /// footer colours are the ones it uses for 100 percent.
    pub end: bool,
}
struct CachedPage {
    start: usize,
    count: usize,
    number: Option<usize>,
    styles: Vec<Style>,
}
#[derive(Clone)]
struct OriginalRow {
    glyphs: Vec<Glyph>,
    hyperlinks: Vec<Hyperlink>,
}
struct Row {
    original: Option<OriginalRow>,
    reply: Option<crate::filters::Push>,
    glyphs: Vec<Glyph>,
    hyperlinks: Vec<Hyperlink>,
}
#[derive(Clone, Copy)]
struct SegmentBoundary {
    range: (usize, usize),
    revision: u64,
    start: usize,
}
impl Row {
    fn raw_glyphs(&self) -> &[Glyph] {
        self.original.as_ref().map_or(&self.glyphs, |r| &r.glyphs)
    }
}
#[derive(Default)]
pub struct ArticleCache {
    serial: u64,
    scope: Option<(u64, u64)>,
    rows: BTreeMap<usize, Arc<Row>>,
    end: Option<usize>,
    // One uncommitted blank screen row may be the next page's overlap.
    trailing: Option<Row>,
    turning: bool,
    source_range: Option<(usize, usize)>,
    // PTT reports logical lines; wrapped rows need their own stable positions.
    pages: BTreeMap<(usize, usize), CachedPage>,
    fetch: Option<Fetch>,
    loader: Loader,
    refreshing: bool,
    next_segment: Option<SegmentBoundary>,
    segment_start: Option<usize>,
}

/// A bounded raster/selection projection. `rows` maps local body rows back to
/// the article; the last frame row is the single live source footer.
pub struct Window {
    pub rows: std::ops::Range<usize>,
    pub body_rows: usize,
    pub paint: Paint,
}

pub struct ArchiveSnapshot {
    rows: Vec<Arc<Row>>,
    source: Frame,
}
impl ArchiveSnapshot {
    pub fn title(&self) -> String {
        let Some(row) = self.rows.get(1) else {
            return String::new();
        };
        let glyphs = row.original.as_ref().map_or(&row.glyphs, |r| &r.glyphs);
        let text = glyphs.iter().map(|g| g.text.as_str()).collect::<String>();
        text.trim()
            .strip_prefix("標題")
            .unwrap_or_default()
            .trim()
            .chars()
            .take(128)
            .collect()
    }
    /// Only the Files blocking owner expands the pinned row references.
    pub fn frame(self) -> Frame {
        let footer = self
            .source
            .glyphs
            .iter()
            .filter(|g| g.row + 1 == self.source.rows)
            .cloned()
            .map(|mut g| {
                g.row = self.rows.len();
                g
            })
            .collect::<Vec<_>>();
        let mut frame = Frame {
            rows: self.rows.len() + 1,
            glyphs: Vec::new(),
            hyperlinks: Vec::new(),
            cursor_visible: false,
            ..self.source
        };
        frame.glyphs.clear();
        frame.hyperlinks.clear();
        for (row, data) in self.rows.iter().enumerate() {
            let (glyphs, links) = data
                .original
                .as_ref()
                .map_or((&data.glyphs, &data.hyperlinks), |r| {
                    (&r.glyphs, &r.hyperlinks)
                });
            frame.glyphs.extend(glyphs.iter().cloned().map(|mut g| {
                g.row = row;
                g
            }));
            frame.hyperlinks.extend(links.iter().cloned().map(|mut l| {
                for s in &mut l.spans {
                    s.row = row;
                }
                l
            }));
        }
        frame.glyphs.extend(footer);
        frame
    }
}
struct Fetch {
    target: usize,
    down: bool,
    previous: usize,
    revision: u64,
    steps: usize,
}
pub fn local_intent(intent: crate::navigation::Intent) -> bool {
    use crate::navigation::Intent::*;
    matches!(
        intent,
        Lines { .. } | PreviousPage | NextPage | First | Last | Forward
    )
}

/// Only unmodified arrows can cross an article edge.
pub fn article_arrow(key: &crate::vim::Key) -> Option<bool> {
    if key.ctrl || key.alt || key.shift {
        return None;
    }
    match key.key.as_str() {
        "ArrowDown" => Some(true),
        "ArrowUp" => Some(false),
        _ => None,
    }
}

pub fn terminal_arrow_boundary(
    key: &crate::vim::Key,
    context: &Context,
    enabled: bool,
) -> Option<Vec<u8>> {
    let down = article_arrow(key)?;
    let Context::ArticleReading {
        first_line,
        percent,
        ..
    } = context
    else {
        return None;
    };
    if !(if down {
        *percent == 100
    } else {
        *first_line == 1
    }) {
        return None;
    }
    if enabled && !key.repeat {
        crate::navigation::plan(context, crate::navigation::Intent::AdjacentArticle { down }).ok()
    } else {
        Some(Vec::new())
    }
}

pub fn reading_input(context: &Context, bytes: &[u8]) -> bool {
    matches!(context, Context::ArticleReading { .. }) && reading_intent(bytes).is_some()
}
pub fn reading_intent(bytes: &[u8]) -> Option<crate::navigation::Intent> {
    use crate::navigation::Intent;
    Some(match bytes {
        b"\x1b[5~" | b"\x02" => Intent::PreviousPage,
        b"\x1b[6~" | b"\x1b[C" | b" " | b"\x06" => Intent::NextPage,
        b"\x1b[B" => Intent::Lines {
            down: true,
            count: 1,
        },
        b"\x1b[A" => Intent::Lines {
            down: false,
            count: 1,
        },
        b"\x1b[H" => Intent::First,
        b"\x1b[F" => Intent::Last,
        _ if !bytes.is_empty() && bytes.len() <= 100 && bytes.iter().all(|b| *b == b'j') => {
            Intent::Lines {
                down: true,
                count: bytes.len(),
            }
        }
        _ if !bytes.is_empty() && bytes.len() <= 100 && bytes.iter().all(|b| *b == b'k') => {
            Intent::Lines {
                down: false,
                count: bytes.len(),
            }
        }
        _ => return None,
    })
}
impl ArticleCache {
    pub fn refresh_destination(&self) -> Option<crate::navigation_job::Destination> {
        if self.load_state() != Some(LoadState::Complete) || *self.rows.first_key_value()?.0 != 1 {
            return None;
        }
        let head: [String; 3] = std::array::from_fn(|i| {
            self.rows
                .get(&(i + 1))
                .map(|r| {
                    r.raw_glyphs()
                        .iter()
                        .map(|g| g.text.as_str())
                        .collect::<String>()
                        .trim_end()
                        .to_owned()
                })
                .unwrap_or_default()
        });
        let board = crate::article_navigation::header_board(&head[0]);
        Some(crate::navigation_job::Destination::Refresh { board, head })
    }
    pub fn begin_refresh(&mut self) {
        self.refreshing = true;
        self.turning = false;
        self.loader.state = Some(LoadState::Loading);
        self.loader.awaiting = None;
        self.loader.steps = 0;
        self.loader.at_head = true;
    }
    pub fn progress(&self) -> Option<(u64, usize, usize, Option<LoadState>)> {
        Some((
            self.serial,
            *self.rows.first_key_value()?.0,
            *self.rows.last_key_value()?.0,
            self.loader.state,
        ))
    }
    pub fn loading(&self) -> bool {
        self.loader.state == Some(LoadState::Loading)
    }
    pub fn load_state(&self) -> Option<LoadState> {
        self.loader.state
    }
    pub fn load_deadline(&self) -> Option<Instant> {
        self.loader.awaiting.map(|a| a.4)
    }
    pub fn stop_load(&mut self, state: LoadState) {
        if self.loading() {
            self.loader.state = Some(state);
            self.loader.awaiting = None;
        }
    }
    pub fn load_action(&mut self, id: u64, resume: bool) -> bool {
        if id != self.serial || !self.active() {
            return false;
        }
        if resume {
            if !matches!(
                self.loader.state,
                Some(LoadState::Cancelled | LoadState::Stopped)
            ) {
                return false;
            }
            self.loader.state = Some(LoadState::Loading);
            self.loader.steps = 0;
        } else {
            if !self.loading() {
                return false;
            }
            // A write may already have reached the station. Keep its response
            // fence so an immediate resume cannot enqueue a second PageDown.
            self.loader.state = Some(LoadState::Cancelled);
        }
        true
    }
    pub fn advance_segment(
        &mut self,
        id: u64,
        generation: u64,
        context: &Context,
        revision: u64,
    ) -> bool {
        let (
            Some(boundary),
            Context::ArticleReading {
                first_line,
                last_line,
                ..
            },
        ) = (self.next_segment, context)
        else {
            return false;
        };
        if self.serial != id
            || self.loader.state != Some(LoadState::Limit)
            || self.scope.is_none_or(|scope| scope.0 != generation)
            || boundary.range != (*first_line, *last_line)
            || boundary.revision != revision
        {
            return false;
        }
        self.clear();
        self.segment_start = Some(boundary.start);
        self.loader.at_head = true;
        true
    }
    pub fn expire_load(&mut self, now: Instant) -> bool {
        if self.load_deadline().is_some_and(|deadline| now >= deadline) {
            if self.loading() {
                self.stop_load(LoadState::Stopped);
            } else {
                // Cancellation remains cancelled, but its old timer must end.
                self.loader.awaiting = None;
            }
            return true;
        }
        false
    }
    pub fn next_full_page(
        &mut self,
        context: &Context,
        revision: u64,
        now: Instant,
    ) -> Option<crate::navigation::Intent> {
        use crate::navigation::Intent;
        if !self.loading() {
            return None;
        }
        let Context::ArticleReading {
            first_line,
            last_line,
            ..
        } = context
        else {
            return None;
        };
        if self.loader.awaiting.is_some() {
            return None;
        }
        self.rows.first_key_value()?;
        let down = self.loader.at_head;
        if self.loader.steps >= MAX_FULL_LINES * 2 + 2 {
            self.stop_load(LoadState::Limit);
            return None;
        }
        self.loader.steps += 1;
        self.loader.awaiting = Some((
            revision,
            *first_line,
            *last_line,
            down,
            now + LOAD_RESPONSE_TIMEOUT,
        ));
        Some(if down {
            Intent::NextPage
        } else {
            Intent::First
        })
    }
    fn reset_segment(&mut self) {
        let state = self.loader.state.map(|s| {
            if s == LoadState::Loading {
                LoadState::Changed
            } else {
                s
            }
        });
        self.clear();
        self.loader.state = state;
    }
    // Focus is applied after caching and must not discard unmasked history.
    pub fn focus_version(&mut self, version: u64) {
        if let Some((_, policy)) = &mut self.scope {
            *policy = version;
        }
    }
    pub fn active(&self) -> bool {
        !self.rows.is_empty()
    }
    pub fn begin_fetch(
        &mut self,
        intent: crate::navigation::Intent,
        context: &Context,
        revision: u64,
    ) {
        self.stop_load(LoadState::Cancelled);
        use crate::navigation::Intent;
        let Context::ArticleReading { first_line, .. } = context else {
            return;
        };
        let Some((&first, _)) = self.rows.first_key_value() else {
            return;
        };
        let Some((&last, _)) = self.rows.last_key_value() else {
            return;
        };
        self.fetch = match intent {
            Intent::NextPage if self.end != Some(last) => Some(Fetch {
                target: last.saturating_add(1),
                down: true,
                previous: *first_line,
                revision,
                steps: 1,
            }),
            Intent::PreviousPage if first > 1 => Some(Fetch {
                target: first - 1,
                down: false,
                previous: *first_line,
                revision,
                steps: 1,
            }),
            _ => None,
        };
    }
    pub fn cancel_fetch(&mut self) {
        self.fetch = None;
    }
    pub fn continue_fetch(
        &mut self,
        context: &Context,
        revision: u64,
    ) -> Option<crate::navigation::Intent> {
        if matches!(
            self.loader.state,
            Some(LoadState::Changed | LoadState::Limit)
        ) {
            self.fetch = None;
            return None;
        }
        let fetch = self.fetch.as_ref()?;
        if revision == fetch.revision {
            return None;
        }
        let Context::ArticleReading {
            first_line,
            percent,
            ..
        } = context
        else {
            self.fetch = None;
            return None;
        };
        if self.rows.contains_key(&fetch.target)
            || fetch.steps >= MAX_FETCH_STEPS
            || *first_line == fetch.previous
            || fetch.down && *percent == 100
            || !fetch.down && *first_line == 1
        {
            self.fetch = None;
            return None;
        }
        let fetch = self.fetch.as_mut()?;
        fetch.previous = *first_line;
        fetch.revision = revision;
        fetch.steps += 1;
        Some(if fetch.down {
            crate::navigation::Intent::NextPage
        } else {
            crate::navigation::Intent::PreviousPage
        })
    }
    pub fn clear(&mut self) {
        *self = Self {
            serial: self.serial,
            ..Self::default()
        };
    }
    pub fn input(&mut self, context: &Context, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if reading_input(context, bytes) {
            if self.loader.state == Some(LoadState::Limit)
                && reading_intent(bytes) == Some(crate::navigation::Intent::First)
            {
                self.next_segment = None;
                self.loader.state = Some(LoadState::Cancelled);
            }
            self.turning = true;
        } else {
            self.clear();
        }
    }
    pub fn observe(&mut self, view: &View) {
        if self
            .scope
            .is_some_and(|(generation, _)| generation != view.generation)
            || view.phase != Phase::Connected
            || !view.site.ptt_features()
            || view.mouse.route != Route::Local
            || !view.input_pending
                && !view.output_pending
                && view.frame.control_complete
                && match view.context() {
                    Context::ArticleReading { .. } => false,
                    Context::Unknown { .. } => !self.turning,
                    _ => true,
                }
        {
            self.clear();
        }
    }
    #[cfg(test)]
    pub fn capture(&mut self, paint: &Paint) {
        self.capture_source(paint, None);
    }
    pub fn capture_source(&mut self, paint: &Paint, original: Option<&Frame>) {
        // Most pages have no masking/highlighting differences. Do one bounded
        // comparison instead of allocating a second glyph vector for every row.
        let original = original.filter(|frame| {
            frame.glyphs != paint.frame.glyphs || frame.hyperlinks != paint.frame.hyperlinks
        });
        if self
            .scope
            .is_some_and(|scope| scope != (paint.generation, paint.presentation))
        {
            self.clear();
        }
        if !paint.ptt_features || !paint.connected || paint.mouse.route != Route::Local {
            return;
        }
        let source = paint.frame.clone();
        if !paint.input_pending
            && !paint.output_pending
            && source.control_complete
            && let Context::ArticleReading {
                first_line,
                last_line,
                percent,
            } = paint.navigation
            && first_line > 0
            && last_line >= first_line
            && last_line - first_line < source.rows.saturating_sub(1)
            && !(self.turning && self.source_range == Some((first_line, last_line)))
        {
            'page: {
                // A notice footer is red where the range report stands; the
                // local footer keeps the station's current colours instead.
                let page_styles = if crate::reading_notice::notice(&source).is_some() {
                    Vec::new()
                } else {
                    footer_styles(&source)
                };
                if self.loader.state == Some(LoadState::Changed)
                    || self.loader.state == Some(LoadState::Limit)
                        && self
                            .next_segment
                            .is_none_or(|boundary| boundary.range != (first_line, last_line))
                {
                    break 'page;
                }
                if first_line == 1 && self.loader.awaiting.is_some_and(|a| !a.3) {
                    self.rows.clear();
                    self.end = None;
                    self.source_range = None;
                    self.pages.clear();
                    self.loader.awaiting = None;
                }
                if first_line == 1 {
                    self.loader.at_head = true;
                }
                if first_line == 1
                    && (1..=3.min(last_line)).any(|line| {
                        self.rows.get(&line).is_some_and(|known| {
                            let incoming: Vec<_> = source
                                .glyphs
                                .iter()
                                .filter(|g| g.row == line - 1)
                                .cloned()
                                .map(|mut g| {
                                    g.row = 0;
                                    g
                                })
                                .collect();
                            !same_glyphs(&incoming, &known.glyphs)
                        })
                    })
                {
                    // A changed opening header cannot inherit another document's tail.
                    self.loader.state = Some(LoadState::Changed);
                    self.loader.awaiting = None;
                    break 'page;
                }
                if let Some((first, last)) = self.source_range
                    && !self.pages.contains_key(&(first_line, last_line))
                    && (last_line.saturating_add(1) < first || first_line > last.saturating_add(1))
                {
                    // An explicit Home/End or an unobserved range is a new segment;
                    // never fill a gap with guessed text.
                    if self.loading() {
                        self.stop_load(LoadState::Changed);
                        break 'page;
                    }
                    self.reset_segment();
                }
                if self.scope.is_none() {
                    self.serial = self.serial.saturating_add(1);
                }
                self.scope = Some((paint.generation, paint.presentation));
                let mut incoming = Vec::new();
                let body_rows = original
                    .unwrap_or(&source)
                    .glyphs
                    .iter()
                    .filter(|g| {
                        g.row + 1 < source.rows
                            && (g.text.chars().any(|c| !c.is_whitespace())
                                || g.left.bg != 0
                                || g.right.bg != 0
                                || g.left.inverse
                                || g.right.inverse)
                    })
                    .map(|g| g.row + 1)
                    .max()
                    .unwrap_or(0)
                    .max(last_line - first_line + 1);
                for row in 0..body_rows {
                    incoming.push((first_line + row, source_row(paint, row, original)));
                }
                let trailing = (percent < 100 && body_rows + 2 == source.rows)
                    .then(|| source_row(paint, body_rows, original));
                {
                    if let Some((sent, old_first, old_last, down, _)) = self.loader.awaiting
                        && source.revision != sent
                        && (first_line, last_line) != (old_first, old_last)
                    {
                        if down && last_line <= old_last || !down && first_line >= old_first {
                            self.loader.state = Some(LoadState::Changed);
                            self.loader.awaiting = None;
                            break 'page;
                        }
                        self.loader.awaiting = None;
                    }
                    if self.loader.state.is_none() {
                        self.loader.state = Some(LoadState::Loading);
                    }
                    let start = if let Some(page) = self.pages.get(&(first_line, last_line)) {
                        if page.count != body_rows {
                            self.loader.state = Some(LoadState::Changed);
                            self.loader.awaiting = None;
                            break 'page;
                        }
                        page.start
                    } else if let Some((previous_first, previous_last)) = self.source_range {
                        if first_line < previous_first {
                            let expected =
                                last_line.saturating_add(1).saturating_sub(previous_first);
                            let before = incoming.iter().map(|(_, row)| row).collect::<Vec<_>>();
                            let after = self.rows.values().map(Arc::as_ref).collect::<Vec<_>>();
                            let overlap = page_overlap(
                                &before,
                                &after,
                                expected,
                                last_line >= previous_first,
                                false,
                            );
                            let start = overlap.and_then(|n| {
                                self.rows.first_key_value()?.0.checked_sub(body_rows - n)
                            });
                            let Some(start) = start.filter(|n| *n > 0) else {
                                self.loader.state = Some(LoadState::Changed);
                                self.loader.awaiting = None;
                                self.fetch = None;
                                break 'page;
                            };
                            start
                        } else {
                            let expected =
                                previous_last.saturating_add(1).saturating_sub(first_line);
                            let before = self.rows.values().map(Arc::as_ref).collect::<Vec<_>>();
                            let after = incoming.iter().map(|(_, row)| row).collect::<Vec<_>>();
                            let matched = page_overlap(
                                &before,
                                &after,
                                expected,
                                first_line <= previous_last,
                                true,
                            );
                            let matched = matched.map(|n| (n, 0)).or_else(|| {
                                if first_line > previous_last {
                                    return None;
                                }
                                let mut before = before;
                                before.push(self.trailing.as_ref()?);
                                page_overlap(&before, &after, expected, true, true).map(|n| (n, 1))
                            });
                            let Some((overlap, extra)) = matched else {
                                self.loader.state = Some(LoadState::Changed);
                                self.loader.awaiting = None;
                                break 'page;
                            };
                            self.rows.last_key_value().map_or(1, |(n, _)| n + 1) + extra - overlap
                        }
                    } else {
                        self.segment_start.take().unwrap_or(first_line)
                    };
                    incoming = incoming
                        .into_iter()
                        .enumerate()
                        .map(|(i, (_, r))| (start + i, r))
                        .collect();
                    let size = self
                        .rows
                        .iter()
                        .filter(|(line, _)| !incoming.iter().any(|(n, _)| n == *line))
                        .map(|(_, r)| row_bytes(r))
                        .sum::<usize>()
                        + incoming.iter().map(|(_, r)| row_bytes(r)).sum::<usize>()
                        + self
                            .pages
                            .iter()
                            .filter(|(range, _)| **range != (first_line, last_line))
                            .map(|(_, page)| page.styles.capacity() * std::mem::size_of::<Style>())
                            .sum::<usize>()
                        + page_styles.capacity() * std::mem::size_of::<Style>()
                        + trailing.as_ref().map_or(0, row_bytes);
                    let count = self
                        .rows
                        .keys()
                        .filter(|line| !incoming.iter().any(|(n, _)| n == *line))
                        .count()
                        + incoming.len();
                    if count > MAX_FULL_LINES
                        || self.pages.len() >= MAX_FULL_LINES * 2 + 2
                        || size > MAX_FULL_BYTES
                        || self.link_bytes()
                            + incoming
                                .iter()
                                .flat_map(|(_, r)| &r.hyperlinks)
                                .filter_map(|l| l.target.as_ref())
                                .map(String::len)
                                .sum::<usize>()
                            > MAX_LINK_BYTES
                    {
                        self.next_segment = self
                            .rows
                            .last_key_value()
                            .filter(|(last, _)| start + body_rows - 1 > **last)
                            .map(|_| SegmentBoundary {
                                range: (first_line, last_line),
                                revision: source.revision,
                                start,
                            });
                        self.loader.state = Some(LoadState::Limit);
                        self.loader.awaiting = None;
                        break 'page;
                    }
                }
                // A forward redraw may reset inherited ink at its leading row.
                if self.refreshing
                    && incoming.iter().enumerate().any(|(i, (line, row))| {
                        self.rows.get(line).is_some_and(|known| {
                            !same_glyphs_with_leading_reset(
                                known.raw_glyphs(),
                                row.raw_glyphs(),
                                i == 0,
                            )
                        })
                    })
                {
                    self.loader.state = Some(LoadState::Changed);
                    self.loader.awaiting = None;
                    self.refreshing = false;
                    break 'page;
                }
                // Keep the already verified full-article style for that overlap;
                // the source frame remains the exact station screenshot.
                if let Some((line, row)) = incoming.first_mut()
                    && self
                        .source_range
                        .is_some_and(|(first, _)| first_line > first)
                    && let Some(known) = self.rows.get(line)
                    && same_glyphs_with_leading_reset(&known.glyphs, &row.glyphs, true)
                    && !same_glyphs(&known.glyphs, &row.glyphs)
                {
                    row.glyphs.clone_from(&known.glyphs);
                }
                if let Some((line, row)) = incoming.first_mut()
                    && let Some(known) = self.rows.get(line)
                    && same_glyphs_with_leading_reset(known.raw_glyphs(), row.raw_glyphs(), true)
                    && !same_glyphs(known.raw_glyphs(), row.raw_glyphs())
                {
                    row.original = Some(OriginalRow {
                        glyphs: known.raw_glyphs().to_vec(),
                        hyperlinks: known
                            .original
                            .as_ref()
                            .map_or(&known.hyperlinks, |r| &r.hyperlinks)
                            .clone(),
                    });
                }
                let page_start = incoming.first().map_or(first_line, |(n, _)| *n);
                let page_end = page_start + body_rows - 1;
                self.pages.insert(
                    (first_line, last_line),
                    CachedPage {
                        start: page_start,
                        count: body_rows,
                        number: footer_page(&source).map(|(_, number)| number),
                        styles: page_styles,
                    },
                );
                self.rows
                    .extend(incoming.into_iter().map(|(n, r)| (n, Arc::new(r))));
                self.trailing = trailing;
                if percent == 100 {
                    let end = page_end;
                    self.end = Some(end);
                    self.rows.retain(|line, _| *line <= end);
                    self.pages
                        .retain(|_, page| page.start + page.count - 1 <= end);
                } else if self.end.is_some_and(|end| page_end >= end) {
                    self.end = None;
                }
                self.turning = false;
                self.source_range = Some((first_line, last_line));
                if self.loading()
                    && self.loader.at_head
                    && self
                        .rows
                        .last_key_value()
                        .is_some_and(|(n, _)| self.end == Some(*n))
                {
                    self.loader.state = Some(LoadState::Complete);
                    self.refreshing = false;
                    self.loader.awaiting = None;
                }
            }
        }
    }
    #[cfg(test)]
    pub fn project(&mut self, paint: &mut Paint) {
        self.capture(paint);
        self.render(paint);
    }
    pub fn archive_snapshot(&self, source: &Frame) -> Option<ArchiveSnapshot> {
        if self.load_state() != Some(LoadState::Complete)
            || self.rows.first_key_value()?.0 != &1
            || self.end != Some(self.rows.len())
        {
            return None;
        }
        Some(ArchiveSnapshot {
            rows: self.rows.values().cloned().collect(),
            source: source.clone(),
        })
    }
    /// Materialize only a visible tile, retaining the same masking, per-half
    /// styles, replies and footer as the full projection. Callers retain the
    /// original source packet and use `rows.start` for article hit positions.
    /// Full article search/link indexes must not be inferred from this tile.
    pub fn window(&self, source: &Paint, rows: std::ops::Range<usize>) -> Option<Window> {
        if self.scope != Some((source.generation, source.presentation))
            || self.rows.is_empty()
            || source.article.is_some()
            || source.source_frame.is_some()
            || rows.is_empty()
            || rows.len() > MAX_WINDOW_ROWS
        {
            return None;
        }
        let body_rows = self.rows.len().max(source.frame.rows.saturating_sub(1));
        if rows.start >= body_rows {
            return None;
        }
        let rows = rows.start..rows.end.min(body_rows);
        let mut paint = source.clone();
        self.render_rows(&mut paint, rows.clone());
        Some(Window {
            rows,
            body_rows,
            paint,
        })
    }

    pub fn render(&self, paint: &mut Paint) {
        let body_rows = self.rows.len().max(paint.frame.rows.saturating_sub(1));
        self.render_rows(paint, 0..body_rows);
    }

    fn render_rows(&self, paint: &mut Paint, body: std::ops::Range<usize>) {
        if self.scope != Some((paint.generation, paint.presentation)) {
            return;
        }
        let source = paint.frame.clone();
        let (Some((&first, _)), Some((&last, _))) =
            (self.rows.first_key_value(), self.rows.last_key_value())
        else {
            return;
        };
        // The original 24-row snapshot remains the source of full-page PNGs.
        paint.source_frame = Some(source.clone());
        let mut frame = Frame {
            rows: body.len() + 1,
            cursor_visible: false,
            glyphs: Vec::new(),
            hyperlinks: Vec::new(),
            ..source
        };
        paint.replies.clear();
        for (position, data) in self
            .rows
            .values()
            .enumerate()
            .skip(body.start)
            .take(body.len())
        {
            let row = position - body.start;
            if let Some(mut reply) = data.reply.clone() {
                reply.row = row;
                paint.replies.push(reply);
            }
            frame
                .glyphs
                .extend(data.glyphs.iter().cloned().map(|mut g| {
                    g.row = row;
                    g
                }));
            frame
                .hyperlinks
                .extend(data.hyperlinks.iter().cloned().map(|mut link| {
                    for span in &mut link.spans {
                        span.row = row;
                    }
                    link
                }));
        }
        // A minimum-height article still needs every blank cell. Text consumers
        // reject holes in the grid, even when the renderer paints them black.
        for position in self.rows.len().max(body.start)..body.end {
            let row = position - body.start;
            frame.glyphs.extend((0..frame.cols).map(|col| Glyph {
                row,
                col,
                width: 1,
                text: " ".into(),
                left: Style::default(),
                right: Style::default(),
                unmapped: false,
            }));
        }
        // One live footer, rather than one duplicate footer per cached page.
        frame.glyphs.extend(
            paint
                .source_frame
                .as_ref()
                .into_iter()
                .flat_map(|f| &f.glyphs)
                .filter(|g| g.row + 1 == paint.source_frame.as_ref().map_or(0, |f| f.rows))
                .cloned()
                .map(|mut g| {
                    g.row = frame.rows - 1;
                    g
                }),
        );
        frame.hyperlinks.extend(
            paint
                .source_frame
                .as_ref()
                .into_iter()
                .flat_map(|f| &f.hyperlinks)
                .filter_map(|link| {
                    let spans: Vec<_> = link
                        .spans
                        .iter()
                        .filter(|span| {
                            span.row + 1 == paint.source_frame.as_ref().map_or(0, |f| f.rows)
                        })
                        .cloned()
                        .map(|mut span| {
                            span.row = frame.rows - 1;
                            span
                        })
                        .collect();
                    (!spans.is_empty()).then(|| Hyperlink {
                        target: link.target.clone(),
                        spans,
                    })
                }),
        );
        frame.cursor = (0, frame.rows - 1);
        paint.article = Some(Reading {
            id: self.serial,
            first_line: first,
            last_line: last,
            end: self.end == Some(last),
            load: self.loader.state,
            next_segment: self.loader.state == Some(LoadState::Limit)
                && self.next_segment.is_some(),
            reply_count: self.rows.values().filter(|row| row.reply.is_some()).count(),
            percent_cells: paint.source_frame.as_ref().and_then(footer_percent_cells),
            range_cells: paint.source_frame.as_ref().and_then(footer_range_cells),
            page_cells: paint
                .source_frame
                .as_ref()
                .and_then(footer_page)
                .map(|(cells, _)| cells),
            pages: self
                .pages
                .values()
                .filter_map(|page| {
                    page.number.map(|number| ReadingPage {
                        line: page.start,
                        number,
                        styles: page.styles.clone(),
                        end: self
                            .end
                            .is_some_and(|end| page.start + page.count == end + 1),
                    })
                })
                .collect(),
        });
        paint.frame = frame;
        super::presentation::refresh_links(paint);
    }
    fn link_bytes(&self) -> usize {
        self.rows
            .values()
            .flat_map(|row| &row.hyperlinks)
            .filter_map(|link| link.target.as_ref())
            .map(String::len)
            .sum()
    }
}

// Store actual per-cell footer colours, preserving each half of a wide glyph.
fn footer_styles(frame: &Frame) -> Vec<Style> {
    let mut styles = Vec::with_capacity(frame.cols);
    for glyph in frame.glyphs.iter().filter(|g| g.row + 1 == frame.rows) {
        if glyph.col != styles.len() || !matches!(glyph.width, 1 | 2) {
            return Vec::new();
        }
        styles.push(glyph.left);
        if glyph.width == 2 {
            styles.push(glyph.right);
        }
    }
    if styles.len() == frame.cols {
        styles
    } else {
        Vec::new()
    }
}

// Expose only the validated numeric field to the layout owner. The WebView
// never parses station text, and its local progress cannot change source cells.
fn footer_percent_cells(frame: &Frame) -> Option<std::ops::Range<usize>> {
    let rows = crate::text::rows(frame)?;
    let row = rows.last()?;
    let end = row.text.find('%')?;
    let start = row.text.get(..end)?.rfind('(')? + 1;
    let value = row.text.get(start..end)?;
    let number = value.trim().parse::<u8>().ok()?;
    if number > 100 || !row.text.get(end + 1..)?.trim_start().starts_with(')') {
        return None;
    }
    footer_cells(row, start, end, 3)
}
fn footer_page(frame: &Frame) -> Option<(std::ops::Range<usize>, usize)> {
    let rows = crate::text::rows(frame)?;
    let row = rows.last()?;
    let start = row.text.find('第')? + '第'.len_utf8();
    let rest = row.text.get(start..)?;
    let end = start + rest.find(['/', '頁'])?;
    let number = row.text.get(start..end)?.trim().parse::<usize>().ok()?;
    if number == 0 {
        return None;
    }
    Some((footer_cells(row, start, end, frame.cols)?, number))
}
fn footer_range_cells(frame: &Frame) -> Option<ReadingRangeCells> {
    let rows = crate::text::rows(frame)?;
    let row = rows.last()?;
    let marker = row.text.find("目前顯示")?;
    let start = marker + row.text.get(marker..)?.find('第')? + '第'.len_utf8();
    let middle = start + row.text.get(start..)?.find('~')?;
    let last_start = middle + 1;
    let end = last_start + row.text.get(last_start..)?.find('行')?;
    let first = row.text.get(start..middle)?.trim().parse::<usize>().ok()?;
    let last = row
        .text
        .get(last_start..end)?
        .trim()
        .parse::<usize>()
        .ok()?;
    if first == 0 || last < first {
        return None;
    }
    Some(ReadingRangeCells {
        first: footer_cells(row, start, middle, frame.cols)?,
        last: footer_cells(row, last_start, end, frame.cols)?,
    })
}
fn footer_cells(
    row: &crate::text::Row<'_>,
    start: usize,
    end: usize,
    maximum: usize,
) -> Option<std::ops::Range<usize>> {
    let first = row.spans.iter().find(|s| s.bytes.start == start)?;
    let last = row.spans.iter().find(|s| s.bytes.start == end)?;
    let cells = first.glyph.col..last.glyph.col;
    if !(1..=maximum).contains(&cells.len())
        || !row
            .spans
            .iter()
            .filter(|s| s.bytes.start >= start && s.bytes.end <= end)
            .all(|s| {
                s.glyph.width == 1
                    && !s.glyph.unmapped
                    && s.glyph.text.len() == 1
                    && s.glyph
                        .text
                        .bytes()
                        .all(|b| b.is_ascii_digit() || b == b' ')
            })
    {
        return None;
    }
    Some(cells)
}

fn source_row(paint: &Paint, row: usize, original: Option<&Frame>) -> Row {
    let mut result = Row {
        original: None,
        glyphs: paint
            .frame
            .glyphs
            .iter()
            .filter(|g| g.row == row)
            .cloned()
            .map(|mut g| {
                g.row = 0;
                g
            })
            .collect(),
        hyperlinks: paint
            .frame
            .hyperlinks
            .iter()
            .filter_map(|link| {
                let spans: Vec<_> = link
                    .spans
                    .iter()
                    .filter(|s| s.row == row)
                    .cloned()
                    .map(|mut s| {
                        s.row = 0;
                        s
                    })
                    .collect();
                (!spans.is_empty()).then(|| Hyperlink {
                    target: link.target.clone(),
                    spans,
                })
            })
            .collect(),
        reply: paint.replies.iter().find(|reply| reply.row == row).cloned(),
    };
    if let Some(frame) = original {
        let glyphs: Vec<_> = frame
            .glyphs
            .iter()
            .filter(|g| g.row == row)
            .cloned()
            .map(|mut g| {
                g.row = 0;
                g
            })
            .collect();
        let hyperlinks: Vec<_> = frame
            .hyperlinks
            .iter()
            .filter_map(|l| {
                let spans: Vec<_> = l
                    .spans
                    .iter()
                    .filter(|s| s.row == row)
                    .cloned()
                    .map(|mut s| {
                        s.row = 0;
                        s
                    })
                    .collect();
                (!spans.is_empty()).then(|| Hyperlink {
                    target: l.target.clone(),
                    spans,
                })
            })
            .collect();
        if glyphs != result.glyphs || hyperlinks != result.hyperlinks {
            result.original = Some(OriginalRow { glyphs, hyperlinks });
        }
    }
    result
}

// Footer ranges are logical lines, and a final-page clamp may land inside a
// wrapped line. Match physical rows, using the reported overlap to disambiguate
// repeated rows rather than requiring it to be the physical overlap length.
fn page_overlap(
    before: &[&Row],
    after: &[&Row],
    expected: usize,
    required: bool,
    leading_reset: bool,
) -> Option<usize> {
    (usize::from(required)..=before.len().min(after.len()))
        .filter(|n| {
            before[before.len() - n..]
                .iter()
                .zip(after)
                .enumerate()
                .all(|(row, (a, b))| {
                    same_glyphs_with_leading_reset(
                        a.raw_glyphs(),
                        b.raw_glyphs(),
                        leading_reset && row == 0,
                    )
                })
        })
        .min_by_key(|n| n.abs_diff(expected))
}
fn same_glyphs(a: &[Glyph], b: &[Glyph]) -> bool {
    same_glyphs_with_leading_reset(a, b, false)
}
fn same_glyphs_with_leading_reset(a: &[Glyph], b: &[Glyph], leading_reset: bool) -> bool {
    fn colours(style: Style) -> (u8, u8) {
        let fg = style.fg + u8::from(style.bright && style.fg < 8) * 8;
        if style.inverse {
            (style.bg, fg)
        } else {
            (fg, style.bg)
        }
    }
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| {
            let blank = a.text.chars().all(|c| c == ' ' || c == '\u{3000}');
            a.row == b.row
                && a.col == b.col
                && a.width == b.width
                && a.text == b.text
                && a.unmapped == b.unmapped
                && [(a.left, b.left), (a.right, b.right)].iter().all(|(a, b)| {
                    let default_reset = leading_reset && *b == Style::default();
                    let a = colours(*a);
                    let b = colours(*b);
                    a.1 == b.1 && (blank || a.0 == b.0 || default_reset)
                })
        })
}

fn row_bytes(row: &Row) -> usize {
    let original = row.original.as_ref().map_or(0, |r| {
        r.glyphs.capacity() * std::mem::size_of::<Glyph>()
            + r.glyphs.iter().map(|g| g.text.capacity()).sum::<usize>()
            + r.hyperlinks.capacity() * std::mem::size_of::<Hyperlink>()
            + r.hyperlinks
                .iter()
                .map(|l| {
                    l.target.as_ref().map_or(0, String::capacity)
                        + l.spans.capacity()
                            * std::mem::size_of::<crate::screen::hyperlinks::Span>()
                })
                .sum::<usize>()
    });
    original
        + row.glyphs.capacity() * std::mem::size_of::<Glyph>()
        + row.glyphs.iter().map(|g| g.text.capacity()).sum::<usize>()
        + row.reply.as_ref().map_or(0, |reply| reply.id.capacity())
        + row.hyperlinks.capacity() * std::mem::size_of::<Hyperlink>()
        + row
            .hyperlinks
            .iter()
            .map(|l| {
                l.target.as_ref().map_or(0, String::capacity)
                    + l.spans.capacity() * std::mem::size_of::<crate::screen::hyperlinks::Span>()
            })
            .sum::<usize>()
}
#[cfg(test)]
#[path = "article_cache_tests.rs"]
mod tests;
