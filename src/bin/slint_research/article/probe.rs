//! Explicit fixture-only verification of the actual native viewport component.
use super::ArticleView;
use crate::{
    TerminalWindow,
    verification::{self, Verification, require, wait},
};
use slint::{
    ComponentHandle, Model,
    platform::{Key, PointerEventButton as Button, WindowEvent as Event},
};
use std::{error::Error, fs::OpenOptions, path::PathBuf, rc::Rc, time::Duration};

pub fn start(
    ui: &TerminalWindow,
    owner: Rc<ArticleView>,
    directory: PathBuf,
) -> Result<Verification, Box<dyn Error>> {
    Verification::start(
        ui,
        directory,
        "article-viewport",
        move |ui, directory| async move {
            wait(
                || owner.painted.borrow().is_some(),
                "article first raster missing",
            )
            .await?;
            require(owner.rows.get() == 837, "article fixture lost rows")?;
            verification::foreground(&ui, true);
            ui.invoke_focus_article();
            tokio::time::sleep(Duration::from_millis(30)).await;
            verification::capture(&ui, &directory, "top.png")?;
            let layout = owner.layout.get().ok_or("article layout missing")?;
            let point = slint::LogicalPosition::new(
                ui.get_terminal_origin_x() + layout.view_width / 2.,
                ui.get_terminal_origin_y() + layout.top + layout.body_height / 2.,
            );
            let scroll = |rows: f32| {
                ui.window().dispatch_event(Event::PointerScrolled {
                    position: point,
                    delta_x: 0.,
                    delta_y: -rows * layout.line_height(),
                });
            };
            let reduced_motion = ui.get_tools_reduced_motion();
            ui.set_tools_reduced_motion(true);
            scroll(3.);
            require(
                (owner.row_anchor() - 3.).abs() < 0.001,
                "native wheel missed article body",
            )?;
            // Without reduced motion a notch eases in and lands on the same row.
            verification::key(&ui, Key::Home);
            ui.set_tools_reduced_motion(false);
            scroll(3.);
            let first = owner.row_anchor();
            require(
                first > 0. && first < 2.5,
                "mouse wheel notch jumped instead of gliding",
            )?;
            wait(
                || (owner.row_anchor() - 3.).abs() < 0.001,
                "wheel glide did not land on the notch's row",
            )
            .await?;
            // Trackpad-sized deltas stay 1:1, and a key stops a glide in flight.
            verification::key(&ui, Key::Home);
            scroll(0.25);
            require(
                (owner.row_anchor() - 0.25).abs() < 0.001,
                "small wheel delta did not move immediately",
            )?;
            // A scroll publishes with its paint, so no frame shows the bar
            // ahead of the text, and rows that stay keep their model entry:
            // the renderer reuses their images and only the shift moves.
            wait(
                || owner.geometry().is_some(),
                "small wheel delta was not painted",
            )
            .await?;
            let offset = ui.get_article_offset_y();
            let shift = ui.get_article_scroll_shift();
            let rows = owner.tile_rows.borrow().clone();
            let held = ui.get_article_tiles().iter().collect::<Vec<_>>();
            scroll(0.25);
            require(
                ui.get_article_offset_y() == offset && ui.get_article_scroll_shift() == shift,
                "scroll published ahead of its paint",
            )?;
            wait(
                || owner.geometry().is_some(),
                "second small wheel delta was not painted",
            )
            .await?;
            require(
                ui.get_article_offset_y() > offset
                    && (ui.get_article_scroll_shift() - shift - 0.25 * layout.line_height()).abs()
                        < 0.01,
                "scroll did not move the bar and the text together",
            )?;
            let moved = owner.tile_rows.borrow().clone();
            let tiles = ui.get_article_tiles();
            require(
                moved.start.max(rows.start) < moved.end.min(rows.end)
                    && (moved.start.max(rows.start)..moved.end.min(rows.end)).all(|row| {
                        tiles.row_data(row - moved.start).as_ref() == held.get(row - rows.start)
                    }),
                "scroll step replaced retained tile rows",
            )?;
            verification::key(&ui, Key::Home);
            scroll(3.);
            verification::key(&ui, Key::Home);
            tokio::time::sleep(Duration::from_millis(250)).await;
            require(
                owner.row_anchor() == 0.,
                "wheel glide kept moving after a key",
            )?;
            ui.set_tools_reduced_motion(reduced_motion);
            verification::key(&ui, Key::Home);
            // The vertical bar overlays the view's right edge.
            let track = slint::LogicalPosition::new(
                ui.get_terminal_origin_x() + layout.view_width - 6.,
                ui.get_terminal_origin_y() + layout.top + layout.body_height / 2.,
            );
            verification::click(&ui, track, Button::Right);
            require(
                owner.row_anchor() == 0.,
                "right button moved article scrollbar",
            )?;
            verification::click(&ui, track, Button::Left);
            require(
                owner.row_anchor() > 100.,
                "native vertical scrollbar did not move",
            )?;
            // The bar publishes with the paint in the same event-loop turn;
            // a real press on the moved thumb always comes after that turn.
            wait(|| owner.geometry().is_some(), "track click was not painted").await?;
            let before = owner.row_anchor();
            let thumb = (layout.body_height * layout.body_height
                / (owner.rows.get() as f32 * layout.line_height()))
            .max(24.)
            .min(layout.body_height);
            let top = (layout.body_height - thumb) * before as f32 / layout.maximum() as f32;
            let grab = slint::LogicalPosition::new(
                track.x,
                ui.get_terminal_origin_y() + layout.top + top + 5.,
            );
            ui.window().dispatch_event(Event::PointerPressed {
                position: grab,
                button: Button::Left,
            });
            require(
                (owner.row_anchor() - before).abs() < 0.001,
                "thumb press lost original grab offset",
            )?;
            let to = slint::LogicalPosition::new(grab.x, grab.y + 40.);
            ui.window()
                .dispatch_event(Event::PointerMoved { position: to });
            ui.window().dispatch_event(Event::PointerReleased {
                position: to,
                button: Button::Left,
            });
            let expected_drag =
                before + 40. / f64::from(layout.body_height - thumb) * layout.maximum();
            require(
                (owner.row_anchor() - expected_drag).abs() < 0.01,
                "thumb drag did not keep grab offset",
            )?;
            wait(|| owner.geometry().is_some(), "thumb drag was not painted").await?;
            let held = owner.row_anchor();
            let top = (layout.body_height - thumb) * held as f32 / layout.maximum() as f32;
            let held_position = slint::LogicalPosition::new(
                track.x,
                ui.get_terminal_origin_y() + layout.top + top + 5.,
            );
            ui.window().dispatch_event(Event::PointerPressed {
                position: held_position,
                button: Button::Left,
            });
            // Shrink only the dimension that does not bind the row height, so
            // the cell raster keeps its size while the geometry changes. A
            // shrink also stays clear of the screen's own size limit.
            let size = ui.window().size();
            let dpi = ui.window().scale_factor();
            let grow = if layout.view_width / 40. < layout.view_height / 24. {
                (0., -4.)
            } else {
                (-4., 0.)
            };
            ui.window().set_size(slint::LogicalSize::new(
                size.width as f32 / dpi + grow.0,
                size.height as f32 / dpi + grow.1,
            ));
            wait(
                || {
                    owner.layout.get().is_some_and(|l| {
                        l.view_width != layout.view_width || l.view_height != layout.view_height
                    })
                },
                "one-axis resize did not reach viewport",
            )
            .await?;
            require(
                owner
                    .layout
                    .get()
                    .is_some_and(|l| l.row == layout.row && l.body_height == layout.body_height),
                "resize fixture changed row raster geometry",
            )?;
            let shifted = slint::LogicalPosition::new(held_position.x, held_position.y + 40.);
            ui.window()
                .dispatch_event(Event::PointerMoved { position: shifted });
            ui.window().dispatch_event(Event::PointerReleased {
                position: shifted,
                button: Button::Left,
            });
            require(
                (owner.row_anchor() - held).abs() < 0.01,
                "one-axis resize retained old scrollbar grab",
            )?;
            verification::key(&ui, Key::Home);
            let layout = owner.layout.get().ok_or("resized initial layout missing")?;
            let expected =
                (f64::from(layout.body_height * layout.dpi) / f64::from(layout.row)).floor() - 1.;
            verification::key(&ui, Key::PageDown);
            wait(
                || (owner.row_anchor() - expected).abs() < 0.001,
                "PageDown did not preserve last full line",
            )
            .await?;
            verification::key(&ui, Key::Home);
            wait(|| owner.row_anchor() == 0., "Home did not reach first row").await?;
            ui.invoke_article_scroll(-650.25 * layout.line_height(), false);
            wait(
                || {
                    owner
                        .painted
                        .borrow()
                        .as_ref()
                        .is_some_and(|p| p.rows.start == 648)
                },
                "historical visible window missing",
            )
            .await?;
            tokio::time::sleep(Duration::from_millis(30)).await;
            verification::capture(&ui, &directory, "historical-ink.png")?;
            let prior_rows = owner
                .painted
                .borrow()
                .as_ref()
                .ok_or("historical raster missing")?
                .rows
                .clone();
            let rows_before = owner.row_raster_count.get();
            verification::key(&ui, Key::DownArrow);
            wait(
                || {
                    owner
                        .painted
                        .borrow()
                        .as_ref()
                        .is_some_and(|p| p.rows.start == 649)
                },
                "row-down raster did not advance",
            )
            .await?;
            require(
                (owner.row_anchor() - 651.).abs() < 0.001,
                "Down after a fractional scroll did not align to the next row",
            )?;
            let new_rows = owner
                .painted
                .borrow()
                .as_ref()
                .ok_or("row-down raster missing")?
                .rows
                .clone();
            // Snapping forward by less than one full row can leave the
            // buffered bottom edge in the same row.
            require(
                new_rows.end >= prior_rows.end
                    && new_rows.end - prior_rows.end <= 1
                    && owner.row_raster_count.get()
                        == rows_before + (new_rows.end - prior_rows.end),
                "one-row scroll rerasterized retained rows",
            )?;
            verification::key(&ui, Key::UpArrow);
            wait(
                || {
                    owner
                        .painted
                        .borrow()
                        .as_ref()
                        .is_some_and(|p| p.rows.start == 648)
                },
                "row-up raster did not return",
            )
            .await?;
            require(
                (owner.row_anchor() - 650.).abs() < 0.001,
                "Up did not return to the preceding aligned row",
            )?;
            let anchor = owner.row_anchor();
            // The body holds whole rows, so an aligned anchor sits on the
            // buffered window's edge. Leave it first; a further fraction then
            // stays inside the same row window.
            ui.invoke_article_scroll(-0.3 * layout.line_height(), false);
            tokio::time::sleep(Duration::from_millis(30)).await;
            let count = owner.raster_count.get();
            ui.invoke_article_scroll(-0.1 * layout.line_height(), false);
            tokio::time::sleep(Duration::from_millis(30)).await;
            require(
                owner.raster_count.get() == count,
                "fractional scroll rebuilt unchanged row window",
            )?;
            let anchor = anchor + 0.4;
            for zoom in [1.25, 1.5] {
                ui.set_zoom(zoom);
                wait(
                    || {
                        owner
                            .painted
                            .borrow()
                            .as_ref()
                            .is_some_and(|p| p.row != layout.row)
                    },
                    "zoom did not reraster rows",
                )
                .await?;
                tokio::time::sleep(Duration::from_millis(30)).await;
                require(
                    (owner.row_anchor() - anchor).abs() < 0.001,
                    "zoom lost article row anchor",
                )?;
            }
            let zoomed = owner.layout.get().ok_or("zoomed layout missing")?;
            ui.invoke_article_scroll_to(false, 0.4);
            let column = owner.x.get();
            ui.set_zoom(1.75);
            tokio::time::sleep(Duration::from_millis(30)).await;
            require(
                (owner.x.get() - column).abs() < 0.001,
                "horizontal column anchor changed on zoom",
            )?;
            ui.set_zoom(1.5);
            tokio::time::sleep(Duration::from_millis(30)).await;
            require(
                (owner.row_anchor() - anchor).abs() < 0.001,
                "horizontal controls changed row anchor",
            )?;
            ui.set_native_composing(true);
            ui.invoke_article_scroll(-zoomed.line_height(), false);
            verification::key(&ui, Key::Home);
            require(
                (owner.row_anchor() - anchor).abs() < 0.001,
                "composing gate allowed article scroll",
            )?;
            ui.set_native_composing(false);
            verification::capture(&ui, &directory, "zoom-anchor.png")?;
            ui.window().set_size(slint::LogicalSize::new(740., 520.));
            tokio::time::sleep(Duration::from_millis(60)).await;
            require(
                (owner.row_anchor() - anchor).abs() < 0.001,
                "resize lost article row anchor",
            )?;
            let resized = owner.layout.get().ok_or("resized layout missing")?;
            let horizontal = slint::LogicalPosition::new(
                ui.get_terminal_origin_x() + resized.view_width * 0.9,
                ui.get_terminal_origin_y()
                    + resized.top
                    + resized.body_height
                    + resized.line_height()
                    + 6.,
            );
            verification::click(&ui, horizontal, Button::Left);
            require(
                owner.x.get() > 0.,
                "native horizontal scrollbar did not move",
            )?;
            ui.invoke_article_scroll_to(false, 0.);
            verification::key(&ui, Key::End);
            wait(
                || {
                    owner
                        .painted
                        .borrow()
                        .as_ref()
                        .is_some_and(|p| p.rows.end == 837)
                },
                "last article row unreachable",
            )
            .await?;
            tokio::time::sleep(Duration::from_millis(30)).await;
            verification::capture(&ui, &directory, "last-row.png")?;
            let last = owner.layout.get().ok_or("last layout missing")?;
            require(
                (owner.row_anchor() - last.maximum()).abs() < 0.001,
                "End did not clamp to real document edge",
            )?;
            let model = ui.get_article_tiles();
            let pixels = (0..model.row_count())
                .filter_map(|i| model.row_data(i))
                .map(|t| {
                    let size = t.image.size();
                    u64::from(size.width) * u64::from(size.height)
                })
                .sum::<u64>();
            require(
                pixels <= 16 * 1024 * 1024,
                "visible raster pixel budget exceeded",
            )?;
            let mut expected_frame = (owner.project)(&owner.source.borrow(), 836..837)
                .ok_or("last row source missing")?
                .paint
                .frame;
            expected_frame.rows = 1;
            expected_frame.glyphs.retain(|g| g.row == 0);
            expected_frame.hyperlinks.clear();
            expected_frame.cursor_visible = false;
            let tile_frame = owner.renderer.borrow().fork(expected_frame);
            let raw = tile_frame
                .paint(
                    crate::renderer::Size {
                        width: last.width,
                        height: last.row,
                    },
                    false,
                )
                .map_err(str::to_owned)?;
            crate::save_png(&raw, &directory.join("last-tile.png")).map_err(|e| e.to_string())?;
            let tile_text = pttstella::selection::extract(
                tile_frame.frame(),
                &pttstella::selection::Selection::All,
            )
            .map_err(|e| e.to_string())?
            .text;
            drop(tile_frame);
            require(
                tile_text
                    .lines()
                    .last()
                    .is_some_and(|line| line.trim_end() == "Full article synthetic line 0837"),
                "last raster lacks expected line 837",
            )?;
            let shot = ui.window().take_snapshot().map_err(|e| e.to_string())?;
            let dpi = ui.window().scale_factor();
            let target_x = ((ui.get_terminal_origin_x()
                + (last.view_width - last.logical_width()).max(0.) / 2.
                - ui.get_article_offset_x())
                * dpi)
                .round() as usize;
            let target_y = ((ui.get_terminal_origin_y() + last.top + last.body_height
                - last.line_height())
                * dpi)
                .round() as usize;
            let compare_width = (last.view_width * dpi).floor().min(512.) as usize;
            require(
                target_x + compare_width <= shot.width() as usize
                    && target_y + last.row as usize <= shot.height() as usize,
                "last row lies outside snapshot",
            )?;
            let expected = raw.as_bytes();
            let actual = shot.as_bytes();
            let mut mismatches = 0;
            for y in 0..last.row as usize {
                for x in 0..compare_width {
                    let source = ((raw.height() as usize - last.row as usize + y)
                        * raw.width() as usize
                        + x)
                        * 4;
                    let target = ((target_y + y) * shot.width() as usize + target_x + x) * 4;
                    if expected[source..source + 4]
                        .iter()
                        .zip(&actual[target..target + 4])
                        .any(|(a, b)| a.abs_diff(*b) > 1)
                    {
                        mismatches += 1;
                    }
                }
            }
            require(
                mismatches == 0,
                &format!("last row does not match visible native pixels: {mismatches}"),
            )?;

            // Synthetic image slots exercise the real viewport without HTTP or
            // huge images. A separate inline-media probe must prove decoding.
            let row = last.row;
            owner.scroll_pixels(650.25 * f64::from(row));
            let text_anchor = owner.anchor.get();
            owner.set_gaps(vec![(649, row * 20)])?;
            wait(
                || owner.geometry().is_some(),
                "gap layout was not installed",
            )
            .await?;
            require(
                owner.anchor.get() == text_anchor,
                "image arrival moved text anchor",
            )?;
            let gap_flow = owner.flow().ok_or("gap flow missing")?;
            require(
                (owner.position(&gap_flow) - 670.25 * f64::from(row)).abs() < 0.001,
                "image spacing did not precede the retained row",
            )?;
            let gap_model = ui.get_article_tiles();
            let painted_rows = owner
                .painted
                .borrow()
                .as_ref()
                .ok_or("gap raster key missing")?
                .rows
                .clone();
            let gap_shift = f64::from(ui.get_article_scroll_shift());
            for (index, text_row) in painted_rows.enumerate() {
                let tile = gap_model.row_data(index).ok_or("gap tile missing")?;
                let expected = (gap_flow.top(text_row) as f64 - owner.position(&gap_flow))
                    / f64::from(last.dpi);
                require(
                    (f64::from(tile.y) - gap_shift - expected).abs() < 0.001,
                    "tile was not placed at its row",
                )?;
                require(
                    f64::from(tile.y.abs())
                        <= super::SCROLL_REBASE + f64::from(last.body_height) * 2.,
                    "tile used document-global float coordinates",
                )?;
            }
            verification::capture(&ui, &directory, "gap-text-anchor.png")?;
            // Within-image position scales with its gap, while the next text
            // row retains an exact independent source-cell position.
            owner.scroll_pixels(gap_flow.top(649) as f64 + f64::from(row) * 11.);
            require(
                (owner.anchor.get().within - 1.5).abs() < 0.001,
                "gap midpoint anchor lost",
            )?;
            let image_anchor = owner.anchor.get();
            owner.set_gaps(vec![(649, row * 40)])?;
            wait(
                || owner.geometry().is_some(),
                "resized gap was not installed",
            )
            .await?;
            require(
                owner.anchor.get() == image_anchor,
                "gap resize lost fractional image anchor",
            )?;
            let installed = owner.flow().ok_or("resized gap flow missing")?;
            require(
                installed.hit(owner.position(&installed)).is_none(),
                "image gap became a text cell",
            )?;
            let gap_position = owner.position(&installed);
            verification::key(&ui, Key::PageDown);
            let gap_step =
                (f64::from(last.body_height * last.dpi) - f64::from(row)).max(f64::from(row));
            require(
                (owner.position(&installed) - gap_position - gap_step).abs() < 0.01,
                "PageDown stalled inside the tall image gap",
            )?;
            require(
                owner.set_gaps(vec![(837, 1)]).is_err() && owner.flow() == Some(installed),
                "invalid gap changed installed geometry",
            )?;
            let gap = row * 2 + row / 2;
            owner.set_gaps(vec![(1, gap)])?;
            verification::key(&ui, Key::Home);
            let viewport = f64::from(last.body_height * last.dpi);
            let overlap_row = ((viewport - f64::from(gap)) / f64::from(row)).floor() as u32 - 1;
            let expected_top = f64::from(overlap_row * row + gap);
            verification::key(&ui, Key::PageDown);
            wait(
                || owner.geometry().is_some(),
                "image-aware PageDown did not reach the viewport",
            )
            .await?;
            let flow = owner.flow().ok_or("page flow missing")?;
            require(
                (owner.position(&flow) - expected_top).abs() < 0.01
                    && ui
                        .get_article_tiles()
                        .iter()
                        .any(|tile| (tile.y - ui.get_article_scroll_shift()).abs() < 0.001),
                "PageDown missed the last complete text row before the image-aware edge",
            )?;
            // The image gap leaves a partial row at the bottom; it is drawn
            // rather than left as a black band.
            let tiles = ui.get_article_tiles();
            let bottom = (0..tiles.row_count())
                .filter_map(|index| tiles.row_data(index))
                .map(|tile| tile.y - ui.get_article_scroll_shift() + tile.height)
                .fold(0f32, f32::max);
            require(
                (expected_top + viewport - f64::from(gap)) % f64::from(row) > 0.5
                    && bottom >= last.body_height - 0.01,
                "keyboard paging left the partial bottom row black",
            )?;
            verification::key(&ui, Key::PageUp);
            require(owner.row_anchor() == 0., "PageUp lost the overlap row")?;
            ui.invoke_article_scroll(-0.25 * last.line_height(), false);
            wait(
                || owner.geometry().is_some(),
                "fractional wheel did not update the viewport",
            )
            .await?;
            require(
                ui.get_article_tiles()
                    .row_data(0)
                    .is_some_and(|tile| tile.y - ui.get_article_scroll_shift() < 0.),
                "wheel scroll hid the partial leading row",
            )?;
            owner.set_gaps(Vec::new())?;
            verification::key(&ui, Key::End);
            wait(
                || owner.geometry().is_some(),
                "uniform layout was not restored",
            )
            .await?;

            let final_anchor = owner.row_anchor();
            let final_rows = owner
                .painted
                .borrow()
                .as_ref()
                .map(|p| [p.rows.start, p.rows.end]);
            let final_offset = ui.get_article_offset_y();
            ui.invoke_article_scroll(-1., false);
            owner.finish();
            require(
                !owner.timer.running()
                    && owner.row_cache.borrow().is_empty()
                    && ui.get_article_tiles().row_count() == 0
                    && !ui.get_article_active(),
                "closed article view retained timer or raster model",
            )?;
            let record = serde_json::json!({"gap_slots_only_not_image_decode":true,"gap_text_and_image_anchor":true,"gap_invalid_rejected":true,"local_tile_coordinates":true,"scope":"offline native viewport; toolkit events only; no station/HTTP/input owner acceptance", "rows":owner.rows.get(),"layout":format!("{last:?}"),"view":[ui.get_view_width(),ui.get_view_height()],"tile_text":tile_text,"line_height":last.line_height(),"offset_y":final_offset,"last_anchor":final_anchor,"visible_rows":final_rows,"tiles":model.row_count(),"last_row_pixel_mismatches":mismatches,"native_wheel_scrollbars":true,"width_only_resize_cancels_grab":true,"owned_timer_model_cleanup":true,"horizontal_column_anchor":true,"last_row_screen_origin":[target_x,target_y],"body_pixels":pixels,"raster_count":owner.raster_count.get(),"row_raster_count":owner.row_raster_count.get(),"retained_rows_reused":true,"fractional_scroll_reuses_raster":true,"zoom_resize_preserve_anchor":true});
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(directory.join("result.json"))
                .map_err(|e| e.to_string())?;
            serde_json::to_writer_pretty(&mut file, &record).map_err(|e| e.to_string())?;
            Ok(())
        },
    )
}
