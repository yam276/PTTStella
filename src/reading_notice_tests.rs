use super::*;
use crate::{encoding, navigation, screen::Screen};

const FAKE: &str = "▲此頁內容會依閱讀者不同,原文未必有您的資料";
const MOVE: &str = "▲此頁內容含移位碼,可能會顯示偽造的系統訊息";

/// A synthetic 80x24 reader page: `body` rows, then a pmore footer whose
/// detail part is either a range report or a pmore warning.
fn page(body: &[String], summary: &str, detail: &str) -> Frame {
    let mut text = String::from("\x1b[0m\x1b[2J");
    for (row, line) in body.iter().enumerate() {
        text.push_str(&format!("\x1b[{};1H{line}", row + 1));
    }
    text.push_str(&format!(
        "\x1b[24;1H\x1b[0;34;46m {summary} \x1b[0;31;47m{detail}\x1b[0m\x1b[24;80H"
    ));
    let mut screen = Screen::new(80, 24).unwrap();
    screen.feed(&encoding::encode(&text).unwrap());
    screen.frame()
}
fn lines(range: std::ops::RangeInclusive<usize>) -> Vec<String> {
    range.map(|n| format!("本文第 {n} 行")).collect()
}
fn warning(body: &[String], page_text: &str, percent: u8, warning: &str) -> Frame {
    page(
        body,
        &format!("瀏覽 第 {page_text} 頁 ({percent:>3}%)"),
        &format!("\x1b[1;37;41m {warning} "),
    )
}
fn normal(body: &[String], page_text: &str, percent: u8, first: usize, last: usize) -> Frame {
    page(
        body,
        &format!("瀏覽 第 {page_text} 頁 ({percent:>3}%)"),
        &format!(" 目前顯示: 第 {first:02}~{last:02} 行 \x1b[30;47m(h)說明 (←)離開 "),
    )
}

#[test]
fn notice_takes_only_the_two_pmore_warnings_on_a_reader_footer() {
    let body = lines(45..=67);
    for text in [FAKE, MOVE] {
        let frame = warning(&body, "3/5", 40, text);
        assert!(matches!(
            navigation::analyze(&frame),
            navigation::Context::Unknown { .. }
        ));
        assert_eq!(
            notice(&frame),
            Some(Notice {
                page: 3,
                pages: Some(5),
                percent: 40
            })
        );
    }
    assert_eq!(
        notice(&warning(&body, "3", 40, FAKE)),
        Some(Notice {
            page: 3,
            pages: None,
            percent: 40
        })
    );
    // A range report, an unknown or partial warning, impossible pages and a
    // cursor left in the body are not notice pages.
    assert_eq!(notice(&normal(&body, "3/5", 40, 45, 67)), None);
    assert_eq!(
        notice(&warning(&body, "3/5", 40, "▲此頁內容會依閱讀者不同")),
        None
    );
    assert_eq!(notice(&warning(&body, "6/5", 40, FAKE)), None);
    assert_eq!(notice(&warning(&body, "0/5", 40, FAKE)), None);
    let mut moved = warning(&body, "3/5", 40, FAKE);
    moved.cursor = (0, 0);
    assert_eq!(notice(&moved), None);
    let mut plain = warning(&body, "3/5", 40, FAKE);
    for glyph in plain.glyphs.iter_mut().filter(|g| g.row == 23) {
        glyph.left = Style::default();
        glyph.right = Style::default();
    }
    assert_eq!(notice(&plain), None);
}

#[test]
fn steps_are_the_exact_pmore_redraw_home_and_page_down_keys() {
    for (bytes, expected) in [
        (b"\x0c\x0c".as_slice(), Some(Step::Redraw)),
        (b"\x1b[H", Some(Step::Home)),
        (b"g", Some(Step::Home)),
        (b"\x1b[6~", Some(Step::PageDown)),
        (b" ", Some(Step::PageDown)),
        (b"\x1b[5~", None),
        (b"\x1b[6~\x1b[6~", None),
        (b"\x1b[B", None),
    ] {
        assert_eq!(step(bytes), expected, "{bytes:?}");
    }
}

#[test]
fn page_down_starts_at_the_previous_last_line_when_the_shared_row_matches() {
    let before = normal(&lines(23..=45), "2/5", 30, 23, 45);
    assert_eq!(
        navigation::analyze(&before),
        navigation::Context::ArticleReading {
            first_line: 23,
            last_line: 45,
            percent: 30
        }
    );
    let after = warning(&lines(45..=67), "3/5", 40, FAKE);
    let previous = Before::Reading(&before, (23, 45, 30));
    assert_eq!(
        range(previous, Some(Step::PageDown), &after),
        Some((45, 67, 40))
    );
    // pmore numbers the page from its middle line; a different page number,
    // shifted rows (a capped move) or another step do not admit the range.
    assert_eq!(
        range(
            previous,
            Some(Step::PageDown),
            &warning(&lines(45..=67), "4/5", 40, FAKE)
        ),
        None
    );
    let capped = warning(&lines(43..=65), "3/5", 40, FAKE);
    assert_eq!(range(previous, Some(Step::PageDown), &capped), None);
    assert_eq!(range(previous, None, &after), None);
    let end = Before::Reading(&before, (23, 45, 100));
    assert_eq!(range(end, Some(Step::PageDown), &after), None);
    // The next notice page chains from the inferred one.
    let next = warning(&lines(67..=89), "4/5", 60, FAKE);
    assert_eq!(
        range(
            Before::Reading(&after, (45, 67, 40)),
            Some(Step::PageDown),
            &next
        ),
        Some((67, 89, 60))
    );
}

#[test]
fn wrapped_rows_move_the_shared_line_and_shorten_the_range() {
    // Line 44 wraps onto two rows, so line 45 starts one row lower and the
    // page shows 22 lines; the next page starts at line 45 with its tail.
    let mut body = lines(24..=44);
    body[20] = format!("{}\x1b[0;1;37m\\\x1b[0m", "長".repeat(39) + " ");
    body.push("續行".into());
    body.push("本文第 45 行".into());
    let before = normal(&body, "2/5", 30, 24, 45);
    let mut after = vec!["本文第 45 行".to_string()];
    after.extend(lines(46..=67));
    let after = warning(&after, "3/5", 40, FAKE);
    assert_eq!(
        range(
            Before::Reading(&before, (24, 45, 30)),
            Some(Step::PageDown),
            &after
        ),
        Some((45, 67, 40))
    );
    let mut wrapped = lines(45..=66);
    wrapped[3] = format!("{}\x1b[0;1;37m\\\x1b[0m", "長".repeat(39) + " ");
    wrapped.insert(4, "續行".into());
    let wrapped = warning(&wrapped, "3/5", 40, FAKE);
    assert_eq!(
        range(
            Before::Reading(&before, (24, 45, 30)),
            Some(Step::PageDown),
            &wrapped
        ),
        Some((45, 66, 40))
    );
}

#[test]
fn home_and_opening_from_a_list_start_at_line_one_on_page_one_only() {
    let first = warning(&lines(1..=23), "1/5", 10, FAKE);
    let before = normal(&lines(45..=67), "3/5", 40, 45, 67);
    for before in [Before::List, Before::Reading(&before, (45, 67, 40))] {
        assert_eq!(range(before, Some(Step::Home), &first), Some((1, 23, 10)));
    }
    assert_eq!(range(Before::List, None, &first), Some((1, 23, 10)));
    assert_eq!(
        range(
            Before::List,
            None,
            &warning(&lines(23..=45), "2/5", 30, FAKE)
        ),
        None
    );
    // A short article ends at its last written row.
    let short = warning(&lines(1..=9), "1/1", 100, FAKE);
    assert_eq!(range(Before::List, None, &short), Some((1, 9, 100)));
}

#[test]
fn a_redraw_keeps_the_range_only_for_the_same_rows() {
    let shown = warning(&lines(45..=67), "3/5", 40, FAKE);
    let previous = Before::Reading(&shown, (45, 67, 40));
    for step in [None, Some(Step::Redraw)] {
        assert_eq!(range(previous, step, &shown), Some((45, 67, 40)));
        assert_eq!(
            range(previous, step, &warning(&lines(46..=68), "3/5", 40, FAKE)),
            None
        );
    }
}

/// The same synthetic pages drawn on one screen, so revisions advance.
fn draw(screen: &mut Screen, frame: &Frame) -> Frame {
    let mut text = String::from("\x1b[0m\x1b[2J");
    for row in 0..24 {
        text.push_str(&format!("\x1b[{};1H", row + 1));
        for glyph in frame.glyphs.iter().filter(|g| g.row == row) {
            let style = |s: Style| {
                format!(
                    "\x1b[0;{}{};{}m",
                    if s.bright { "1;" } else { "" },
                    30 + s.fg,
                    40 + s.bg
                )
            };
            text.push_str(&format!(
                "\x1b[{};{}H{}{}",
                row + 1,
                glyph.col + 1,
                style(glyph.left),
                glyph.text
            ));
        }
    }
    text.push_str(&format!(
        "\x1b[0m\x1b[{};{}H",
        frame.cursor.1 + 1,
        frame.cursor.0 + 1
    ));
    screen.feed(&encoding::encode(&text).unwrap());
    screen.frame()
}
fn partial(screen: &mut Screen, rows: &[String]) -> Frame {
    let mut text = String::new();
    for (row, line) in rows.iter().enumerate() {
        text.push_str(&format!("\x1b[{};1H\x1b[0m{line}\x1b[K", row + 1));
    }
    text.push_str("\x1b[24;80H");
    screen.feed(&encoding::encode(&text).unwrap());
    screen.frame()
}
fn observe(trail: &mut Trail, generation: u64, frame: &Frame) -> Option<(usize, usize, u8)> {
    trail
        .observe(generation, frame)
        .map(|r| (r.first_line, r.last_line, r.percent))
}

#[test]
fn trail_places_notice_pages_opened_from_a_list_and_paged_through_partial_redraws() {
    let mut screen = Screen::new(80, 24).unwrap();
    let mut trail = Trail::default();
    let mut list = Screen::new(80, 24).unwrap();
    list.feed(
        &encoding::encode(
            serde_json::from_str::<serde_json::Value>(include_str!(
                "../tests/fixtures/navigation.json"
            ))
            .unwrap()["list"]
                .as_str()
                .unwrap(),
        )
        .unwrap(),
    );
    let list = draw(&mut screen, &list.frame());
    assert!(matches!(
        navigation::analyze(&list),
        navigation::Context::ArticleList { .. }
    ));
    assert_eq!(observe(&mut trail, 1, &list), None);
    trail.sent(1, b"\r");
    screen.feed(b"\x1b[2J");
    assert_eq!(observe(&mut trail, 1, &screen.frame()), None);
    let first = draw(&mut screen, &warning(&lines(1..=23), "1/5", 10, FAKE));
    assert_eq!(observe(&mut trail, 1, &first), Some((1, 23, 10)));
    // The same revision answers from the trail; a new session forgets it.
    assert_eq!(observe(&mut trail, 1, &first), Some((1, 23, 10)));
    let resolved = trail.observe(1, &first);
    assert_eq!(
        context(navigation::analyze(&first), resolved, 1, &first),
        navigation::Context::ArticleReading {
            first_line: 1,
            last_line: 23,
            percent: 10
        }
    );
    assert!(matches!(
        context(navigation::analyze(&first), resolved, 2, &first),
        navigation::Context::Unknown { .. }
    ));
    trail.sent(1, b"\x1b[6~");
    // New rows drawn under the old notice footer are not the next page yet.
    let drawing = partial(&mut screen, &lines(23..=30));
    assert_eq!(observe(&mut trail, 1, &drawing), None);
    let second = draw(&mut screen, &warning(&lines(23..=45), "2/5", 30, FAKE));
    assert_eq!(observe(&mut trail, 1, &second), Some((23, 45, 30)));
    // A keep-alive redraw keeps the range.
    trail.sent(1, b"\x0c\x0c");
    let again = draw(&mut screen, &second);
    assert_eq!(observe(&mut trail, 1, &again), Some((23, 45, 30)));
    trail.sent(1, b"\x1b[6~");
    let third = draw(&mut screen, &normal(&lines(45..=67), "3/5", 40, 45, 67));
    assert_eq!(observe(&mut trail, 1, &third), None);
    assert_eq!(trail.generation, 1);
    assert!(trail.anchor.is_some());
}

#[test]
fn trail_waits_under_the_old_range_and_refuses_unknown_keys_or_sessions() {
    let mut screen = Screen::new(80, 24).unwrap();
    let mut trail = Trail::default();
    let before = draw(&mut screen, &normal(&lines(23..=45), "2/5", 30, 23, 45));
    assert_eq!(observe(&mut trail, 1, &before), None);
    trail.sent(1, b"\x1b[6~");
    // A partial redraw under the old range report does not replace the anchor.
    let drawing = partial(&mut screen, &lines(45..=50));
    assert!(matches!(
        navigation::analyze(&drawing),
        navigation::Context::ArticleReading { first_line: 23, .. }
    ));
    assert_eq!(observe(&mut trail, 1, &drawing), None);
    let after = draw(&mut screen, &warning(&lines(45..=67), "3/5", 40, FAKE));
    assert_eq!(observe(&mut trail, 1, &after), Some((45, 67, 40)));

    for (keys, generation) in [
        (b"\x1b[B".as_slice(), 1),
        (b"\x1b[6~\x1b[6~", 1),
        (b"\x1b[6~", 2),
    ] {
        let mut trail = Trail::default();
        let mut screen = Screen::new(80, 24).unwrap();
        let before = draw(&mut screen, &normal(&lines(23..=45), "2/5", 30, 23, 45));
        assert_eq!(observe(&mut trail, 1, &before), None);
        trail.sent(1, keys);
        let after = draw(&mut screen, &warning(&lines(45..=67), "3/5", 40, FAKE));
        assert_eq!(observe(&mut trail, generation, &after), None, "{keys:?}");
    }
}

#[test]
fn a_page_down_stopped_at_the_last_page_start_is_placed_only_by_one_unique_overlap() {
    let before = normal(&lines(23..=45), "2/3", 90, 23, 45);
    let previous = Before::Reading(&before, (23, 45, 90));
    // 48 lines: pmore stops at line 26, the start of the full last page.
    let end = warning(&lines(26..=48), "3/3", 100, FAKE);
    assert_eq!(
        range(previous, Some(Step::PageDown), &end),
        Some((26, 48, 100))
    );
    // Only the end can be a stopped move; before it the rows must start at 45.
    let early = warning(&lines(26..=48), "3/3", 95, FAKE);
    assert_eq!(range(previous, Some(Step::PageDown), &early), None);
    // A short end page after an exact move still starts at the shared line.
    let short = warning(&lines(45..=50), "3/3", 100, FAKE);
    assert_eq!(
        range(previous, Some(Step::PageDown), &short),
        Some((45, 50, 100))
    );
    // Rows unrelated to the previous page fit no move.
    let other = warning(&lines(100..=122), "3/3", 100, FAKE);
    assert_eq!(range(previous, Some(Step::PageDown), &other), None);
    // Rows that repeat across the whole overlap fit every move, so the start
    // is not guessed.
    let repeated = |range: std::ops::RangeInclusive<usize>| {
        range
            .map(|n| {
                if n >= 20 {
                    "重複".to_owned()
                } else {
                    format!("本文第 {n} 行")
                }
            })
            .collect::<Vec<_>>()
    };
    let before = normal(&repeated(23..=45), "2/3", 90, 23, 45);
    let end = warning(&repeated(26..=48), "3/3", 100, FAKE);
    assert_eq!(
        range(
            Before::Reading(&before, (23, 45, 90)),
            Some(Step::PageDown),
            &end
        ),
        None
    );
}

#[test]
fn goto_starts_at_its_line_before_the_end_and_repeats_only_a_confirmed_end() {
    assert_eq!(step(b":23\r"), Some(Step::Goto(23)));
    assert_eq!(step(b":1234567\r"), Some(Step::Goto(1_234_567)));
    for bytes in [
        b":0\r".as_slice(),
        b":\r",
        b":12345678\r",
        b":2a\r",
        b":23",
        b":+3\r",
    ] {
        assert_eq!(step(bytes), None, "{bytes:?}");
    }
    let first = warning(&lines(1..=23), "1/3", 40, FAKE);
    let reading = Before::Reading(&first, (1, 23, 40));
    // Before the end mf_goto shows the line itself at the top.
    let middle = warning(&lines(23..=45), "2/3", 90, FAKE);
    assert_eq!(
        range(reading, Some(Step::Goto(23)), &middle),
        Some((23, 45, 90))
    );
    assert_eq!(
        range(
            reading,
            Some(Step::Goto(23)),
            &warning(&lines(23..=45), "3/3", 90, FAKE)
        ),
        None
    );
    // At the end the start may be capped, so range() alone never answers.
    let end = warning(&lines(26..=48), "3/3", 100, FAKE);
    assert_eq!(range(reading, Some(Step::Goto(26)), &end), None);
    assert_eq!(range(Before::List, Some(Step::Goto(26)), &middle), None);

    // The trail repeats the end it confirmed earlier, row for row, from the
    // same line; a capped or changed end stays unknown.
    let mut screen = Screen::new(80, 24).unwrap();
    let mut trail = Trail::default();
    let before = draw(&mut screen, &normal(&lines(23..=45), "2/3", 90, 23, 45));
    assert_eq!(observe(&mut trail, 1, &before), None);
    trail.sent(1, b"\x1b[6~");
    let end = draw(&mut screen, &end);
    assert_eq!(observe(&mut trail, 1, &end), Some((26, 48, 100)));
    let mut list = Screen::new(80, 24).unwrap();
    list.feed(
        &encoding::encode(
            serde_json::from_str::<serde_json::Value>(include_str!(
                "../tests/fixtures/navigation.json"
            ))
            .unwrap()["list"]
                .as_str()
                .unwrap(),
        )
        .unwrap(),
    );
    let list = list.frame();
    // Each case reopens the article from the list, as an owned refresh does.
    for (line, shown, expected) in [
        (26, lines(26..=48), Some((26, 48, 100))),
        (27, lines(26..=48), None),
        (26, lines(25..=47), None),
        (26, lines(26..=48), Some((26, 48, 100))),
    ] {
        let opened = draw(&mut screen, &list);
        assert_eq!(observe(&mut trail, 1, &opened), None);
        trail.sent(1, b"\x1b[C");
        let head = draw(&mut screen, &first);
        assert_eq!(observe(&mut trail, 1, &head), Some((1, 23, 40)));
        trail.sent(1, format!(":{line}\r").as_bytes());
        let tail = draw(&mut screen, &warning(&shown, "3/3", 100, FAKE));
        assert_eq!(observe(&mut trail, 1, &tail), expected, "{line}");
    }
    // A new session forgets the end.
    let opened = draw(&mut screen, &list);
    assert_eq!(observe(&mut trail, 2, &opened), None);
    trail.sent(2, b"\x1b[C");
    let head = draw(&mut screen, &first);
    assert_eq!(observe(&mut trail, 2, &head), Some((1, 23, 40)));
    trail.sent(2, b":26\r");
    let tail = draw(&mut screen, &warning(&lines(26..=48), "3/3", 100, FAKE));
    assert_eq!(observe(&mut trail, 2, &tail), None);
}
