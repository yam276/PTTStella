//! Native long-text viewport. Station loading and input use separate owners.
mod find_probe;
mod footer;
pub mod inline;
mod layout;
pub(crate) mod output_probe;
pub mod probe;
pub mod replies_probe;
pub mod session;
pub mod session_probe;
#[cfg(test)]
mod tests;
mod wheel;

use crate::{
    ArticleTile, TerminalWindow,
    renderer::{Renderer, Size},
};
use layout::Layout;
use pttstella::{
    article_cache::{ArticleCache, LoadState, Reading},
    article_flow::{Anchor, Flow},
    navigation::Intent,
    presentation::{self, Paint},
    screen::Screen,
    settings::DisplaySettings,
};
use slint::{ComponentHandle, Image, Model, ModelRc, Timer, TimerMode, VecModel};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    ops::Range,
    rc::Rc,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq)]
struct RasterKey {
    rows: Range<usize>,
    width: u32,
    row: u32,
    dpi: f32,
    flow: Rc<Flow>,
}

/// Tile and picture coordinates stay within this many logical px of their
/// scroll origin; a farther scroll rebases them, so f32 keeps sub-pixel
/// precision in long articles.
pub(super) const SCROLL_REBASE: f64 = 16384.;

type RowProjection = Box<dyn Fn(&Paint, Range<usize>) -> Option<pttstella::article_cache::Window>>;
type ReplyIndex = Option<(
    pttstella::surface_state::Identity,
    Rc<pttstella::reply_navigation::Index>,
)>;

#[derive(Clone, Copy)]
enum ReadingMove {
    Key(Intent),
    Scroll(f64),
}

impl ReadingMove {
    fn station_intent(self) -> Intent {
        match self {
            Self::Key(intent @ (Intent::First | Intent::Last)) => intent,
            Self::Key(Intent::PreviousPage | Intent::Lines { down: false, .. }) => {
                Intent::PreviousPage
            }
            Self::Scroll(delta) if delta < 0. => Intent::PreviousPage,
            _ => Intent::NextPage,
        }
    }
}

pub struct ArticleView {
    ui: slint::Weak<TerminalWindow>,
    project: RowProjection,
    session: std::rc::Weak<session::ArticleSession>,
    motion_revision: Cell<u64>,
    source: RefCell<Paint>,
    rows: Cell<usize>,
    scope: Cell<Option<(u64, u64, u64, usize)>>,
    renderer: RefCell<Renderer>,
    layout: Cell<Option<Layout>>,
    anchor: Cell<Anchor>,
    free_scroll: Cell<bool>,
    gaps: RefCell<Vec<(usize, u32)>>,
    flow: RefCell<Option<Rc<Flow>>>,
    x: Cell<f32>,
    painted: RefCell<Option<RasterKey>>,
    painted_anchor: Cell<Option<(Anchor, bool)>>,
    reading: RefCell<Reading>,
    footer_key: Cell<Option<(Size, footer::Display)>>,
    row_size: Cell<Option<Size>>,
    row_cache: RefCell<BTreeMap<usize, Image>>,
    row_raster_count: Cell<usize>,
    /// Ordered rows of the painted window. Scrolling only translates them by
    /// one shift; rows change only when they enter or leave the window, so
    /// the renderer keeps each retained row's uploaded image.
    tiles: Rc<VecModel<ArticleTile>>,
    tile_rows: RefCell<Range<usize>>,
    /// Scroll origin and position (physical document px) of the last paint.
    /// Tile and picture coordinates are relative to the origin; pictures and
    /// arrows follow the painted position, never a move still to be painted.
    painted_scroll: Cell<Option<(f64, f64)>>,
    /// A scroll publishes with its paint, so no frame shows the bar and side
    /// marks moved ahead of the text and images.
    publish_pending: Cell<bool>,
    timer: Timer,
    /// In-flight wheel glide; its timer stops with the glide or this view.
    glide: Cell<Option<wheel::Glide>>,
    glide_timer: Timer,
    closed: Cell<bool>,
    raster_count: Cell<usize>,
    reply_index: RefCell<ReplyIndex>,
}
impl ArticleView {
    pub fn mount(
        ui: &TerminalWindow,
        cache: ArticleCache,
        source: Paint,
        renderer: Renderer,
    ) -> Result<Rc<Self>, String> {
        let window = cache
            .window(&source, 0..1)
            .ok_or("article source has no confirmed cache")?;
        Self::mount_projected(
            ui,
            source,
            window.body_rows,
            window
                .paint
                .article
                .ok_or("article reading status unavailable")?,
            renderer,
            Box::new(move |source, rows| cache.window(source, rows)),
            std::rc::Weak::new(),
        )
    }
    pub fn mount_shared(
        ui: &TerminalWindow,
        core: Rc<RefCell<pttstella::surface_state::SurfaceState>>,
        source: Paint,
        rows: usize,
        reading: Reading,
        renderer: Renderer,
        session: std::rc::Weak<session::ArticleSession>,
    ) -> Result<Rc<Self>, String> {
        Self::mount_projected(
            ui,
            source,
            rows,
            reading,
            renderer,
            Box::new(move |source, rows| {
                let core = core.borrow();
                let mut window = core.article_window(source, rows.clone())?;
                core.find_decorate(source, &mut window.paint.frame, rows.start);
                Some(window)
            }),
            session,
        )
    }
    fn mount_projected(
        ui: &TerminalWindow,
        source: Paint,
        rows: usize,
        reading: Reading,
        renderer: Renderer,
        project: RowProjection,
        session: std::rc::Weak<session::ArticleSession>,
    ) -> Result<Rc<Self>, String> {
        let owner = Rc::new(Self {
            ui: ui.as_weak(),
            renderer: RefCell::new(renderer),
            project,
            session,
            motion_revision: Cell::new(0),
            source: RefCell::new(source),
            rows: Cell::new(rows),
            scope: Cell::new(None),
            layout: Cell::new(None),
            anchor: Cell::new(Anchor::default()),
            free_scroll: Cell::new(false),
            gaps: RefCell::new(Vec::new()),
            flow: RefCell::new(None),
            x: Cell::new(0.),
            painted: RefCell::new(None),
            painted_anchor: Cell::new(None),
            reading: RefCell::new(reading),
            footer_key: Cell::new(None),
            row_size: Cell::new(None),
            row_cache: RefCell::new(BTreeMap::new()),
            row_raster_count: Cell::new(0),
            tiles: Rc::new(VecModel::default()),
            tile_rows: RefCell::new(0..0),
            painted_scroll: Cell::new(None),
            publish_pending: Cell::new(false),
            timer: Timer::default(),
            glide: Cell::new(None),
            glide_timer: Timer::default(),
            closed: Cell::new(false),
            raster_count: Cell::new(0),
            reply_index: RefCell::new(None),
        });
        ui.on_article_layout_changed({
            let owner = owner.clone();
            move || owner.resize()
        });
        ui.on_article_scroll({
            let owner = owner.clone();
            move |delta, horizontal| {
                if !owner.allowed() || !delta.is_finite() {
                    return;
                }
                owner.stop_glide();
                if horizontal {
                    if let Some(layout) = owner.layout.get() {
                        owner.x.set(
                            (owner.x.get() - delta / (layout.line_height() / 2.))
                                .clamp(0., layout.maximum_x() / (layout.line_height() / 2.)),
                        );
                        owner.publish();
                    }
                } else if delta != 0. {
                    owner.move_from_input(ReadingMove::Scroll(-f64::from(delta)));
                }
            }
        });
        ui.on_article_wheel({
            let owner = owner.clone();
            move |delta| owner.wheel(-f64::from(delta))
        });
        ui.on_article_navigate({
            let owner = owner.clone();
            move |code| {
                owner.navigate_from_input(match code {
                    0 => Intent::Lines {
                        down: false,
                        count: 1,
                    },
                    1 => Intent::Lines {
                        down: true,
                        count: 1,
                    },
                    2 => Intent::PreviousPage,
                    3 => Intent::NextPage,
                    4 => Intent::First,
                    5 => Intent::Last,
                    _ => return,
                });
            }
        });
        ui.on_article_scroll_to({
            let owner = owner.clone();
            move |vertical, fraction| {
                if !owner.allowed() || !fraction.is_finite() {
                    return;
                }
                let Some(layout) = owner.layout.get() else {
                    return;
                };
                owner.stop_glide();
                let fraction = fraction.clamp(0., 1.);
                if vertical {
                    if let Some(flow) = owner.flow() {
                        owner.scroll_pixels(
                            flow.maximum(f64::from(layout.body_height * layout.dpi))
                                * f64::from(fraction),
                        );
                    }
                } else {
                    owner
                        .x
                        .set(layout.maximum_x() / (layout.line_height() / 2.) * fraction);
                    owner.publish();
                }
            }
        });
        ui.on_article_zoom_request({
            let weak = ui.as_weak();
            move |delta| {
                if let Some(ui) = weak.upgrade()
                    && ui.get_article_active()
                    && !ui.get_article_blocked()
                    && delta.is_finite()
                    && delta != 0.
                {
                    ui.set_zoom(
                        (ui.get_zoom() + if delta > 0. { 0.25 } else { -0.25 }).clamp(0.25, 4.),
                    );
                }
            }
        });
        ui.set_article_active(true);
        ui.set_article_held(false);
        owner.resize();
        Ok(owner)
    }
    fn allowed(&self) -> bool {
        !self.closed.get()
            && self
                .ui
                .upgrade()
                .is_some_and(|ui| ui.get_article_active() && !ui.get_article_blocked())
    }
    /// Both toolkit and native keyboard routes use the same row geometry.
    fn navigate_from_input(self: &Rc<Self>, intent: Intent) {
        self.move_from_input(ReadingMove::Key(intent));
    }

    fn move_from_input(self: &Rc<Self>, movement: ReadingMove) {
        if self.move_reading(movement)
            && let Some(session) = self.session.upgrade()
        {
            session.at_reading_edge(movement, self.motion_revision.get());
        }
    }

    pub fn navigate(self: &Rc<Self>, intent: Intent) {
        self.move_reading(ReadingMove::Key(intent));
    }

    /// Reports a move that was already at the requested edge.
    fn move_reading(self: &Rc<Self>, movement: ReadingMove) -> bool {
        if !self.allowed() {
            return false;
        }
        let (Some(layout), Some(flow)) = (self.layout.get(), self.flow()) else {
            return false;
        };
        if matches!(movement, ReadingMove::Key(_)) {
            // Keys land on row and page positions; a wheel glide must not drift them.
            self.stop_glide();
        }
        let at_edge = self.at_edge(&flow, layout, movement);
        let anchor = self.position(&flow);
        let viewport = f64::from(layout.body_height * layout.dpi);
        let maximum = flow.maximum(viewport);
        let target = match movement {
            ReadingMove::Scroll(delta) => anchor + delta * f64::from(layout.dpi),
            ReadingMove::Key(intent) => match intent {
                Intent::Lines { down, count } => flow.move_lines(anchor, viewport, down, count),
                Intent::PreviousPage => flow.page(anchor, viewport, false),
                Intent::NextPage | Intent::Forward => flow.page(anchor, viewport, true),
                Intent::First => 0.,
                Intent::Last => maximum,
                _ => return false,
            },
        };
        self.move_viewport(target, matches!(movement, ReadingMove::Scroll(_)));
        at_edge
    }
    /// The movement's direction is already at the reading edge.
    fn at_edge(&self, flow: &Flow, layout: Layout, movement: ReadingMove) -> bool {
        let anchor = self.position(flow);
        match movement.station_intent() {
            Intent::First | Intent::PreviousPage => anchor <= 0.01,
            _ => flow.maximum(f64::from(layout.body_height * layout.dpi)) - anchor <= 0.01,
        }
    }
    /// Vertical wheel travel in logical px, positive downwards. Discrete
    /// notches glide; trackpad deltas, reduced motion and a notch that starts
    /// at the reading edge keep the immediate move and its edge request.
    fn wheel(self: &Rc<Self>, amount: f64) {
        if !self.allowed() || !amount.is_finite() || amount == 0. {
            return;
        }
        let (Some(layout), Some(flow)) = (self.layout.get(), self.flow()) else {
            return;
        };
        let reduced = self
            .ui
            .upgrade()
            .is_none_or(|ui| ui.get_tools_reduced_motion());
        let gliding = self.glide.get();
        if reduced
            || (gliding.is_none()
                && (amount.abs() < wheel::SMOOTH_MIN
                    || self.at_edge(&flow, layout, ReadingMove::Scroll(amount))))
        {
            self.stop_glide();
            self.move_from_input(ReadingMove::Scroll(amount));
            return;
        }
        let mut glide = gliding.unwrap_or_else(|| wheel::Glide::new(Instant::now()));
        glide.add(amount);
        self.glide.set(Some(glide));
        if gliding.is_none() {
            let owner = Rc::downgrade(self);
            self.glide_timer
                .start(TimerMode::Repeated, wheel::FRAME, move || {
                    if let Some(owner) = owner.upgrade() {
                        owner.glide_step();
                    }
                });
            self.glide_step();
        }
    }
    fn glide_step(self: &Rc<Self>) {
        let Some(mut glide) = self.glide.get() else {
            self.glide_timer.stop();
            return;
        };
        let (Some(layout), Some(flow)) = (self.layout.get(), self.flow()) else {
            self.stop_glide();
            return;
        };
        if !self.allowed() {
            self.stop_glide();
            return;
        }
        let (step, done) = glide.step(Instant::now());
        let movement = ReadingMove::Scroll(step);
        // Travel left over at the edge is dropped: only a notch that starts
        // there asks the station for more, as without the glide.
        let blocked = step != 0. && self.at_edge(&flow, layout, movement);
        if done || blocked {
            self.stop_glide();
        } else {
            self.glide.set(Some(glide));
        }
        if step != 0. && !blocked {
            self.move_reading(movement);
        }
    }
    fn stop_glide(&self) {
        self.glide.set(None);
        self.glide_timer.stop();
    }
    fn flow(&self) -> Option<Rc<Flow>> {
        self.flow.borrow().clone()
    }
    fn position(&self, flow: &Flow) -> f64 {
        let position = flow.position(self.anchor.get());
        self.layout.get().map_or(position, |layout| {
            flow.clamp(position, f64::from(layout.body_height * layout.dpi))
        })
    }
    fn whole_rows(&self, flow: &Flow, layout: Layout) -> Option<Range<usize>> {
        let viewport = f64::from(layout.body_height * layout.dpi);
        (!self.free_scroll.get() && viewport >= f64::from(layout.row))
            .then(|| flow.whole_rows(self.position(flow), viewport))
    }
    /// Article rows and pinned footer this view shows now, for the screen PNG.
    /// Complete text rows only; a viewport inside an image falls back to the
    /// rows it touches. `None` unless web reading shows `paint` itself.
    pub fn screen_rows(&self, paint: &Paint) -> Option<(Range<usize>, pttstella::screen::Frame)> {
        let ui = self.ui.upgrade()?;
        if self.closed.get() || !ui.get_article_active() {
            return None;
        }
        let source = self.source.borrow();
        if (
            source.generation,
            source.frame.revision,
            source.presentation,
        ) != (paint.generation, paint.frame.revision, paint.presentation)
        {
            return None;
        }
        let layout = self.layout.get()?;
        let flow = self.flow()?;
        let top = self.position(&flow);
        let viewport = f64::from(layout.body_height * layout.dpi);
        let mut rows = flow.whole_rows(top, viewport);
        if rows.is_empty() {
            rows = flow.visible(top, viewport, 0);
        }
        let end = rows
            .end
            .min(rows.start + pttstella::export::ROWS - 1)
            .min(paint.frame.rows.saturating_sub(1));
        if rows.start >= end {
            return None;
        }
        let reading = self.reading.borrow();
        let display = footer::display(
            &reading,
            &flow,
            layout.row,
            top,
            top + viewport,
            self.whole_rows(&flow, layout),
        );
        Some((
            rows.start..end,
            footer::frame(&source.frame, &reading, display),
        ))
    }
    /// Numeric text anchor for the original uniform-row conformance workload.
    fn row_anchor(&self) -> f64 {
        let a = self.anchor.get();
        a.row as f64 + a.within
    }
    pub(super) fn set_gaps(self: &Rc<Self>, gaps: Vec<(usize, u32)>) -> Result<(), String> {
        let Some(layout) = self.layout.get() else {
            return Err("article layout missing".into());
        };
        let flow =
            Flow::new(self.rows.get(), layout.row, gaps.iter().copied()).map_err(str::to_owned)?;
        if *self.gaps.borrow() == gaps {
            return Ok(());
        }
        self.gaps.replace(gaps);
        self.flow.replace(Some(Rc::new(flow)));
        self.painted.take();
        if let Some(ui) = self.ui.upgrade() {
            ui.invoke_output_geometry_changed();
        }
        self.publish();
        self.schedule();
        Ok(())
    }
    pub fn geometry(&self) -> Option<crate::pointer::SurfaceGeometry> {
        let ui = self.ui.upgrade()?;
        if self.closed.get()
            || !ui.get_article_active()
            || self.painted_anchor.get() != Some((self.anchor.get(), self.free_scroll.get()))
        {
            return None;
        }
        let l = self.layout.get()?;
        let flow = self.flow()?;
        if Some(l)
            != Layout::fit(
                ui.get_view_width(),
                ui.get_view_height(),
                ui.window().scale_factor(),
                ui.get_zoom(),
                self.rows.get(),
            )
        {
            return None;
        }
        let key = RasterKey {
            rows: flow.visible(self.position(&flow), f64::from(l.body_height * l.dpi), 2),
            width: l.width,
            row: l.row,
            dpi: l.dpi,
            flow: flow.clone(),
        };
        if self.painted.borrow().as_ref() != Some(&key) {
            return None;
        }
        Some(crate::pointer::SurfaceGeometry::Article(
            crate::pointer::ArticleGeometry {
                left: ((l.view_width - l.logical_width()).max(0.) / 2. - ui.get_article_offset_x())
                    * l.dpi,
                width: l.view_width * l.dpi,
                height: l.view_height * l.dpi,
                top: l.top * l.dpi,
                body_height: l.body_height * l.dpi,
                offset: self.position(&flow),
                flow,
                line_width: l.width,
                row: l.row,
                body_rows: self.rows.get(),
                dpi: l.dpi,
            },
        ))
    }
    pub(super) fn find_changed(self: &Rc<Self>) {
        if self.closed.get() || self.ui.upgrade().is_none_or(|ui| !ui.get_article_active()) {
            return;
        }
        self.row_cache.borrow_mut().clear();
        self.painted.take();
        self.schedule();
    }
    pub(super) fn find_reveal(self: &Rc<Self>, hit: pttstella::article_find::Hit) {
        let Some(layout) = self.layout.get() else {
            return;
        };
        let Some(flow) = self.flow() else { return };
        let visible = layout.body_height / layout.line_height();
        self.x.set(
            (hit.start as f32 - (layout.view_width / layout.line_height() * 2.) / 2.)
                .clamp(0., layout.maximum_x() / (layout.line_height() / 2.)),
        );
        self.scroll_pixels(flow.top(hit.row) as f64 - f64::from(visible * layout.row as f32) / 2.);
    }
    fn resize(self: &Rc<Self>) {
        let Some(ui) = self.ui.upgrade() else { return };
        if self.closed.get() || !ui.get_article_active() {
            return;
        }
        let layout = Layout::fit(
            ui.get_view_width(),
            ui.get_view_height(),
            ui.window().scale_factor(),
            ui.get_zoom(),
            self.rows.get(),
        );
        if layout != self.layout.get() {
            ui.invoke_output_geometry_changed();
        }
        self.layout.set(layout);
        self.flow.replace(None);
        if let Some(layout) = layout {
            let flow = match Flow::new(
                self.rows.get(),
                layout.row,
                self.gaps.borrow().iter().copied(),
            ) {
                Ok(flow) => flow,
                Err(error) => {
                    crate::notice::error(&ui, error);
                    self.clear_tiles(&ui);
                    ui.set_article_footer(Image::default());
                    self.painted.take();
                    return;
                }
            };
            self.flow.replace(Some(Rc::new(flow)));
            // Layout may temporarily expose more rows while controls reflow.
            // Clamp the effective viewport, not the requested text/image anchor;
            // a later layout or append must not inherit that transient clamp.
            // Explicit scrolling owns changes to the requested anchor.
            self.x.set(
                self.x
                    .get()
                    .clamp(0., layout.maximum_x() / (layout.line_height() / 2.)),
            );
            self.publish();
            self.schedule();
        } else {
            self.clear_tiles(&ui);
            ui.set_article_footer(Image::default());
            self.painted.take();
            self.footer_key.set(None);
            self.row_cache.borrow_mut().clear();
            self.row_size.set(None);
        }
    }
    fn scroll_pixels(self: &Rc<Self>, position: f64) {
        self.move_viewport(position, true);
    }
    fn move_viewport(self: &Rc<Self>, position: f64, free_scroll: bool) {
        let Some(layout) = self.layout.get() else {
            return;
        };
        let Some(flow) = self.flow() else { return };
        self.free_scroll.set(free_scroll);
        let anchor = flow.anchor(flow.clamp(position, f64::from(layout.body_height * layout.dpi)));
        if self.anchor.replace(anchor) != anchor {
            self.motion_revision
                .set(self.motion_revision.get().wrapping_add(1));
        }
        // Published with the paint: Windows presents a frame between timer
        // turns, which showed the bar and side marks ahead of the text.
        self.publish_pending.set(true);
        self.schedule();
    }
    fn publish(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let Some(layout) = self.layout.get() else {
            return;
        };
        let Some(flow) = self.flow() else { return };
        ui.set_article_line_height(layout.line_height());
        ui.set_article_line_width(layout.logical_width());
        ui.set_article_body_height(layout.body_height);
        ui.set_article_top(layout.top);
        ui.set_article_scroll_x(layout.maximum_x() > 0.);
        ui.set_article_document_height(flow.height() as f32 / layout.dpi);
        ui.set_article_offset_y((self.position(&flow) / f64::from(layout.dpi)) as f32);
        ui.set_article_offset_x(self.x.get() * layout.line_height() / 2.);
        self.reply_marks();
        ui.invoke_article_updates_scrolled();
    }
    fn schedule(self: &Rc<Self>) {
        if self.timer.running() {
            return;
        }
        let owner = Rc::downgrade(self);
        self.timer
            .start(slint::TimerMode::SingleShot, Duration::ZERO, move || {
                if let Some(owner) = owner.upgrade() {
                    if owner.closed.get() {
                        return;
                    }
                    if owner.publish_pending.take() {
                        owner.publish();
                    }
                    if let Err(error) = owner.paint()
                        && let Some(ui) = owner.ui.upgrade()
                    {
                        crate::notice::error(&ui, error);
                    }
                }
            });
    }
    fn paint(&self) -> Result<(), String> {
        let Some(ui) = self.ui.upgrade() else {
            return Ok(());
        };
        if !ui.get_article_active() {
            return Ok(());
        }
        let Some(layout) = self.layout.get() else {
            return Ok(());
        };
        let flow = self.flow().ok_or("article row geometry unavailable")?;
        let key = RasterKey {
            rows: flow.visible(
                self.position(&flow),
                f64::from(layout.body_height * layout.dpi),
                2,
            ),
            width: layout.width,
            row: layout.row,
            dpi: layout.dpi,
            flow: flow.clone(),
        };
        if self.painted.borrow().as_ref() != Some(&key) {
            let size = Size {
                width: layout.width,
                height: layout.row,
            };
            let mut cached = self.row_cache.borrow_mut();
            if self.row_size.replace(Some(size)) != Some(size) {
                cached.clear();
            }
            cached.retain(|row, _| key.rows.contains(row));
            let mut runs: Vec<Range<usize>> = Vec::new();
            for row in key.rows.clone().filter(|row| !cached.contains_key(row)) {
                if let Some(run) = runs.last_mut()
                    && run.end == row
                    && run.len() < layout.tile_rows()
                {
                    run.end += 1;
                } else {
                    runs.push(row..row + 1);
                }
            }
            let mut renderer = self.renderer.borrow_mut();
            for run in runs {
                let window = (self.project)(&self.source.borrow(), run.clone())
                    .ok_or("article row source expired")?;
                let mut template = window.paint.frame;
                let mut rows = (0..run.len()).map(|_| Vec::new()).collect::<Vec<_>>();
                let mut links = vec![Vec::new(); run.len()];
                for link in window.paint.links {
                    if let Some(columns) = links.get_mut(link.row) {
                        columns.push(link.start..link.end);
                    }
                }
                for mut glyph in std::mem::take(&mut template.glyphs) {
                    if glyph.row < rows.len() {
                        let row = glyph.row;
                        glyph.row = 0;
                        rows[row].push(glyph);
                    }
                }
                template.rows = 1;
                template.hyperlinks.clear();
                template.cursor = (0, 0);
                template.cursor_visible = false;
                for (row, (glyphs, columns)) in rows.into_iter().zip(links).enumerate() {
                    let mut frame = template.clone();
                    frame.glyphs = glyphs;
                    renderer.set_frame(frame);
                    cached.insert(
                        run.start + row,
                        Image::from_rgba8_premultiplied(
                            renderer.paint_article_row(size, &columns)?,
                        ),
                    );
                    self.row_raster_count.set(self.row_raster_count.get() + 1);
                }
            }
            self.painted.replace(Some(key.clone()));
            self.raster_count.set(self.raster_count.get() + 1);
        }
        let cached = self.row_cache.borrow();
        let top = self.position(&flow);
        let whole_rows = self.whole_rows(&flow, layout);
        let dpi = f64::from(layout.dpi);
        let origin = self
            .painted_scroll
            .get()
            .map(|(origin, _)| origin)
            .filter(|origin| ((top - origin) / dpi).abs() <= SCROLL_REBASE)
            .unwrap_or(top);
        self.painted_scroll.set(Some((origin, top)));
        // Paging aligns to complete rows, but a row the body only partly
        // shows is still drawn, so an image gap never leaves a black band.
        let tile = |row: usize| {
            cached
                .get(&row)
                .map(|image| ArticleTile {
                    image: image.clone(),
                    y: ((flow.top(row) as f64 - origin) / dpi) as f32,
                    height: layout.line_height(),
                })
                .ok_or("confirmed article row raster is missing")
        };
        if let Err(error) = self.slide_tiles(key.rows.clone(), tile) {
            self.tiles.set_vec(Vec::new());
            self.tile_rows.replace(0..0);
            return Err(error.into());
        }
        ui.set_article_tiles(ModelRc::from(self.tiles.clone()));
        ui.set_article_scroll_shift(((top - origin) / dpi) as f32);
        drop(cached);
        let size = Size {
            width: layout.width,
            height: layout.row,
        };
        let reading = self.reading.borrow();
        let display = footer::display(
            &reading,
            &flow,
            layout.row,
            top,
            top + f64::from(layout.body_height * layout.dpi),
            whole_rows,
        );
        let footer_key = (size, display);
        if self.footer_key.get() != Some(footer_key) {
            let source = self.source.borrow();
            let footer = footer::frame(&source.frame, &reading, display);
            let columns = source
                .links
                .iter()
                .filter(|link| link.row + 1 == source.frame.rows)
                .map(|link| link.start..link.end)
                .collect::<Vec<_>>();
            drop(source);
            let mut renderer = self.renderer.borrow_mut();
            renderer.set_frame(footer);
            ui.set_article_footer(Image::from_rgba8_premultiplied(
                renderer.paint_article_row(size, &columns)?,
            ));
            self.footer_key.set(Some(footer_key));
        }
        drop(reading);
        self.painted_anchor
            .set(Some((self.anchor.get(), self.free_scroll.get())));
        self.reply_marks();
        ui.invoke_article_rendered();
        Ok(())
    }
    /// Moves the ordered tile window to `rows`. Rows that stay keep their
    /// model entry unless their raster or origin-relative position changed.
    fn slide_tiles(
        &self,
        rows: Range<usize>,
        tile: impl Fn(usize) -> Result<ArticleTile, &'static str>,
    ) -> Result<(), &'static str> {
        slide(&self.tiles, &mut self.tile_rows.borrow_mut(), rows, tile)
    }
    /// Drops the tile window; the next paint starts a new scroll origin.
    fn clear_tiles(&self, ui: &TerminalWindow) {
        self.tiles.set_vec(Vec::new());
        self.tile_rows.replace(0..0);
        self.painted_scroll.set(None);
        ui.set_article_tiles(ModelRc::default());
        ui.set_article_scroll_shift(0.);
    }
    /// Scroll origin and position the shown tiles were painted at, in
    /// physical document px. Before a paint both are the live position,
    /// matching a zero shift.
    pub(super) fn scroll_frame(&self, flow: &Flow) -> (f64, f64) {
        self.painted_scroll.get().unwrap_or_else(|| {
            let position = self.position(flow);
            (position, position)
        })
    }
    /// Reuse installed pixels for a status-only packet. The caller acknowledges
    /// after releasing its view slot, so UI callbacks cannot reborrow that slot.
    pub fn update(
        self: &Rc<Self>,
        source: Paint,
        rows: usize,
        scope: (u64, u64, u64, usize),
        reading: Reading,
    ) -> bool {
        let footer_changed = footer::changed(&self.reading.borrow(), &reading);
        self.reading.replace(reading);
        let unchanged = self.scope.get() == Some(scope)
            && self.rows.get() == rows
            && self.geometry().is_some()
            && {
                let old = self.source.borrow();
                old.generation == source.generation
                    && old.presentation == source.presentation
                    && old.frame == source.frame
                    && old.settings == source.settings
            };
        if unchanged {
            self.source.replace(source);
            if footer_changed {
                self.footer_key.set(None);
                self.schedule();
            }
            return !footer_changed;
        }
        let previous_scope = self.scope.replace(Some(scope));
        if previous_scope != Some(scope) {
            let kept = if let Some(previous) = previous_scope
                && (previous.0, previous.1, previous.2) == (scope.0, scope.1, scope.2)
                && scope.3 < previous.3
            {
                // Keep the same source row when a verified page is prepended.
                let anchor = self.anchor.get();
                Some(Anchor {
                    row: anchor.row + previous.3 - scope.3,
                    within: anchor.within,
                })
            } else {
                None
            };
            // A glide belongs to the article it started in; a prepended page
            // keeps the anchor, so the remaining travel still applies.
            if kept.is_none() {
                self.stop_glide();
            }
            self.anchor.set(kept.unwrap_or_default());
            self.free_scroll.set(false);
            self.gaps.borrow_mut().clear();
            self.x.set(0.);
            self.row_cache.borrow_mut().clear();
            self.row_size.set(None);
        }
        self.source.replace(source);
        self.rows.set(rows);
        self.painted.take();
        self.footer_key.set(None);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_article_active(true);
            ui.set_article_held(false);
        }
        self.resize();
        false
    }
    pub(super) fn rebase_reply_focus(&self, old: (u64, u64, u64), new: (u64, u64, u64)) {
        if let Some(scope) = self.scope.get()
            && (scope.0, scope.1, scope.2) == old
        {
            self.timer.stop();
            self.scope.set(Some((new.0, new.1, new.2, scope.3)));
            self.row_cache.borrow_mut().clear();
            self.row_size.set(None);
            self.footer_key.set(None);
            self.painted.take();
        }
    }
    pub fn hide(&self) {
        self.retire(false);
    }
    /// Retire like `hide`, but leave the last pixels on screen and inert while
    /// an adjacent-article switch waits, so the stale terminal raster behind
    /// it never flashes between the two articles.
    pub fn hold(&self) {
        self.retire(true);
    }
    fn retire(&self, hold: bool) {
        self.stop_glide();
        self.reply_index.borrow_mut().take();
        self.retire_paint();
        self.footer_key.set(None);
        self.row_cache.borrow_mut().clear();
        self.scope.set(None);
        self.flow.replace(None);
        self.gaps.borrow_mut().clear();
        self.anchor.set(Anchor::default());
        self.free_scroll.set(false);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_article_active(false);
            ui.set_article_held(hold);
            if !hold {
                self.clear_tiles(&ui);
                ui.set_article_footer(Image::default());
                ui.set_reply_side_marks(ModelRc::default());
            }
        }
    }
    /// Superseded source packets stop painting without removing the focused
    /// article component. Its next update installs the new source and geometry.
    pub fn copy_display(&self, source: &Renderer) {
        self.renderer.borrow_mut().copy_display(source);
        self.row_cache.borrow_mut().clear();
        self.row_size.set(None);
        self.footer_key.set(None);
        self.painted.take();
    }

    pub fn retire_paint(&self) {
        self.timer.stop();
        self.painted.take();
    }
    pub fn finish(&self) {
        self.closed.set(true);
        self.stop_glide();
        self.flow.replace(None);
        self.gaps.borrow_mut().clear();
        self.timer.stop();
        self.row_cache.borrow_mut().clear();
        self.row_size.set(None);
        self.footer_key.set(None);
        self.painted.take();
        if let Some(ui) = self.ui.upgrade() {
            ui.set_article_active(false);
            ui.set_article_held(false);
            self.clear_tiles(&ui);
            ui.set_article_footer(Image::default());
        }
    }
}

/// Moves an ordered model of consecutive rows from `held` to `rows`. Entries
/// for rows that stay are only replaced when `item` now differs, so Slint
/// keeps their instances and the renderer their uploaded images; rows that
/// leave or enter are removed or inserted, and a disjoint window is rebuilt.
fn slide<T: Clone + PartialEq + 'static, E>(
    model: &VecModel<T>,
    held: &mut Range<usize>,
    rows: Range<usize>,
    item: impl Fn(usize) -> Result<T, E>,
) -> Result<(), E> {
    if model.row_count() != held.len() || held.end <= rows.start || rows.end <= held.start {
        model.set_vec(rows.clone().map(&item).collect::<Result<Vec<_>, _>>()?);
        *held = rows;
        return Ok(());
    }
    while held.start < rows.start {
        model.remove(0);
        held.start += 1;
    }
    while held.end > rows.end {
        model.remove(model.row_count() - 1);
        held.end -= 1;
    }
    for (index, row) in held.clone().enumerate() {
        let next = item(row)?;
        if model.row_data(index).as_ref() != Some(&next) {
            model.set_row_data(index, next);
        }
    }
    for row in (rows.start..held.start).rev() {
        model.insert(0, item(row)?);
    }
    for row in held.end..rows.end {
        model.push(item(row)?);
    }
    *held = rows;
    Ok(())
}

/// The existing 38-page workload, with no HTTP, station or credential access.
pub fn fixture(display: &DisplaySettings) -> Result<(ArticleCache, Paint), String> {
    let mut cache = ArticleCache::default();
    let mut screen = Screen::new(80, 24).map_err(|e| e.to_string())?;
    let mut source = None;
    for page in 1..=38 {
        screen.feed(&pttstella::replay::long_load_page(
            page,
            Some("http://127.0.0.1:9"),
        )?);
        let mut packet = presentation::sample_packet(&screen.frame(), display);
        packet.connected = true;
        packet.ptt_features = true;
        packet.generation = 7;
        cache.capture_source(&packet, None);
        source = Some(packet);
    }
    if cache.load_state() != Some(LoadState::Complete) {
        return Err("reading fixture did not reach confirmed end".into());
    }
    Ok((cache, source.ok_or("reading fixture is empty")?))
}
