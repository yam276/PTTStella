use super::*;
use pttstella::{
    connection::{Phase, View},
    filters,
    media::hover::Lease,
    navigation::Stamp,
    selection,
    settings::{ArticleMode, DisplaySettings},
};
use pttstella::{screen::Screen, selection::Selection};

fn view() -> View {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/fixtures/filters.json")).unwrap();
    let mut screen = Screen::new(80, 24).unwrap();
    screen.feed(&pttstella::encoding::encode(fixture["reading"].as_str().unwrap()).unwrap());
    View {
        site: pttstella::sites::Target::default(),
        mouse: pttstella::mouse::input::Snapshot::default(),
        output_pending: false,
        frame: screen.frame(),
        reading_notice: None,
        generation: 7,
        input_epoch: 0,
        input_pending: false,
        login_pending: false,
        login_guidance: pttstella::login::Guidance::Idle,
        account: None,
        draft_post_scope: None,
        draft_source: None,
        destination: pttstella::navigation_job::Progress::Idle,
        board_visit: None,
        phase: Phase::Connected,
        message: String::new(),
        received: 1,
        keep_alive: false,
        keep_alive_ready: false,
        keep_alive_sent: 0,
        keep_alive_failure: None,
    }
}

fn expected_merged_fixture(view: &View) -> pttstella::screen::Frame {
    let mut expected = view.frame.clone();
    // Independent fixture expectation: only row 7's five-letter ALICE repeats.
    for glyph in expected
        .glyphs
        .iter_mut()
        .filter(|g| g.row == 6 && (3..8).contains(&g.col))
    {
        glyph.text = " ".into();
        glyph.left = pttstella::screen::Style {
            fg: 0,
            ..Default::default()
        };
        glyph.right = glyph.left;
    }
    expected
}

#[test]
fn cached_history_is_an_acknowledged_filtered_projection_with_its_own_link_indices() {
    let mut state = SurfaceState::new(filters::Rules::default());
    let mut view = view();
    let mut screen = Screen::new(80, 24).unwrap();
    screen.feed(
        &super::super::probe::surface_sample(
            Some("inline_pages"),
            true,
            Some("http://127.0.0.1:1234"),
        )
        .unwrap(),
    );
    view.frame = screen.frame();
    let old = displayed(&mut state, &view);
    state.article_input(&view, b"\x1b[6~");
    screen.feed(&super::super::probe::inline_second_page(Some("http://127.0.0.1:1234")).unwrap());
    view.frame = screen.frame();
    state.update(&view);
    assert!(state.current(old, &view).is_none());
    let fresh = displayed(&mut state, &view);
    let cached = state.current(fresh, &view).unwrap();
    assert_eq!(cached.frame.rows, 47);
    assert_eq!(cached.article.as_ref().unwrap().first_line, 1);
    assert_eq!(cached.source_frame.as_ref().unwrap().rows, 24);
    let historical_link = cached.links.iter().position(|link| link.row == 2).unwrap();
    assert_eq!(
        state
            .copy_text(
                fresh,
                &super::super::protocol::CopyTarget::Link {
                    index: historical_link
                },
                &view
            )
            .unwrap(),
        "http://127.0.0.1:1234/colours.png"
    );
    assert!(
        state
            .select(fresh, 42, &Selection::Line { row: 0 }, &view)
            .unwrap()
            .text
            .starts_with("Inline image synthetic reading page")
    );
    assert_eq!(state.export_rows(fresh, Some(42), &view).unwrap(), 0..1);
    state
        .select(fresh, 43, &Selection::Line { row: 32 }, &view)
        .unwrap();
    assert_eq!(state.export_rows(fresh, Some(43), &view).unwrap(), 32..33);
    state.select(fresh, 44, &Selection::All, &view).unwrap();
    assert!(state.export_rows(fresh, Some(44), &view).is_err());
    state.replace_rules(filters::Rules::default());
    assert!(
        state
            .copy_text(
                fresh,
                &super::super::protocol::CopyTarget::Link {
                    index: historical_link
                },
                &view
            )
            .is_none()
    );
    let filtered = displayed(&mut state, &view);
    assert_eq!(
        state
            .current(filtered, &view)
            .unwrap()
            .article
            .as_ref()
            .unwrap()
            .first_line,
        24
    );
    assert!(state.set_raw_reading(true));
    let raw = displayed(&mut state, &view);
    let raw = state.current(raw, &view).unwrap();
    assert!(raw.article.is_none() && raw.source_frame.is_none());
    assert_eq!(raw.frame, view.frame);
}

#[test]
fn automatic_inline_images_follow_the_acknowledged_article_and_cancel_when_disabled() {
    use super::super::inline_images::{InlineImages, Target};
    let origin = Some("http://127.0.0.1:1234");
    let mut state = SurfaceState::new(filters::Rules::default());
    let mut view = view();
    let mut screen = Screen::new(80, 24).unwrap();
    screen.feed(&super::super::probe::surface_sample(Some("inline_pages"), true, origin).unwrap());
    view.frame = screen.frame();
    let first = displayed(&mut state, &view);
    let mut images = InlineImages::default();
    let paint = state.inline_page(first, view.stamp(), &view).unwrap();
    assert!(images.follow(paint).unwrap().is_none());
    assert!(!images.set_auto_expand(true));
    let opened = images.follow(paint).unwrap().unwrap();
    assert_eq!(opened.entries.len(), 2);
    assert!(images.follow(paint).unwrap().is_none());

    state.article_input(&view, b"\x1b[6~");
    screen.feed(&super::super::probe::inline_second_page(origin).unwrap());
    view.frame = screen.frame();
    state.update(&view);
    assert!(state.inline_page(first, view.stamp(), &view).is_none());
    let fresh = displayed(&mut state, &view);
    let paint = state.inline_page(fresh, view.stamp(), &view).unwrap();
    let followed = images.follow(paint).unwrap().unwrap();
    assert_eq!(followed.batch, opened.batch);
    assert_eq!(followed.entries.len(), 3);
    assert_eq!(followed.entries[0].key, opened.entries[0].key);
    assert!(images.set_auto_expand(false));
    assert!(images.batch().is_none());
    assert!(images.follow(paint).unwrap().is_none());
    assert!(images.open(paint, Target::All).unwrap().is_some());
    assert!(!images.set_auto_expand(false));
}

#[test]
fn retained_frame_cannot_authorize_interactions_during_an_output_batch() {
    let mut state = SurfaceState::new(filters::Rules::default());
    let mut view = view();
    let identity = displayed(&mut state, &view);
    hover(&mut state, identity, &view);
    state.select(identity, 5, &Selection::All, &view).unwrap();
    let lease = state.lease_output(identity, None, view.input_epoch);
    assert!(lease.check(&view).is_ok());
    // Direct worker/watch observation must revoke a write even before update().
    view.output_pending = true;
    assert!(lease.check(&view).is_err());
    assert!(!state.painted(&view));
    assert!(state.current(identity, &view).is_none());
    assert!(state.export_rows(identity, None, &view).is_err());
    assert!(!state.copied(identity, 5, &view));
    assert!(state.update(&view));
    let packet = state
        .queue(&view, false, &DisplaySettings::default())
        .unwrap();
    assert!(packet.output_pending && packet.input_pending);
    let expected = expected_merged_fixture(&view);
    assert_eq!(packet.source_frame.as_ref(), Some(&expected));
    assert_eq!(packet.frame.glyphs, expected.glyphs); // Retained body keeps its known ID grouping.
    assert!(!packet.frame.cursor_visible);
    assert!(packet.links.is_empty() && packet.hover.is_none());
    assert_eq!(packet.navigation.kind(), "unknown");
    state.acknowledge(identity).unwrap();
    assert!(!state.navigation_shown(view.stamp()));
    assert!(!state.browse_shown(view.generation, &view.context()));
    view.output_pending = false;
    view.frame.revision += 1;
    state.update(&view);
    let resumed = displayed(&mut state, &view);
    assert!(state.current(resumed, &view).is_some());
    assert!(state.export_rows(resumed, None, &view).is_ok());
    assert!(lease.check(&view).is_err());
}
fn displayed(state: &mut SurfaceState, view: &View) -> Identity {
    let identity = Identity::of(
        state
            .queue(view, false, &DisplaySettings::default())
            .unwrap(),
    );
    state.acknowledge(identity).unwrap();
    identity
}
#[test]
fn finding_requires_current_ack_epoch_and_filtered_cells_and_releases_on_foreign_scope() {
    use pttstella::article_find::Action;
    let mut view = view();
    let mut screen = Screen::new(80, 24).unwrap();
    screen.feed(&pttstella::replay::native_article_find_page().unwrap());
    view.frame = screen.frame();
    let rules = filters::Rules::default()
        .edit_policy("Blocked", "", filters::Policy::MaskRow, false)
        .unwrap();
    let mut state = SurfaceState::new(rules);
    let pending = Identity::of(
        state
            .queue(&view, false, &DisplaySettings::default())
            .unwrap(),
    );
    assert!(!state.find_action(pending, view.stamp(), 1, Action::Open, &view));
    state.acknowledge(pending).unwrap();
    assert!(state.find_action(pending, view.stamp(), 2, Action::Open, &view));
    assert!(state.find_action(
        pending,
        view.stamp(),
        3,
        Action::Edit {
            query: "中".into()
        },
        &view
    ));
    assert_eq!(state.find().reply(0).total, 3);
    let original = state.last_displayed().unwrap().frame.clone();
    let mut stale = view.stamp();
    stale.input_epoch += 1;
    assert!(!state.find_action(
        pending,
        stale,
        4,
        Action::Edit {
            query: "hidden".into()
        },
        &view
    ));
    let old_stamp = view.stamp();
    view.input_pending = true;
    state.update(&view);
    assert_eq!(state.find().reply(0).total, 0);
    assert!(!state.find_action(
        pending,
        view.stamp(),
        5,
        Action::Step { back: false },
        &view
    ));
    view.input_pending = false;
    view.input_epoch += 1;
    state.update(&view);
    let fresh = displayed(&mut state, &view);
    state.find_sync(&view);
    assert_eq!(state.find().reply(0).total, 3);
    assert_eq!(state.last_displayed().unwrap().frame, original);
    assert!(!state.find_action(pending, old_stamp, 6, Action::Step { back: false }, &view));
    assert!(state.find_action(fresh, view.stamp(), 7, Action::Step { back: false }, &view));
    view.phase = Phase::Disconnected;
    state.update(&view);
    assert!(!state.find().opened());
    assert_eq!(state.find().indexed_rows(), 0);
    assert!(!state.find_action(fresh, view.stamp(), 8, Action::Open, &view));
    view.phase = Phase::Connected;
    state.update(&view);
    let fresh = displayed(&mut state, &view);
    assert!(state.find_action(fresh, view.stamp(), 9, Action::Open, &view));
    assert!(state.find_action(
        fresh,
        view.stamp(),
        10,
        Action::Edit {
            query: "中".into()
        },
        &view
    ));
    view.generation += 1;
    state.update(&view);
    assert!(!state.find().opened());
    displayed(&mut state, &view);
    state.find_sync(&view);
    assert!(!state.find().opened());
    assert_eq!(state.find().indexed_rows(), 0);
}
#[test]
fn editor_colouring_consumes_only_the_acknowledged_rust_selection() {
    let mut current = view();
    current.frame =
        pttstella::editor_color::fixture::Editor::new(&["Ab中文", "下一行"], true, true, true)
            .frame();
    let mut state = SurfaceState::new(filters::Rules::default());
    let identity = displayed(&mut state, &current);
    let selection = Selection::Range {
        anchor: selection::Position { row: 0, col: 3 },
        focus: selection::Position { row: 1, col: 5 },
    };
    assert!(state.editor_selection(identity, 11, &current).is_none());
    state.select(identity, 11, &selection, &current).unwrap();
    let Selection::Range { anchor, focus } =
        state.editor_selection(identity, 11, &current).unwrap()
    else {
        panic!()
    };
    assert_eq!((anchor.row, anchor.col, focus.row, focus.col), (0, 2, 1, 5));
    assert!(state.editor_selection(identity, 12, &current).is_none());
    let mut intervened = current.clone();
    intervened.input_epoch += 1;
    assert!(state.editor_selection(identity, 11, &intervened).is_none());
    let mut reconnected = current.clone();
    reconnected.generation += 1;
    assert!(state.editor_selection(identity, 11, &reconnected).is_none());
    state.clear_selection(identity, 11);
    assert!(state.editor_selection(identity, 11, &current).is_none());
}
fn hover(state: &mut SurfaceState, identity: Identity, view: &View) {
    let link = state.current(identity, view).unwrap().links[0].clone();
    state.begin_hover(Lease {
        sequence: 8,
        stamp: view.stamp(),
        index: 0,
        link,
    });
}

#[test]
fn only_one_paint_can_be_in_flight_and_unknown_ack_preserves_the_waiter() {
    let mut state = SurfaceState::new(filters::Rules::default());
    let mut latest = view();
    let initial = Identity::of(
        state
            .queue(&latest, false, &DisplaySettings::default())
            .unwrap(),
    );
    assert!(!state.painted(&latest));
    for revision in [100, 101, 102] {
        latest.frame.revision = revision;
        state.update(&latest);
        assert!(
            state
                .queue(&latest, false, &DisplaySettings::default())
                .is_none()
        );
    }
    assert!(
        state
            .acknowledge(Identity {
                revision: 999,
                ..initial
            })
            .is_err()
    );
    assert!(state.has_in_flight());
    state.acknowledge(initial).unwrap();
    assert!(state.acknowledge(initial).is_err());
    let newest = Identity::of(
        state
            .queue(&latest, false, &DisplaySettings::default())
            .unwrap(),
    );
    assert_eq!(newest.revision, 102);
    state.acknowledge(newest).unwrap();
    assert!(state.painted(&latest));
    assert!(
        state
            .queue(&latest, false, &DisplaySettings::default())
            .is_none()
    );
}

#[test]
fn rule_changes_invalidate_selection_hover_copy_and_png_until_the_new_ack() {
    let mut state = SurfaceState::new(filters::Rules::default());
    let view = view();
    let old = displayed(&mut state, &view);
    hover(&mut state, old, &view);
    let text = state
        .select(old, 11, &Selection::Line { row: 5 }, &view)
        .unwrap();
    assert_eq!(text.rows, 5..6);
    assert!(state.copied(old, 11, &view));
    assert_eq!(state.export_rows(old, Some(11), &view).unwrap(), 5..6);
    state.replace_rules(filters::Rules::default().edit("Alice", "", false).unwrap());
    assert!(!state.clear_hover());
    assert!(!state.copied(old, 11, &view));
    assert!(state.export_rows(old, None, &view).is_err());
    let masked = displayed(&mut state, &view);
    assert_eq!(state.current(masked, &view).unwrap().masked_pushes, 2);
    assert!(state.select(masked, 12, &Selection::All, &view).is_some());
    assert!(state.reveal(masked, true, &view));
    assert!(!state.copied(masked, 12, &view));
    assert!(state.export_rows(masked, Some(12), &view).is_err());
    assert!(!state.reveal(old, false, &view));
    let revealed = displayed(&mut state, &view);
    assert!(state.current(revealed, &view).unwrap().revealed);
    assert_eq!(state.export_rows(revealed, None, &view).unwrap(), 0..24);
}

#[test]
fn row_masks_and_id_highlights_rebuild_cached_and_terminal_outputs() {
    use pttstella::{filters::Policy, settings::ArticleMode, text};
    for mode in [ArticleMode::Web, ArticleMode::Terminal] {
        let mut state = SurfaceState::new(filters::Rules::default());
        let view = view();
        let settings = DisplaySettings::default();
        state.set_article_mode(mode);
        let old = displayed(&mut state, &view);
        let rules = filters::Rules::default()
            .edit_policy("Alice", "", Policy::MaskRow, false)
            .unwrap()
            .edit_policy("Bob", "", Policy::Allow, false)
            .unwrap();
        state.replace_rules(rules);
        assert!(state.current(old, &view).is_none());
        let fresh = Identity::of(state.queue(&view, false, &settings).unwrap());
        state.acknowledge(fresh).unwrap();
        let packet = state.current(fresh, &view).unwrap();
        assert_eq!(
            packet
                .reply_author_words
                .iter()
                .map(|&i| packet.account_words[i].row)
                .collect::<Vec<_>>(),
            vec![7, 8]
        );
        for frame in [
            &packet.frame,
            packet.source_frame.as_ref().unwrap_or(&packet.frame),
        ] {
            assert_eq!(text::rows(frame).unwrap()[5].text, "█".repeat(80));
            assert_eq!(text::rows(frame).unwrap()[6].text, "█".repeat(80));
            assert!(
                frame
                    .glyphs
                    .iter()
                    .filter(|g| g.row == 8 && (3..6).contains(&g.col))
                    .all(|g| g.left.fg == 6 && g.left.bright)
            );
        }
        assert!(!packet.links.iter().any(|l| l.url.contains("hidden.png")));
        assert!(state.reveal(fresh, true, &view));
        let revealed = displayed(&mut state, &view);
        assert!(
            text::rows(&state.current(revealed, &view).unwrap().frame).unwrap()[5]
                .text
                .contains("Alice")
        );
    }
}

#[test]
fn session_frame_and_input_transitions_revoke_only_the_appropriate_interactions() {
    let mut state = SurfaceState::new(filters::Rules::default());
    let original = view();
    let identity = displayed(&mut state, &original);
    hover(&mut state, identity, &original);
    state
        .select(identity, 5, &Selection::All, &original)
        .unwrap();
    assert!(!state.cancel_hover(99));
    let mut input = original.clone();
    input.input_epoch += 1;
    assert!(state.update(&input)); // Hover cannot survive new input.
    assert!(!state.navigation_shown(input.stamp()));
    assert!(state.browse_shown(
        input.generation,
        &pttstella::navigation::analyze(&input.frame)
    ));
    let mut next = original.clone();
    next.frame.revision += 1;
    state.update(&next);
    assert!(!state.copied(identity, 5, &next));
    assert!(state.export_rows(identity, Some(5), &next).is_err());
    let next_id = displayed(&mut state, &next);
    hover(&mut state, next_id, &next);
    let mut session = next.clone();
    session.generation += 1;
    assert!(state.update(&session));
    assert!(state.current(next_id, &session).is_none());
    assert!(!state.browse_shown(
        session.generation,
        &pttstella::navigation::analyze(&session.frame)
    ));
}

#[test]
fn a_display_change_during_paint_retains_the_requested_redraw() {
    let mut state = SurfaceState::new(filters::Rules::default());
    let view = view();
    let old = Identity::of(
        state
            .queue(&view, false, &DisplaySettings::default())
            .unwrap(),
    );
    state.display_changed();
    assert!(state.dirty());
    state.acknowledge(old).unwrap();
    let settings = DisplaySettings {
        font_size: 18.0,
        baseline: 19.0,
        font_width: 100.0,
        ..Default::default()
    };
    let packet = state.queue(&view, false, &settings).unwrap();
    assert_eq!(packet.settings.font_size, 18.0);
    assert_eq!(packet.settings.baseline, 19.0);
}

#[test]
fn selection_clear_is_scoped_and_does_not_cancel_a_full_page_export() {
    let mut state = SurfaceState::new(filters::Rules::default());
    let view = view();
    let identity = displayed(&mut state, &view);
    state.select(identity, 11, &Selection::All, &view).unwrap();
    let selected = state.lease_output(identity, Some(11), view.input_epoch);
    state.clear_selection(identity, 10);
    assert!(selected.check(&view).is_ok());
    assert!(state.copied(identity, 11, &view));
    state.clear_selection(identity, 11);
    assert!(selected.check(&view).is_err());
    assert!(!state.copied(identity, 11, &view));
    state.select(identity, 12, &Selection::All, &view).unwrap();
    let full = state.lease_output(identity, None, view.input_epoch);
    state.clear_selection(identity, 12);
    assert!(full.check(&view).is_ok());
}

#[test]
fn mouse_press_consumes_the_acknowledged_mode_but_owned_release_can_cross_paints() {
    use pttstella::mouse::{
        Action, Button, Modifiers, Report,
        input::{Event, Lease, Route},
    };
    let mut view = view();
    let mut modes = pttstella::screen::Screen::new(80, 24).unwrap();
    modes.feed(b"\x1b[?1000;1006h");
    view.mouse.modes = modes.mouse_modes();
    view.mouse.route = Route::Station;
    view.mouse.ready = true;
    let event = Event {
        lease: Lease {
            stamp: view.stamp(),
            mode_epoch: view.mouse.modes.epoch(),
            policy_epoch: 0,
            transaction: 1,
        },
        report: Report {
            col: 4,
            row: 3,
            button: Button::Left,
            action: Action::Press,
            modifiers: Modifiers::default(),
        },
    };
    let mut state = SurfaceState::new(filters::Rules::default());
    assert!(!state.mouse_shown(&event));
    let sample = pttstella::mouse::input::Sample {
        lease: event.lease,
        sequence: 1,
        report: pttstella::mouse::input::SampleReport::Wheel(pttstella::mouse::WheelReport {
            col: 4,
            row: 3,
            direction: pttstella::mouse::WheelDirection::Up,
            modifiers: Modifiers::default(),
        }),
    };
    assert!(!state.mouse_sample_shown(&sample));
    displayed(&mut state, &view);
    assert!(state.mouse_shown(&event));
    assert!(state.mouse_sample_shown(&sample));
    let mut invalid = event;
    invalid.lease.mode_epoch += 1;
    assert!(!state.mouse_shown(&invalid));
    invalid = event;
    invalid.lease.policy_epoch += 1;
    assert!(!state.mouse_shown(&invalid));
    invalid = event;
    invalid.lease.stamp.input_epoch += 1;
    assert!(!state.mouse_shown(&invalid));
    let mut next = view.clone();
    next.input_epoch += 1;
    next.frame.revision += 1;
    state.update(&next);
    displayed(&mut state, &next);
    assert!(!state.mouse_shown(&event));
    assert!(!state.mouse_sample_shown(&sample));
    next.mouse.active = Some(event.lease);
    state.update(&next);
    displayed(&mut state, &next);
    assert!(state.mouse_sample_shown(&sample));
    let mut invalid_sample = sample;
    invalid_sample.lease.mode_epoch += 1;
    assert!(!state.mouse_sample_shown(&invalid_sample));
    next.output_pending = true;
    state.update(&next);
    displayed(&mut state, &next);
    assert!(!state.mouse_sample_shown(&sample));
    next.output_pending = false;
    let release = Event {
        report: Report {
            action: Action::Release,
            ..event.report
        },
        ..event
    };
    assert!(state.mouse_shown(&release)); // The Session still verifies this original lease.
    next.mouse.route = Route::Blocked;
    state.update(&next);
    displayed(&mut state, &next);
    let mut fresh = event;
    fresh.lease.stamp = next.stamp();
    assert!(!state.mouse_shown(&fresh));
}

#[test]
fn inline_expansion_requires_current_filtered_acknowledgement_and_input_epoch() {
    let mut state = SurfaceState::new(filters::Rules::default());
    let mut view = view();
    let id = displayed(&mut state, &view);
    assert!(state.inline_page(id, view.stamp(), &view).is_some());
    view.input_pending = true;
    assert!(state.inline_page(id, view.stamp(), &view).is_none());
    view.input_pending = false;
    view.phase = Phase::Disconnected;
    assert!(state.inline_page(id, view.stamp(), &view).is_none());
    view.phase = Phase::Connected;
    let old = view.stamp();
    view.input_epoch += 1;
    assert!(state.inline_page(id, old, &view).is_none());
    assert!(state.inline_page(id, view.stamp(), &view).is_none());
    state.update(&view);
    let id = displayed(&mut state, &view);
    state.replace_rules(filters::Rules::default());
    assert!(state.inline_page(id, view.stamp(), &view).is_none());
}

#[test]
fn context_copy_uses_acknowledged_filtered_text_and_exact_selection_request() {
    use super::super::protocol::CopyTarget;
    let mut state = SurfaceState::new(filters::Rules::default().edit("Alice", "", false).unwrap());
    let mut view = view();
    let identity = displayed(&mut state, &view);
    state
        .select(identity, 41, &Selection::Line { row: 5 }, &view)
        .unwrap();
    let selected = CopyTarget::Selection { request: 41 };
    let ansi = CopyTarget::SelectionAnsi { request: 41 };
    let colored = state.copy_text(identity, &ansi, &view).unwrap();
    assert!(colored.contains("\x1b["));
    assert!(!colored.contains("機密測試內容"));
    assert!(
        state
            .copy_text(identity, &CopyTarget::SelectionAnsi { request: 40 }, &view)
            .is_none()
    );
    assert!(
        !state
            .copy_text(identity, &selected, &view)
            .unwrap()
            .contains("機密測試內容")
    );
    assert!(
        state
            .copy_text(identity, &CopyTarget::Selection { request: 40 }, &view)
            .is_none()
    );
    assert_eq!(
        state
            .copy_text(identity, &CopyTarget::Link { index: 0 }, &view)
            .as_deref(),
        Some("https://example.com/visible.png")
    );
    assert!(
        state
            .copy_text(identity, &CopyTarget::Link { index: 1 }, &view)
            .is_none()
    );
    state.clear_selection(identity, 41);
    assert!(state.copy_text(identity, &ansi, &view).is_none());
    assert!(state.copy_text(identity, &selected, &view).is_none());
    view.frame.revision += 1;
    assert!(
        state
            .copy_text(identity, &CopyTarget::Link { index: 0 }, &view)
            .is_none()
    );
    view.frame.revision -= 1;
    state.replace_rules(filters::Rules::default());
    assert!(
        state
            .copy_text(identity, &CopyTarget::Link { index: 0 }, &view)
            .is_none()
    );
}

#[test]
fn terminal_mode_revokes_old_acks_and_inline_but_keeps_station_links() {
    use pttstella::{navigation::Intent, settings::ArticleMode};
    let mut state = SurfaceState::new(filters::Rules::default());
    let view = view();
    let old = displayed(&mut state, &view);
    assert!(state.inline_page(old, view.stamp(), &view).is_some());
    assert!(state.reading_context(&view).is_some());
    state.display_changed();
    let pending = Identity::of(
        state
            .queue(&view, false, &DisplaySettings::default())
            .unwrap(),
    );
    assert!(state.set_article_mode(ArticleMode::Terminal));
    state.acknowledge(pending).unwrap();
    assert!(state.current(old, &view).is_none());
    assert!(!state.navigation_shown(view.stamp()));
    assert!(state.inline_page(old, view.stamp(), &view).is_none());
    assert!(state.reading_move(&view, Intent::NextPage).is_none());
    let terminal = displayed(&mut state, &view);
    let paint = state.current(terminal, &view).unwrap();
    assert_eq!(paint.frame, expected_merged_fixture(&view));
    assert!(paint.article.is_none() && paint.source_frame.is_none());
    assert!(!paint.links.is_empty());
    assert!(state.navigation_shown(view.stamp()));
    assert!(state.inline_identity(&view).is_none());
    assert!(state.set_article_mode(ArticleMode::Web));
    let web = displayed(&mut state, &view);
    assert!(state.inline_page(web, view.stamp(), &view).is_some());
    assert!(state.reading_context(&view).is_some());
    assert!(state.current(old, &view).is_none());
}

#[test]
fn leaving_web_reading_restores_station_grid_for_every_list_and_menu() {
    let fixtures: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/fixtures/navigation.json")).unwrap();
    for name in ["list", "boards", "main_menu", "mail", "archive"] {
        let mut state = SurfaceState::new(filters::Rules::default());
        let mut view = view();
        let reading = displayed(&mut state, &view);
        assert!(state.current(reading, &view).unwrap().article.is_some());
        let mut screen = Screen::new(80, 24).unwrap();
        screen.feed(&pttstella::encoding::encode(fixtures[name].as_str().unwrap()).unwrap());
        let revision = view.frame.revision;
        view.frame = screen.frame();
        view.frame.revision += revision + 1;
        state.update(&view);
        let id = displayed(&mut state, &view);
        let shown = state.current(id, &view).unwrap();
        assert!(
            shown.article.is_none() && shown.source_frame.is_none(),
            "{name}"
        );
        assert_eq!(shown.frame, view.frame);
    }
}

#[test]
fn account_word_actions_revalidate_snapshot_and_preserve_existing_notes() {
    let rules = filters::Rules::default()
        .edit_policy("Alice", "keep note", filters::Policy::Allow, false)
        .unwrap();
    let mut state = SurfaceState::new(rules);
    let mut view = view();
    let identity = displayed(&mut state, &view);
    for policy in [
        filters::Policy::Mask,
        filters::Policy::MaskRow,
        filters::Policy::Allow,
    ] {
        let rules = state
            .account_rule(identity, view.stamp(), (5, 4), policy, false, &view)
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                rules.entries[0].id.as_str(),
                rules.entries[0].note.as_str(),
                rules.entries[0].policy
            ),
            ("Alice", "keep note", policy)
        );
    }
    assert!(
        state
            .account_rule(
                identity,
                view.stamp(),
                (6, 4),
                filters::Policy::Mask,
                false,
                &view
            )
            .is_none()
    ); // merged ID
    assert!(
        state
            .account_rule(
                identity,
                view.stamp(),
                (500, 4),
                filters::Policy::Mask,
                false,
                &view
            )
            .is_none()
    );
    view.input_epoch += 1;
    assert!(
        state
            .account_rule(
                identity,
                view.stamp(),
                (5, 4),
                filters::Policy::Mask,
                false,
                &view
            )
            .is_none()
    );
}

#[test]
fn reply_author_targets_only_expose_visible_recognized_id_words() {
    for mode in [ArticleMode::Web, ArticleMode::Terminal] {
        let mut state = SurfaceState::new(filters::Rules::default());
        state.set_article_mode(mode);
        let view = view();
        let identity = displayed(&mut state, &view);
        let paint = state.current(identity, &view).unwrap();
        let authors: Vec<_> = paint
            .reply_author_words
            .iter()
            .map(|&index| {
                let word = &paint.account_words[index];
                (word.row, word.start, word.end, word.id.as_str())
            })
            .collect();
        assert_eq!(
            authors,
            vec![(5, 3, 8, "Alice"), (7, 3, 9, "Alice2"), (8, 3, 6, "Bob")]
        );
        // A merged ID, quoted reply, truncated reply and body words are not authors.
        assert!(paint.reply_rows.contains(&6));
        let encoded = serde_json::to_value(paint).unwrap();
        assert_eq!(encoded["reply_author_words"].as_array().unwrap().len(), 3);
    }
}

#[test]
fn reply_highlight_reprojects_the_same_expanded_batch_without_requeuing_images() {
    use super::super::inline_images::{InlineImages, Target};
    let mut state = SurfaceState::new(filters::Rules::default());
    let mut view = view();
    let mut identity = displayed(&mut state, &view);
    let mut images = InlineImages::default();
    let first = images
        .open(state.current(identity, &view).unwrap(), Target::All)
        .unwrap()
        .unwrap();
    let entries: Vec<_> = first
        .entries
        .iter()
        .map(|e| (e.index, e.row, e.key))
        .collect();
    assert_eq!(entries.len(), 2);
    for row in [Some(5), Some(8), None] {
        let old = identity;
        let lease = state.lease_output(old, None, view.input_epoch);
        assert!(state.focus_reply(old, view.stamp(), row, &view));
        assert!(state.current(old, &view).is_none());
        assert!(lease.check(&view).is_err());
        identity = displayed(&mut state, &view);
        let paint = state.current(identity, &view).unwrap();
        let next = images.follow(paint).unwrap().unwrap();
        assert_eq!(next.batch, first.batch);
        assert_eq!(next.article_id, first.article_id);
        assert_eq!(
            next.entries
                .iter()
                .map(|e| (e.index, e.row, e.key))
                .collect::<Vec<_>>(),
            entries
        );
        assert!(images.follow(paint).unwrap().is_none());
    }
    // A real session change still revokes the retained batch and its downloads.
    view.generation += 1;
    assert!(images.observe(&view));
    assert!(!images.active());
}

#[test]
fn reply_focus_toggles_without_persisting_or_losing_article_history_and_revokes_outputs() {
    for mode in [ArticleMode::Web, ArticleMode::Terminal] {
        let mut state = SurfaceState::new(filters::Rules::default());
        state.set_article_mode(mode);
        let mut view = view();
        let original = displayed(&mut state, &view);
        let baseline = state.current(original, &view).unwrap().frame.clone();
        let article = state
            .current(original, &view)
            .unwrap()
            .article
            .as_ref()
            .map(|a| a.id);
        let lease = state.lease_output(original, None, view.input_epoch);
        assert!(state.focus_reply(original, view.stamp(), Some(6), &view)); // merged ID still has Rust identity
        assert!(state.current(original, &view).is_none());
        assert!(lease.check(&view).is_err());
        let focused = displayed(&mut state, &view);
        let paint = state.current(focused, &view).unwrap();
        assert_eq!(paint.article.as_ref().map(|a| a.id), article);
        assert_eq!(
            pttstella::text::rows(&paint.frame).unwrap()[7].text,
            pttstella::text::rows(&baseline).unwrap()[7].text
        );
        assert!(paint.account_words.iter().any(|w| w.row == 7));
        assert!(paint.links.iter().any(|l| l.url.contains("visible.png")));
        assert!(
            paint
                .frame
                .glyphs
                .iter()
                .filter(|g| g.row == 5)
                .all(|g| g.left.bg == 4)
        );
        if let Some(source) = &paint.source_frame {
            assert!(
                source
                    .glyphs
                    .iter()
                    .filter(|g| g.row == 5)
                    .all(|g| g.left.bg == 4)
            );
            assert_eq!(
                pttstella::text::rows(source).unwrap()[7].text,
                pttstella::text::rows(&baseline).unwrap()[7].text
            );
        }
        assert!(state.rules().entries.is_empty());
        assert!(!state.focus_reply(original, view.stamp(), Some(5), &view));
        assert!(state.focus_reply(focused, view.stamp(), Some(5), &view));
        let restored = displayed(&mut state, &view);
        assert_eq!(state.current(restored, &view).unwrap().frame, baseline);
        assert!(state.focus_reply(restored, view.stamp(), Some(8), &view));
        let focused = displayed(&mut state, &view);
        assert!(state.focus_reply(focused, view.stamp(), None, &view));
        let restored = displayed(&mut state, &view);
        assert!(state.focus_reply(restored, view.stamp(), Some(5), &view));
        view.generation += 1;
        state.update(&view);
        let fresh = displayed(&mut state, &view);
        assert!(state.current(fresh, &view).unwrap().reply_focus.is_none());
    }
}

#[test]
fn focused_id_survives_contiguous_pages_but_not_a_new_article_segment() {
    let mut state = SurfaceState::new(filters::Rules::default());
    let mut view = view();
    let original = displayed(&mut state, &view);
    assert!(state.focus_reply(original, view.stamp(), Some(5), &view));
    let focused = displayed(&mut state, &view);
    let article = state
        .current(focused, &view)
        .unwrap()
        .article
        .as_ref()
        .unwrap()
        .id;
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/fixtures/filters.json")).unwrap();
    let mut screen = Screen::new(80, 24).unwrap();
    state.article_input(&view, b"\x1b[6~");
    // The first chunk of an encoded page can be unrecognizable while the
    // cache still owns its page turn. It must not retire the focused account.
    view.frame.revision += 50;
    view.frame.glyphs[0].unmapped = true;
    view.input_epoch += 1;
    assert!(matches!(
        view.context(),
        pttstella::navigation::Context::Unknown { .. }
    ));
    state.update(&view);
    let intermediate = displayed(&mut state, &view);
    let partial = state.current(intermediate, &view).unwrap();
    assert_eq!(partial.article.as_ref().unwrap().id, article);
    assert_eq!(partial.reply_focus.as_deref(), Some("Alice"));
    assert_eq!(intermediate.presentation, focused.presentation);
    screen.feed(
        &pttstella::encoding::encode(
            &fixture["reading"]
                .as_str()
                .unwrap()
                .replace("24~46", "47~69"),
        )
        .unwrap(),
    );
    view.frame = screen.frame();
    view.frame.revision += 100;
    state.update(&view);
    let next = displayed(&mut state, &view);
    let paint = state.current(next, &view).unwrap();
    assert_eq!(paint.article.as_ref().unwrap().id, article);
    assert_eq!(paint.reply_focus.as_deref(), Some("Alice"));
    assert_eq!(paint.frame.rows, 47);
    let rows = pttstella::text::rows(&paint.frame).unwrap();
    assert_ne!(rows[7].text, "█".repeat(80));
    assert_eq!(rows[7].text, rows[30].text);
    for row in [5, 28] {
        assert!(
            paint
                .frame
                .glyphs
                .iter()
                .filter(|g| g.row == row)
                .all(|g| g.left.bg == 4)
        );
    }
    state.clear_article();
    state.display_changed();
    let fresh = displayed(&mut state, &view);
    assert!(state.current(fresh, &view).unwrap().reply_focus.is_none());
}

#[test]
fn raw_reading_switch_revokes_cached_selection_links_and_delayed_ack() {
    let mut state = SurfaceState::new(filters::Rules::default());
    let view = view();
    let old = displayed(&mut state, &view);
    state.select(old, 77, &Selection::All, &view).unwrap();
    hover(&mut state, old, &view);
    state.display_changed();
    let pending = Identity::of(
        state
            .queue(&view, false, &DisplaySettings::default())
            .unwrap(),
    );
    assert!(state.set_raw_reading(true));
    assert!(state.current(old, &view).is_none());
    assert!(!state.navigation_shown(view.stamp()));
    assert!(!state.clear_hover());
    state.acknowledge(pending).unwrap();
    assert!(state.current(pending, &view).is_none());
    assert!(state.export_rows(pending, Some(77), &view).is_err());
    let raw = displayed(&mut state, &view);
    assert!(state.current(raw, &view).unwrap().article.is_none());
    assert!(state.set_raw_reading(false));
    assert!(state.current(raw, &view).is_none());
    let fresh = displayed(&mut state, &view);
    assert!(state.current(fresh, &view).unwrap().article.is_some());
}

#[test]
fn clearing_reply_focus_cannot_reuse_the_old_presentation() {
    let mut state = SurfaceState::new(filters::Rules::default());
    let view = view();
    let old = displayed(&mut state, &view);
    assert!(state.focus_reply(old, view.stamp(), Some(5), &view));
    let focused = displayed(&mut state, &view);
    state.select(focused, 78, &Selection::All, &view).unwrap();
    let lease = state.lease_output(focused, Some(78), view.input_epoch);
    state.clear_article();
    state.display_changed();
    assert!(lease.check(&view).is_err());
    assert!(state.current(focused, &view).is_none());
    let restored = displayed(&mut state, &view);
    assert_ne!(focused.presentation, restored.presentation);
    assert!(state.current(focused, &view).is_none());
    assert!(
        state
            .current(restored, &view)
            .unwrap()
            .reply_focus
            .is_none()
    );
}

#[test]
fn reading_modes_lengths_and_account_policies_keep_text_links_and_exports_consistent() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/fixtures/filters.json")).unwrap();
    for mode in [ArticleMode::Web, ArticleMode::Terminal] {
        for last in [16, 23] {
            for policy in [
                None,
                Some(filters::Policy::Mask),
                Some(filters::Policy::MaskRow),
                Some(filters::Policy::Allow),
            ] {
                let mut rules = filters::Rules::default();
                if let Some(policy) = policy {
                    rules = rules.edit_policy("Alice", "", policy, false).unwrap();
                }
                let mut state = SurfaceState::new(rules);
                state.set_article_mode(mode);
                let mut view = view();
                let mut screen = Screen::new(80, 24).unwrap();
                screen.feed(
                    &pttstella::encoding::encode(
                        &fixture["reading"]
                            .as_str()
                            .unwrap()
                            .replace("24~46", &format!("1~{last}")),
                    )
                    .unwrap(),
                );
                view.frame = screen.frame();
                let identity = displayed(&mut state, &view);
                let paint = state.current(identity, &view).unwrap();
                let rows = pttstella::text::rows(&paint.frame).unwrap();
                assert_eq!(rows.len(), 24);
                assert_eq!(paint.frame.cols, 80);
                assert_eq!(paint.article.is_some(), mode == ArticleMode::Web);
                let blocked = matches!(
                    policy,
                    Some(filters::Policy::Mask | filters::Policy::MaskRow)
                );
                let expected = if blocked {
                    vec!["https://example.com/visible.png"]
                } else {
                    vec![
                        "https://example.com/hidden.png",
                        "https://example.com/visible.png",
                    ]
                };
                assert_eq!(
                    paint
                        .links
                        .iter()
                        .map(|l| l.url.as_str())
                        .collect::<Vec<_>>(),
                    expected
                );
                assert_eq!(paint.image_links.len(), expected.len());
                let visible = paint
                    .links
                    .iter()
                    .position(|l| l.url.ends_with("/visible.png"))
                    .unwrap();
                assert_eq!(
                    state
                        .copy_text(
                            identity,
                            &super::super::protocol::CopyTarget::Link { index: visible },
                            &view
                        )
                        .unwrap(),
                    "https://example.com/visible.png"
                );
                assert!(state.select(identity, 79, &Selection::All, &view).is_some());
                assert_eq!(state.export_rows(identity, Some(79), &view).unwrap(), 0..24);
                assert!(state.reveal(identity, true, &view));
                assert!(state.current(identity, &view).is_none());
                let revealed = displayed(&mut state, &view);
                let paint = state.current(revealed, &view).unwrap();
                assert_eq!(paint.links.len(), 2);
                assert!(pttstella::text::rows(&paint.frame).is_some());
            }
        }
    }
}

#[test]
fn full_article_loading_does_not_require_ack_preserves_cancelled_data_and_never_runs_in_terminal_mode()
 {
    let mut state = SurfaceState::new(filters::Rules::default());
    let mut view = view();
    let mut source = Screen::new(80, 24).unwrap();
    source.feed(
        &super::super::probe::surface_sample(
            Some("inline_pages"),
            true,
            Some("http://127.0.0.1:1234"),
        )
        .unwrap(),
    );
    view.frame = source.frame();
    let packet = state
        .queue(&view, false, &DisplaySettings::default())
        .unwrap()
        .clone();
    let id = packet.article.as_ref().unwrap().id;
    assert_eq!(
        state.next_full_page(&view),
        Some(pttstella::navigation::Intent::NextPage)
    );
    // One network request remains outstanding even if its old UI frame is ACKed.
    assert!(
        state
            .acknowledge(Identity {
                presentation: packet.presentation,
                generation: packet.generation,
                revision: packet.frame.revision
            })
            .is_ok()
    );
    assert!(state.next_full_page(&view).is_none());
    assert!(!state.full_load_action(view.generation, id + 1, false, &view));
    assert!(state.full_load_action(view.generation, id, false, &view));
    let outstanding = state.full_load_deadline();
    assert!(outstanding.is_some());
    assert!(state.full_load_action(view.generation, id, true, &view));
    assert!(state.next_full_page(&view).is_none());
    assert_eq!(state.full_load_deadline(), outstanding);
    assert!(state.full_load_action(view.generation, id, false, &view));
    let current = displayed(&mut state, &view);
    assert_eq!(
        state
            .current(current, &view)
            .unwrap()
            .article
            .as_ref()
            .unwrap()
            .load,
        Some(super::super::article_cache::LoadState::Cancelled)
    );
    assert!(state.next_full_page(&view).is_none());
    assert!(state.set_article_mode(ArticleMode::Terminal));
    displayed(&mut state, &view);
    assert!(state.last_displayed().unwrap().article.is_none());
    assert!(!state.full_load_active());
    assert!(state.full_load_deadline().is_none());
    assert!(state.next_full_page(&view).is_none());
    assert!(!state.full_load_action(view.generation, id, true, &view));
}

#[test]
fn clamped_short_article_retains_its_tail_and_opens_the_acknowledged_historical_link() {
    let mut state = SurfaceState::new(filters::Rules::default());
    let mut view = view();
    let mut screen = Screen::new(80, 24).unwrap();
    screen.feed(
        &super::super::probe::short_overlap_page(false, Some("http://127.0.0.1:1234")).unwrap(),
    );
    view.frame = screen.frame();
    let old = displayed(&mut state, &view);
    assert!(state.next_full_page(&view).is_some());
    state.article_input(&view, b"\x1b[6~");
    screen.feed(
        &super::super::probe::short_overlap_page(true, Some("http://127.0.0.1:1234")).unwrap(),
    );
    view.frame = screen.frame();
    state.update(&view);
    assert!(state.current(old, &view).is_none());
    let fresh = displayed(&mut state, &view);
    let paint = state.current(fresh, &view).unwrap();
    let article = paint.article.as_ref().unwrap();
    assert_eq!(
        (article.first_line, article.last_line, article.end),
        (1, 32, true)
    );
    let text = pttstella::text::rows(&paint.frame).unwrap();
    assert!(text[23].text.starts_with("Synthetic signature:"));
    assert!(text[31].text.starts_with("Last synthetic reply"));
    let index = paint
        .links
        .iter()
        .position(|link| link.url == "https://example.com/pttstella")
        .unwrap();
    assert_eq!(paint.links[index].row, 1);
    // The OpenLink consumer resolves from this ACK, not from station-page indices.
    assert_eq!(
        state.current(fresh, &view).unwrap().links[index].url,
        "https://example.com/pttstella"
    );
    assert!(
        !pttstella::links::detect(&view.frame)
            .iter()
            .any(|link| link.url == "https://example.com/pttstella")
    );
}

#[test]
fn preload_ingests_all_pages_while_the_first_paint_ack_is_withheld() {
    let mut state = SurfaceState::new(filters::Rules::default());
    let mut view = view();
    let mut source = Screen::new(80, 24).unwrap();
    source.feed(&super::super::probe::long_load_page(1, Some("http://127.0.0.1:1234")).unwrap());
    view.frame = source.frame();
    let old = state
        .queue(&view, false, &DisplaySettings::default())
        .unwrap()
        .clone();
    let id = old.article.as_ref().unwrap().id;
    let permit = state.authorize_reading(view.stamp(), id).unwrap();
    for page in 2..=38 {
        assert_eq!(state.reading_scope(), Some(permit));
        assert_eq!(
            state.next_full_page(&view),
            Some(pttstella::navigation::Intent::NextPage)
        );
        assert!(state.next_full_page(&view).is_none());
        state.article_input(&view, b"\x1b[6~");
        source.feed(
            &super::super::probe::long_load_page(page, Some("http://127.0.0.1:1234")).unwrap(),
        );
        view.frame = source.frame();
        state.update(&view);
        assert!(state.has_in_flight());
        assert!(
            state
                .queue(&view, false, &DisplaySettings::default())
                .is_none()
        );
    }
    assert_eq!(
        state.reading_progress(),
        Some((
            id,
            1,
            837,
            Some(super::super::article_cache::LoadState::Complete)
        ))
    );
    assert!(state.next_full_page(&view).is_none());
    let old_identity = Identity {
        presentation: old.presentation,
        generation: old.generation,
        revision: old.frame.revision,
    };
    state.acknowledge(old_identity).unwrap();
    assert!(state.current(old_identity, &view).is_none());
    let final_packet = state
        .queue(&view, false, &DisplaySettings::default())
        .unwrap();
    let rows = pttstella::text::rows(&final_packet.frame).unwrap();
    assert!(rows[0].text.starts_with("Full article synthetic line 0001"));
    assert!(
        rows[836]
            .text
            .starts_with("Full article synthetic line 0837")
    );
    assert_eq!(final_packet.article.as_ref().unwrap().last_line, 837);
}

#[test]
fn preload_cancel_late_page_and_article_switch_revoke_old_scope_without_waiting_for_ack() {
    let mut state = SurfaceState::new(filters::Rules::default());
    let mut view = view();
    let mut source = Screen::new(80, 24).unwrap();
    source.feed(&super::super::probe::long_load_page(1, Some("http://127.0.0.1:1234")).unwrap());
    view.frame = source.frame();
    let old = state
        .queue(&view, false, &DisplaySettings::default())
        .unwrap()
        .clone();
    let id = old.article.as_ref().unwrap().id;
    let stamp = view.stamp();
    assert!(state.next_full_page(&view).is_some());
    state.article_input(&view, b"\x1b[6~");
    assert!(state.full_load_action(view.generation, id, false, &view));
    source.feed(&super::super::probe::long_load_page(2, Some("http://127.0.0.1:1234")).unwrap());
    view.frame = source.frame();
    state.update(&view);
    assert_eq!(
        state.reading_progress(),
        Some((
            id,
            1,
            45,
            Some(super::super::article_cache::LoadState::Cancelled)
        ))
    );
    assert!(state.next_full_page(&view).is_none());
    state.article_input(&view, b"q");
    assert!(state.reading_scope().is_none());
    assert!(state.authorize_reading(stamp, id).is_none());
    view.generation += 1;
    let mut fresh = Screen::new(80, 24).unwrap();
    fresh.feed(&super::super::probe::long_load_page(1, Some("http://127.0.0.1:1234")).unwrap());
    view.frame = fresh.frame();
    state.update(&view);
    let new_id = state.reading_progress().unwrap().0;
    assert_ne!(new_id, id);
    assert_eq!(state.reading_progress().unwrap().2, 23);
    assert!(state.authorize_reading(stamp, id).is_none());
    assert!(!state.full_load_action(view.generation, id, true, &view));
    state
        .acknowledge(Identity {
            presentation: old.presentation,
            generation: old.generation,
            revision: old.frame.revision,
        })
        .unwrap();
    let new_packet = state
        .queue(&view, false, &DisplaySettings::default())
        .unwrap()
        .clone();
    assert_eq!(new_packet.article.as_ref().unwrap().last_line, 23);
    assert!(state.authorize_reading(view.stamp(), new_id).is_some());
    state.set_article_mode(ArticleMode::Terminal);
    assert!(state.reading_scope().is_none());
    assert!(state.next_full_page(&view).is_none());
}

#[test]
fn author_actions_use_acknowledged_list_fields_and_reject_stale_or_hidden_authors() {
    let mut view = view();
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/fixtures/navigation.json")).unwrap();
    let mut screen = Screen::new(80, 24).unwrap();
    screen.feed(&pttstella::encoding::encode(fixture["list"].as_str().unwrap()).unwrap());
    view.frame = screen.frame();
    let mut state = SurfaceState::new(filters::Rules::default());
    let identity = displayed(&mut state, &view);
    for col in [17, 21, 29] {
        for policy in [
            filters::Policy::Mask,
            filters::Policy::MaskRow,
            filters::Policy::Allow,
        ] {
            let rules = state
                .account_rule(identity, view.stamp(), (3, col), policy, false, &view)
                .unwrap()
                .unwrap();
            assert_eq!(
                (rules.entries[0].id.as_str(), rules.entries[0].policy),
                ("alice", policy)
            );
        }
    }
    for (row, col) in [(2, 17), (3, 16), (3, 30), (23, 17)] {
        assert!(
            state
                .account_rule(
                    identity,
                    view.stamp(),
                    (row, col),
                    filters::Policy::Mask,
                    false,
                    &view
                )
                .is_none()
        );
    }
    assert!(!state.focus_reply(identity, view.stamp(), Some(3), &view));
    view.input_epoch += 1;
    assert!(
        state
            .account_rule(
                identity,
                view.stamp(),
                (3, 17),
                filters::Policy::Mask,
                false,
                &view
            )
            .is_none()
    );
    let rules = filters::Rules::default()
        .edit_policy("alice", "", filters::Policy::MaskRow, false)
        .unwrap();
    let mut state = SurfaceState::new(rules);
    let identity = displayed(&mut state, &view);
    assert!(
        state
            .account_rule(
                identity,
                view.stamp(),
                (3, 17),
                filters::Policy::Allow,
                false,
                &view
            )
            .is_none()
    );
}

#[test]
fn context_removal_requires_matching_rule_current_visible_word_and_successful_save() {
    for policy in [filters::Policy::Mask, filters::Policy::Allow] {
        let rules = filters::Rules::default()
            .edit_policy("Alice", "keep", policy, false)
            .unwrap();
        let mut state = SurfaceState::new(rules.clone());
        let view = view();
        let original = displayed(&mut state, &view);
        assert_eq!(
            state
                .current(original, &view)
                .unwrap()
                .account_words
                .iter()
                .find(|w| w.row == 5 && w.id == "Alice")
                .unwrap()
                .policy,
            Some(policy)
        );
        let mismatch = if policy == filters::Policy::Allow {
            filters::Policy::Mask
        } else {
            filters::Policy::Allow
        };
        assert!(
            state
                .account_rule(original, view.stamp(), (5, 3), mismatch, true, &view)
                .is_none()
        );
        let removed = state
            .account_rule(original, view.stamp(), (5, 3), policy, true, &view)
            .unwrap()
            .unwrap();
        assert!(removed.entries.is_empty());
        assert_eq!(state.rules(), &rules); // draft/failed persistence cannot change effective rules
        state.replace_rules(removed);
        assert!(
            state
                .account_rule(original, view.stamp(), (5, 3), policy, true, &view)
                .is_none()
        );
        let fresh = displayed(&mut state, &view);
        assert!(
            state
                .account_rule(fresh, view.stamp(), (5, 3), policy, true, &view)
                .is_none()
        );
    }
}

#[test]
fn adjacent_article_requires_enabled_current_local_cache_and_a_real_retained_edge() {
    let mut state = SurfaceState::new(filters::Rules::default());
    let mut view = view();
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/fixtures/filters.json")).unwrap();
    let mut screen = Screen::new(80, 24).unwrap();
    screen.feed(
        &pttstella::encoding::encode(
            &fixture["reading"]
                .as_str()
                .unwrap()
                .replace("24~46", "1~23"),
        )
        .unwrap(),
    );
    view.frame = screen.frame();
    displayed(&mut state, &view);
    assert!(!state.adjacent_article_allowed(view.stamp(), false, &view));
    state.set_article_boundary_navigation(true);
    displayed(&mut state, &view);
    assert!(!state.adjacent_article_allowed(view.stamp(), false, &view)); // active preload
    state.stop_full_load();
    displayed(&mut state, &view);
    assert!(state.adjacent_article_allowed(view.stamp(), false, &view));
    assert!(!state.adjacent_article_allowed(view.stamp(), true, &view));
    let old = view.stamp();
    view.input_epoch += 1;
    assert!(!state.adjacent_article_allowed(old, false, &view));
    view.input_pending = true;
    assert!(!state.adjacent_article_allowed(view.stamp(), false, &view));
    view.input_pending = false;
    state.set_article_mode(ArticleMode::Terminal);
    displayed(&mut state, &view);
    assert!(!state.adjacent_article_allowed(view.stamp(), false, &view));
}

#[test]
fn adjacent_switch_cannot_recapture_the_queued_old_article() {
    let mut state = SurfaceState::new(filters::Rules::default());
    let mut old = view();
    let mut terminal = Screen::new(80, 24).unwrap();
    terminal.feed(
        &super::super::probe::surface_sample(
            Some("inline_pages"),
            true,
            Some("http://127.0.0.1:1234"),
        )
        .unwrap(),
    );
    old.frame = terminal.frame();
    let identity = displayed(&mut state, &old);
    let article = state
        .current(identity, &old)
        .unwrap()
        .article
        .as_ref()
        .unwrap()
        .id;
    state.article_navigation(
        pttstella::navigation::Intent::AdjacentArticle { down: true },
        &old,
    );
    // The command is queued; the connection has not published its pending view yet.
    state.update(&old);
    let identity = displayed(&mut state, &old);
    assert!(state.current(identity, &old).unwrap().article.is_none());
    let mut next = old.clone();
    next.input_epoch += 1;
    terminal.feed(b"\x1b[1;1HA different synthetic article\x1b[24;80H");
    next.frame = terminal.frame();
    state.update(&next);
    let identity = displayed(&mut state, &next);
    let reading = state
        .current(identity, &next)
        .unwrap()
        .article
        .as_ref()
        .unwrap();
    assert_ne!(reading.id, article);
    assert_eq!(
        reading.load,
        Some(super::super::article_cache::LoadState::Loading)
    );
    terminal.feed(&super::super::probe::inline_second_page(Some("http://127.0.0.1:1234")).unwrap());
    next.frame = terminal.frame();
    state.update(&next);
    let identity = displayed(&mut state, &next);
    let reading = state
        .current(identity, &next)
        .unwrap()
        .article
        .as_ref()
        .unwrap();
    assert!(reading.end);
    assert_eq!(
        reading.load,
        Some(super::super::article_cache::LoadState::Complete)
    );
}

fn refresh_fixture() -> (SurfaceState, View, Screen) {
    let mut state = SurfaceState::new(filters::Rules::default());
    let mut view = view();
    let mut source = Screen::new(80, 24).unwrap();
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/fixtures/article-open.json")).unwrap();
    source.feed(
        &pttstella::encoding::encode(
            &fixture["screens"]["reading"]
                .as_str()
                .unwrap()
                .replace("1/3 頁 (33%)", "1/1 頁 (100%)"),
        )
        .unwrap(),
    );
    view.frame = source.frame();
    displayed(&mut state, &view);
    (state, view, source)
}
#[test]
fn refresh_holds_the_acknowledged_article_until_verified_reentry_and_cancels_on_switch() {
    use pttstella::article_target::ArticleTarget;
    use pttstella::navigation_job::{Destination, Progress};
    let mut state = SurfaceState::new(filters::Rules::default());
    let mut view = view();
    let mut source = Screen::new(80, 24).unwrap();
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/fixtures/article-open.json")).unwrap();
    source.feed(
        &pttstella::encoding::encode(
            &fixture["screens"]["reading"]
                .as_str()
                .unwrap()
                .replace("1/3 頁 (33%)", "1/1 頁 (100%)"),
        )
        .unwrap(),
    );
    view.frame = source.frame();
    let original = displayed(&mut state, &view);
    let id = state.reading_progress().unwrap().0;
    assert!(state.updates_status().unwrap().available);
    assert!(!state.updates_action(6, id, true));
    assert!(state.updates_action(7, id, true));
    assert!(matches!(
        state.next_update(&view),
        Some(Destination::Refresh { .. })
    ));
    let stamp = view.stamp();
    view.destination = Progress::Active {
        serial: 1,
        operation: stamp,
        target: Destination::Board {
            board: pttstella::board_navigation::BoardName::parse("Stella").unwrap(),
        },
    };
    state.update(&view);
    assert!(state.updates_holding());
    source.feed(b"\x1b[2J\x1b[Hsynthetic intermediate query");
    view.frame = source.frame();
    view.input_epoch += 1;
    state.update(&view);
    assert!(state.queue(&view, false, &Default::default()).is_none());
    assert_eq!(
        state.last_displayed().unwrap().article.as_ref().unwrap().id,
        id
    );
    source.feed(
        &pttstella::encoding::encode(
            &fixture["screens"]["reading"]
                .as_str()
                .unwrap()
                .replace("1/3 頁 (33%)", "1/1 頁 (100%)"),
        )
        .unwrap(),
    );
    view.frame = source.frame();
    view.destination = Progress::Reached {
        serial: 1,
        operation: stamp,
        target: Destination::Article(ArticleTarget::new("Stella", "00000101").unwrap()),
    };
    state.update(&view);
    assert!(!state.updates_holding());
    let refreshed = displayed(&mut state, &view);
    assert_ne!(refreshed, original);
    assert_eq!(state.reading_progress().unwrap().0, id);
    assert!(state.updates_status().unwrap().enabled);
    assert!(!state.updates_status().unwrap().busy);
    state.article_input(&view, b"\x1b[D");
    assert!(state.updates_status().is_none());
    assert!(!state.updates_action(7, id, true));
    assert!(state.next_update(&view).is_none());
}

#[test]
fn cancelling_reentry_preserves_local_reading_until_explicit_station_restore_or_scope_change() {
    use pttstella::navigation_job::{Destination, Progress};
    for action in [
        "cancel",
        "background",
        "failed",
        "foreign_done",
        "generation",
        "raw",
        "rules",
        "terminal",
    ] {
        let (mut state, mut view, mut source) = refresh_fixture();
        let frozen = Identity::of(state.last_displayed().unwrap());
        assert!(state.retained_reading_identity(&view).is_none());
        let before = state.reading_progress();
        let id = before.unwrap().0;
        assert!(state.updates_action(7, id, true));
        assert!(state.next_update(&view).is_some());
        let operation = view.stamp();
        view.destination = Progress::Active {
            serial: 1,
            operation,
            target: Destination::Board {
                board: pttstella::board_navigation::BoardName::parse("Stella").unwrap(),
            },
        };
        source.feed(
            &pttstella::encoding::encode(
                "\x1b[2J\x1b[24;1H\x1b[37;44m 請按任意鍵繼續 \x1b[0m\x1b[24;80H",
            )
            .unwrap(),
        );
        view.frame = source.frame();
        view.input_epoch += 1;
        state.update(&view);
        assert_eq!(state.retained_reading_identity(&view), Some(frozen));
        let mut owned_input = view.clone();
        owned_input.mouse.policy_epoch += 1;
        assert_eq!(state.retained_reading_identity(&owned_input), Some(frozen));
        assert!(state.current(frozen, &view).is_none());
        // Fresh policy/session changes revoke frozen metadata even before the
        // reducer observes them. No old index can escape into another scope.
        for change in ["generation", "disconnect", "route", "login"] {
            let mut fresh = view.clone();
            match change {
                "generation" => fresh.generation += 1,
                "disconnect" => fresh.phase = Phase::Disconnected,
                "route" => fresh.mouse.route = pttstella::mouse::input::Route::Station,
                "login" => fresh.login_pending = true,
                _ => unreachable!(),
            }
            assert!(
                state.retained_reading_identity(&fresh).is_none(),
                "{change}"
            );
        }
        match action {
            "cancel" => assert!(state.updates_action(7, id, false)),
            "background" => state.pause_updates(),
            "failed" => state.fail_updates(),
            "foreign_done" => {
                view.destination = Progress::Reached {
                    serial: 2,
                    operation: Stamp {
                        input_epoch: operation.input_epoch + 1,
                        ..operation
                    },
                    target: Destination::Article(
                        pttstella::article_target::ArticleTarget::new("Stella", "00000102")
                            .unwrap(),
                    ),
                }
            }
            "generation" => view.generation += 1,
            "raw" => state.article_input(&view, b"Q"),
            "rules" => state.replace_rules(state.rules().clone()),
            "terminal" => {
                state.set_article_mode(ArticleMode::Terminal);
            }
            _ => unreachable!(),
        }
        state.update(&view);
        if ["generation", "raw", "rules", "terminal"].contains(&action) {
            assert!(state.reading_progress().is_none());
            assert!(state.retained_reading_identity(&view).is_none());
            continue;
        }
        assert_eq!(state.retained_reading_identity(&view), Some(frozen));
        assert_eq!(state.reading_progress(), before, "{action}");
        assert!(
            !state.navigation_shown(operation),
            "stale relative Back must be rejected before clearing the projection"
        );
        assert!(!state.browse_shown(view.generation, &view.context()));
        for key in ["ArrowLeft", "ArrowRight", "Enter", "Backspace"] {
            let key = pttstella::vim::Key {
                key: key.into(),
                code: String::new(),
                ctrl: false,
                alt: false,
                shift: false,
                repeat: false,
            };
            assert!(state.retained_relative_key(&key));
            assert!(!state.retained_relative_key(&pttstella::vim::Key { ctrl: true, ..key }));
        }
        assert!(!state.retained_relative_key(&pttstella::vim::Key {
            key: "q".into(),
            code: "KeyQ".into(),
            ctrl: false,
            alt: false,
            shift: false,
            repeat: false
        }));
        let status = state.updates_status().unwrap();
        assert!(status.recovery);
        assert!(!status.available && !status.enabled && !status.busy);
        assert!(state.queue(&view, false, &Default::default()).is_none());
        assert!(
            state
                .reading_move(&view, pttstella::navigation::Intent::First)
                .is_some()
        );
        assert!(state.next_full_page(&view).is_none());
        assert!(state.next_update(&view).is_none());
        assert_eq!(state.cancelled_update(), Some(operation));
        assert!(state.cancelled_update().is_none());
        assert!(!state.restore_station(8, id));
        assert!(!state.restore_station(7, id + 1));
        assert!(state.restore_station(7, id));
        assert!(state.retained_reading_identity(&view).is_none());
        state.update(&view);
        assert!(state.reading_progress().is_none());
        let actual = displayed(&mut state, &view);
        assert!(state.current(actual, &view).unwrap().article.is_none());
    }
}

#[test]
fn current_bookmark_requires_complete_ack_and_owns_verified_identity_until_cancel() {
    use pttstella::{
        article_target::ArticleTarget,
        navigation_job::{Destination, Progress},
    };
    let (mut state, mut view, _) = refresh_fixture();
    let id = state.reading_progress().unwrap().0;
    let bad = Stamp {
        revision: view.frame.revision + 1,
        ..view.stamp()
    };
    assert!(state.bookmark_current(bad, id, &view).is_err());
    assert!(state.bookmark_current(view.stamp(), id + 1, &view).is_err());
    // A past update failure cannot poison a newly authorized capture.
    state.fail_updates();
    assert!(state.updates_status().unwrap().failed);
    let (snapshot, target) = state.bookmark_current(view.stamp(), id, &view).unwrap();
    assert!(matches!(target, Destination::Refresh { .. }));
    assert!(!state.updates_status().unwrap().failed);
    let capture = super::super::bookmarks::Acquisition::new(10, view.stamp(), snapshot);
    assert!(capture.resolve(&view, false).is_none());
    let operation = view.stamp();
    view.destination = Progress::Reached {
        serial: 3,
        operation: bad,
        target: Destination::Article(ArticleTarget::new("Other", "00000101").unwrap()),
    };
    assert!(capture.resolve(&view, false).is_none());
    view.destination = Progress::Reached {
        serial: 4,
        operation,
        target: Destination::Article(ArticleTarget::new("Stella", "00000101").unwrap()),
    };
    assert_eq!(
        capture
            .resolve(&view, false)
            .unwrap()
            .unwrap()
            .board()
            .as_str(),
        "Stella"
    );
    assert!(capture.resolve(&view, true).unwrap().is_err());
    view.generation += 1;
    assert!(capture.resolve(&view, false).unwrap().is_err());
}

#[test]
fn padded_author_header_keeps_refresh_board_and_exact_reentry_text() {
    let (_, mut view, mut source) = refresh_fixture();
    source.feed(
        &pttstella::encoding::encode(
            "\x1b[1;1H\x1b[2K 作者 Sample (合成) 看板 Stella\x1b[24;80H\x1b[?25l",
        )
        .unwrap(),
    );
    view.frame = source.frame();
    let mut state = SurfaceState::new(filters::Rules::default());
    displayed(&mut state, &view);
    let id = state.reading_progress().unwrap().0;
    let (_, destination) = state.bookmark_current(view.stamp(), id, &view).unwrap();
    let pttstella::navigation_job::Destination::Refresh {
        board: Some(board),
        head,
    } = destination
    else {
        panic!("standard padded author header must preserve its board");
    };
    assert_eq!(board.as_str(), "Stella");
    assert!(
        head[0].starts_with(" 作者 Sample"),
        "reentry still compares the exact original text"
    );
}

#[test]
fn headerless_complete_article_can_pin_a_bookmark_without_guessing_its_board() {
    let (_, mut view, mut source) = refresh_fixture();
    let mut state = SurfaceState::new(filters::Rules::default());
    source.feed(&pttstella::encoding::encode("\x1b[1;1H\x1b[0m\x1b[2K第一行 ANSI 圖\x1b[2;1H\x1b[2K第二行圖\x1b[3;1H\x1b[2K第三行圖\x1b[24;80H\x1b[?25l").unwrap());
    view.frame = source.frame();
    displayed(&mut state, &view);
    let id = state.reading_progress().unwrap().0;
    let (snapshot, destination) = state.bookmark_current(view.stamp(), id, &view).unwrap();
    assert!(matches!(
        destination,
        pttstella::navigation_job::Destination::Refresh { board: None, .. }
    ));
    assert_eq!(
        snapshot.title(),
        "",
        "do not label an art row as the article title"
    );
    let frame = snapshot.frame();
    assert!(
        pttstella::text::rows(&frame).unwrap()[0]
            .text
            .starts_with("第一行 ANSI 圖")
    );
}

#[test]
fn list_bookmark_waits_for_owned_reached_complete_cache_ack_and_foreground_gate() {
    use super::super::article_cache::LoadState;
    use super::super::bookmarks::FromList;
    use pttstella::{
        article_target::ArticleTarget,
        navigation_job::{Destination, Progress},
    };
    let (_, mut view, _) = refresh_fixture();
    let operation = view.stamp();
    let scope = (view.generation, 21, 0);
    let mut capture = FromList::new(12, operation);
    assert!(capture.observe(&view, None, None, None).is_none());
    view.destination = Progress::Reached {
        serial: 1,
        operation,
        target: Destination::Article(ArticleTarget::new("Stella", "00000101").unwrap()),
    };
    assert!(
        capture
            .observe(
                &view,
                Some(scope),
                Some((21, 1, 23, Some(LoadState::Loading))),
                Some(scope)
            )
            .is_none()
    );
    let (id, target) = capture
        .observe(
            &view,
            Some(scope),
            Some((21, 1, 45, Some(LoadState::Complete))),
            Some(scope),
        )
        .unwrap()
        .unwrap();
    assert_eq!(id, 21);
    assert_eq!(target.aid().as_str(), "00000101");
    for failure in [
        "gate",
        "scope",
        "load",
        "generation",
        "operation",
        "missing",
        "cancel",
        "progress",
    ] {
        let mut view = view.clone();
        let mut capture = FromList::new(12, operation);
        assert!(
            capture
                .observe(
                    &view,
                    Some(scope),
                    Some((21, 1, 23, Some(LoadState::Loading))),
                    Some(scope)
                )
                .is_none()
        );
        let mut next_scope = Some(scope);
        let mut gate = Some(scope);
        let mut progress = Some((21, 1, 45, Some(LoadState::Complete)));
        match failure {
            "gate" => gate = None,
            "scope" => next_scope = Some((view.generation, 22, 0)),
            "load" => progress = Some((21, 1, 23, Some(LoadState::Cancelled))),
            "generation" => view.generation += 1,
            "operation" => {
                view.destination = Progress::Active {
                    serial: 2,
                    operation: Stamp {
                        input_epoch: operation.input_epoch + 1,
                        ..operation
                    },
                    target: Destination::Board {
                        board: pttstella::board_navigation::BoardName::parse("Other").unwrap(),
                    },
                }
            }
            "missing" => next_scope = None,
            "cancel" => capture.fail(),
            "progress" => progress = Some((22, 1, 45, Some(LoadState::Complete))),
            _ => unreachable!(),
        }
        assert!(
            capture
                .observe(&view, next_scope, progress, gate)
                .unwrap()
                .is_err(),
            "{failure}"
        );
    }
}

#[test]
fn reply_roles_do_not_change_filtered_frames_export_or_merged_ids_and_reset_with_session() {
    for policy in [
        filters::Policy::Mask,
        filters::Policy::MaskRow,
        filters::Policy::Allow,
    ] {
        let rules = filters::Rules::default()
            .edit_policy("Alice", "", policy, false)
            .unwrap();
        let mut state = SurfaceState::new(rules.clone());
        let mut v = view();
        v.account = Some("Alice".into());
        let identity = displayed(&mut state, &v);
        let paint = state.current(identity, &v).unwrap();
        let filtered = filters::project(&v.frame, &rules, false);
        let mut frame = filtered.frame;
        filters::merge_push_ids(&mut frame, &filters::pushes(&v.frame));
        assert_eq!(paint.source_frame.as_ref().unwrap(), &frame);
        let expected_rows = if policy == filters::Policy::MaskRow {
            vec![]
        } else {
            vec![5, 6]
        };
        assert_eq!(paint.reply_navigation.mine_rows, expected_rows);
        assert!(
            paint.reply_navigation.author.is_none(),
            "middle page header is not original article metadata"
        );
        assert_eq!(state.rules(), &rules);
        v.generation += 1;
        v.account = None;
        state.update(&v);
        let fresh = displayed(&mut state, &v);
        assert!(
            state
                .current(fresh, &v)
                .unwrap()
                .reply_navigation
                .mine_rows
                .is_empty()
        );
    }
}

#[test]
fn native_row_windows_use_the_final_merged_projection_and_reject_old_policy() {
    let mut state = SurfaceState::new(filters::Rules::default());
    let mut v = view();
    let identity = displayed(&mut state, &v);
    let source = state
        .article_source(&v, &DisplaySettings::default())
        .unwrap();
    let tile = state.article_window(&source, 6..7).unwrap();
    let expected = expected_merged_fixture(&v);
    assert_eq!(
        selection::extract(&tile.paint.frame, &Selection::Line { row: 0 })
            .unwrap()
            .text,
        selection::extract(&expected, &Selection::Line { row: 6 })
            .unwrap()
            .text
    );
    assert_eq!(
        tile.body_rows,
        state.current(identity, &v).unwrap().frame.rows - 1
    );
    assert!(
        tile.paint
            .frame
            .glyphs
            .iter()
            .filter(|g| g.row == 0 && (3..8).contains(&g.col))
            .all(|g| g.text == " ")
    );
    state.replace_rules(filters::Rules::default().edit("Alice", "", false).unwrap());
    assert!(state.article_window(&source, 6..7).is_none());
    displayed(&mut state, &v);
    let masked = state
        .article_source(&v, &DisplaySettings::default())
        .unwrap();
    let tile = state.article_window(&masked, 6..7).unwrap();
    assert!(
        !selection::extract(&tile.paint.frame, &Selection::Line { row: 0 })
            .unwrap()
            .text
            .contains("ALICE")
    );
    v.generation += 1;
    state.update(&v);
    assert!(state.article_window(&masked, 6..7).is_none());
}
