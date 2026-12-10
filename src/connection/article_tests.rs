//! Production Session and loopback peer; every expected write is independent.
use super::*;
use crate::article_target::ArticleTarget;
use crate::navigation::Context;
use crate::navigation_job::Destination;
type LocalSocket = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;
fn page(name: &str) -> Vec<u8> {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/fixtures/article-open.json")).unwrap();
    crate::encoding::encode(fixture["screens"][name].as_str().unwrap()).unwrap()
}
fn target() -> ArticleTarget {
    ArticleTarget::new("Stella", "00000101").unwrap()
}
async fn expect(ws: &mut LocalSocket, expected: &[u8]) {
    let actual = timeout(Duration::from_secs(2), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        matches!(actual,Message::Binary(bytes) if bytes.as_ref()==expected),
        "expected {expected:?}"
    );
}
async fn send(ws: &mut LocalSocket, name: &str) {
    ws.send(Message::Binary(page(name).into())).await.unwrap();
}
async fn connected(name: &str) -> (tokio::net::TcpListener, Connection, LocalSocket, View) {
    let (listener, connection) = local().await;
    connection.connect().unwrap();
    let (stream, _) = listener.accept().await.unwrap();
    let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
    send(&mut ws, name).await;
    let view = wait(&connection, |view| {
        view.received > 0 && !view.output_pending
    })
    .await;
    (listener, connection, ws, view)
}
async fn start_information(connection: &Connection, ws: &mut LocalSocket, view: &View) {
    connection
        .request_open_article(view.stamp(), target())
        .unwrap()
        .wait()
        .await
        .unwrap();
    expect(ws, b"#").await;
    send(ws, "aid_prompt").await;
    expect(ws, b"00000101\r").await;
    send(ws, "articles").await;
    expect(ws, b"Q").await;
}
#[tokio::test]
async fn article_destination_uses_the_one_writer_through_canonical_board_and_verified_identity() {
    let (_listener, connection, mut ws, initial) = connected("main").await;
    connection
        .request_open_article(
            initial.stamp(),
            ArticleTarget::new("stella", "00000101").unwrap(),
        )
        .unwrap()
        .wait()
        .await
        .unwrap();
    expect(&mut ws, b"\r").await;
    let active = connection.updates.borrow().clone();
    assert!(active.input_pending && !active.keep_alive_ready);
    assert!(
        connection
            .request_switch_board(active.stamp(), BoardName::parse("Other").unwrap())
            .unwrap()
            .wait()
            .await
            .is_err()
    );
    for (scene, bytes) in [
        ("boards", b"s".as_slice()),
        ("board_prompt", b"stella\r"),
        ("selected", b"\x1b[C"),
        ("articles", b"#"),
        ("aid_prompt", b"00000101\r"),
        ("articles", b"Q"),
        ("information", b" "),
        ("articles", b"\x1b[C"),
    ] {
        send(&mut ws, scene).await;
        expect(&mut ws, bytes).await;
        let view = connection.updates.borrow().clone();
        assert!(!view.keep_alive_ready);
        assert_eq!(view.keep_alive_sent, 0);
    }
    send(&mut ws, "reading").await;
    let reached = wait(&connection, |view| {
        matches!(
            &view.destination,
            NavigationProgress::Reached {
                target: Destination::Article(_),
                ..
            }
        )
    })
    .await;
    assert_eq!(
        reached.destination,
        NavigationProgress::Reached {
            serial: 1,
            operation: initial.stamp(),
            target: Destination::Article(target())
        }
    );
    assert!(!reached.input_pending);
    let visit = reached.board_visit.unwrap();
    assert_eq!(visit.board.as_str(), "Stella");
    assert_eq!(visit.generation, initial.generation);
    finish_board_peer(&connection, ws).await;
}
#[tokio::test]
async fn synchronized_information_cannot_dismiss_a_pause_while_ping_and_shutdown_remain_live() {
    let (_listener, connection, mut ws, view) = connected("articles").await;
    start_information(&connection, &mut ws, &view).await;
    let bytes = page("information");
    let middle = bytes.len() / 2;
    ws.send(Message::Binary(
        [b"\x1b[?2026h".as_slice(), &bytes[..middle]]
            .concat()
            .into(),
    ))
    .await
    .unwrap();
    wait(&connection, |view| view.output_pending).await;
    assert!(timeout(Duration::from_millis(40), ws.next()).await.is_err());
    ws.send(Message::Ping(vec![4, 2].into())).await.unwrap();
    assert_eq!(
        ws.next().await.unwrap().unwrap(),
        Message::Pong(vec![4, 2].into())
    );
    ws.send(Message::Binary(
        [&bytes[middle..], b"\x1b[?2026l"].concat().into(),
    ))
    .await
    .unwrap();
    expect(&mut ws, b" ").await;
    // Shutdown at the restoration wait must never send Right.
    finish_board_peer(&connection, ws).await;
}
#[tokio::test]
async fn missing_mismatched_or_manual_screens_stop_without_any_followup_or_retry() {
    for (scene, expected_board) in [
        ("missing", "Stella"),
        ("deleted", "Stella"),
        ("permission", "Stella"),
        ("wrong_aid", "Stella"),
        ("wrong_board", "Stella"),
        ("other_articles", "Other"),
        ("entry", "Stella"),
        ("help", "Stella"),
    ] {
        let (_listener, connection, mut ws, view) = connected("articles").await;
        start_information(&connection, &mut ws, &view).await;
        send(&mut ws, scene).await;
        wait(&connection, |view| {
            matches!(view.destination, NavigationProgress::Idle)
        })
        .await;
        let visit = connection.updates.borrow().board_visit.clone().unwrap();
        assert_eq!(visit.board.as_str(), expected_board);
        assert!(
            timeout(Duration::from_millis(30), ws.next()).await.is_err(),
            "{scene}"
        );
        send(&mut ws, "information").await;
        assert!(
            timeout(Duration::from_millis(30), ws.next()).await.is_err(),
            "late {scene}"
        );
        finish_board_peer(&connection, ws).await;
    }
}
#[tokio::test]
async fn cancellation_and_raw_intervention_retire_every_remaining_article_step() {
    for (stop, late) in [
        (0, "aid_prompt"),
        (1, "articles"),
        (2, "information"),
        (3, "articles"),
        (4, "reading"),
    ] {
        for raw in [false, true] {
            let (_listener, connection, mut ws, view) = connected("articles").await;
            connection
                .request_open_article(view.stamp(), target())
                .unwrap()
                .wait()
                .await
                .unwrap();
            expect(&mut ws, b"#").await;
            for (scene, bytes) in [
                ("aid_prompt", b"00000101\r".as_slice()),
                ("articles", b"Q"),
                ("information", b" "),
                ("articles", b"\x1b[C"),
            ]
            .into_iter()
            .take(stop)
            {
                send(&mut ws, scene).await;
                expect(&mut ws, bytes).await;
            }
            // Stale session input cannot revoke a current job.
            connection
                .input(view.generation + 1, b"x".to_vec())
                .unwrap();
            let current = wait(&connection, |current| {
                current.message == crate::msg!("input-stale")
            })
            .await;
            assert!(matches!(
                current.destination,
                NavigationProgress::Active { .. }
            ));
            if raw {
                connection.input(view.generation, b"x".to_vec()).unwrap();
                expect(&mut ws, b"x").await;
            } else {
                connection.cancel_navigation(view.stamp()).unwrap();
            }
            wait(&connection, |current| {
                matches!(current.destination, NavigationProgress::Idle)
            })
            .await;
            send(&mut ws, late).await;
            assert!(
                timeout(Duration::from_millis(30), ws.next()).await.is_err(),
                "stage {stop}, raw {raw}"
            );
            finish_board_peer(&connection, ws).await;
        }
    }
}
#[tokio::test]
async fn timeout_and_reconnect_do_not_replay_article_input_or_relabel_an_old_visit() {
    let (listener, connection, mut ws, view) = connected("articles").await;
    connection
        .request_open_article(view.stamp(), target())
        .unwrap()
        .wait()
        .await
        .unwrap();
    expect(&mut ws, b"#").await;
    let mut updates = connection.updates.clone();
    timeout(Duration::from_secs(7), async {
        loop {
            if updates.borrow_and_update().message == crate::msg!("article-open-timeout") {
                break;
            }
            updates.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    send(&mut ws, "aid_prompt").await;
    assert!(timeout(Duration::from_millis(40), ws.next()).await.is_err());
    let old = connection.updates.borrow().board_visit.clone().unwrap();
    let peer = tokio::spawn(async move {
        assert!(matches!(ws.next().await, Some(Ok(Message::Close(_)))));
        ws.flush().await.unwrap();
    });
    connection.disconnect().unwrap();
    let disconnected = wait(&connection, |view| view.phase == Phase::Disconnected).await;
    peer.await.unwrap();
    assert_eq!(disconnected.board_visit.unwrap().generation, old.generation);
    connection.connect().unwrap();
    let (stream, _) = listener.accept().await.unwrap();
    let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
    let fresh = wait(&connection, |view| view.phase == Phase::Connected).await;
    assert!(fresh.generation > old.generation);
    assert!(fresh.board_visit.is_none());
    assert!(timeout(Duration::from_millis(40), ws.next()).await.is_err());
    send(&mut ws, "articles").await;
    let arrived = wait(&connection, |view| view.board_visit.is_some()).await;
    assert_eq!(
        arrived.board_visit.as_ref().unwrap().generation,
        fresh.generation
    );
    assert!(arrived.board_visit.unwrap().serial > old.serial);
    finish_board_peer(&connection, ws).await;
}
#[tokio::test]
async fn confirmed_board_fact_survives_a_pending_article_job_and_later_unknown_pixels() {
    let (_listener, connection, mut ws, initial) = connected("boards").await;
    assert!(initial.board_visit.is_none());
    connection
        .request_open_article(initial.stamp(), target())
        .unwrap()
        .wait()
        .await
        .unwrap();
    expect(&mut ws, b"s").await;
    send(&mut ws, "board_prompt").await;
    expect(&mut ws, b"Stella\r").await;
    send(&mut ws, "articles").await;
    expect(&mut ws, b"#").await;
    let arrived = wait(&connection, |view| view.board_visit.is_some()).await;
    assert!(arrived.input_pending);
    let fact = arrived.board_visit.clone().unwrap();
    assert_eq!(fact.board.as_str(), "Stella");
    send(&mut ws, "entry").await;
    let stopped = wait(&connection, |view| {
        matches!(view.destination, NavigationProgress::Idle)
    })
    .await;
    assert_eq!(stopped.board_visit, Some(fact));
    finish_board_peer(&connection, ws).await;
}

fn selected_first() -> String {
    let f: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/fixtures/article-open.json")).unwrap();
    f["screens"]["articles"]
        .as_str()
        .unwrap()
        .replace(">   121", "    121")
        .replace("    120", ">   120")
        + "\x1b[4;1H"
}
fn first_information(board: &str) -> Vec<u8> {
    let s = selected_first()
        + &format!(
            "\x1b[5;1H\x1b[0m\x1b[2K┌{}┐\x1b[6;1H\x1b[2K│ 文章代碼(AID): \x1b[1m#00000101\x1b[0m ({board}) [ptt.cc] local\x1b[6;77H│\x1b[7;1H\x1b[2K│ 文章網址: synthetic\x1b[7;77H│\x1b[8;1H\x1b[2K│ 這一篇文章值 0 Ptt幣\x1b[8;77H│\x1b[9;1H\x1b[2K└──────────────────────── [再按 Q 切換價格列表]  ─┘\x1b[24;1H\x1b[37;44m\x1b[2K 請按任意鍵繼續 \x1b[0m\x1b[24;80H",
            "─".repeat(37)
        );
    crate::encoding::encode(&s).unwrap()
}
#[tokio::test]
async fn list_collection_targets_the_clicked_row_verifies_q_and_opens_headerless_articles() {
    let (_listener, connection, mut ws, initial) = connected("articles").await;
    connection.keep_alive(false).unwrap();
    connection
        .request_go_to(
            initial.stamp(),
            Destination::ListArticle {
                board: BoardName::parse("Stella").unwrap(),
                row: 3,
            },
        )
        .unwrap()
        .wait()
        .await
        .unwrap();
    expect(&mut ws, b"\x1b[A").await;
    ws.send(Message::Binary(
        crate::encoding::encode(&selected_first()).unwrap().into(),
    ))
    .await
    .unwrap();
    expect(&mut ws, b"Q").await;
    ws.send(Message::Binary(first_information("Stella").into()))
        .await
        .unwrap();
    expect(&mut ws, b" ").await;
    ws.send(Message::Binary(
        crate::encoding::encode(&selected_first()).unwrap().into(),
    ))
    .await
    .unwrap();
    expect(&mut ws, b"\x1b[C").await;
    let mut headerless = page("reading");
    headerless.extend(crate::encoding::encode("\x1b[1;1H\x1b[0m\x1b[2KANSI artwork without metadata\x1b[2;1H\x1b[2Kart row two\x1b[3;1H\x1b[2Kart row three\x1b[24;80H").unwrap());
    ws.send(Message::Binary(headerless.into())).await.unwrap();
    let reached=wait(&connection,|v|matches!(&v.destination,NavigationProgress::Reached{operation,target:Destination::Article(target),..} if *operation==initial.stamp()&&target==&self::target())).await;
    assert!(matches!(
        reached.context(),
        Context::ArticleReading { first_line: 1, .. }
    ));
    finish_board_peer(&connection, ws).await;
}
#[tokio::test]
async fn list_collection_rejects_changed_rows_wrong_board_and_cancelled_late_q() {
    for failure in ["row", "board", "cancel"] {
        let (_listener, connection, mut ws, initial) = connected("articles").await;
        connection.keep_alive(false).unwrap();
        connection
            .request_go_to(
                initial.stamp(),
                Destination::ListArticle {
                    board: BoardName::parse("Stella").unwrap(),
                    row: 3,
                },
            )
            .unwrap()
            .wait()
            .await
            .unwrap();
        expect(&mut ws, b"\x1b[A").await;
        if failure == "row" {
            ws.send(Message::Binary(
                crate::encoding::encode(
                    &selected_first().replace("合成文章一", "changed first row"),
                )
                .unwrap()
                .into(),
            ))
            .await
            .unwrap();
        } else {
            ws.send(Message::Binary(
                crate::encoding::encode(&selected_first()).unwrap().into(),
            ))
            .await
            .unwrap();
            expect(&mut ws, b"Q").await;
            if failure == "cancel" {
                connection.cancel_navigation(initial.stamp()).unwrap();
                wait(&connection, |v| {
                    !matches!(v.destination, NavigationProgress::Active { .. })
                })
                .await;
            }
            ws.send(Message::Binary(
                first_information(if failure == "board" {
                    "Other"
                } else {
                    "Stella"
                })
                .into(),
            ))
            .await
            .unwrap();
        }
        wait(&connection, |v| {
            !matches!(v.destination, NavigationProgress::Active { .. })
        })
        .await;
        assert!(
            timeout(Duration::from_millis(80), ws.next()).await.is_err(),
            "must not continue {failure}"
        );
        finish_board_peer(&connection, ws).await;
    }
}

#[tokio::test]
async fn fast_article_peer_requires_each_exact_page_and_owned_acknowledged_close() {
    let connection = Connection::start_fast_article_load_probe(
        crate::replay::full_load_page(1, Some("http://127.0.0.1:9")).unwrap(),
        vec![crate::replay::full_load_page(2, Some("http://127.0.0.1:9")).unwrap()],
    )
    .unwrap();
    connection.connect().unwrap();
    let first = wait(&connection, |v| {
        !v.output_pending && matches!(v.context(), Context::ArticleReading { first_line: 1, .. })
    })
    .await;
    connection
        .request_navigate(
            first.stamp(),
            crate::navigation::Intent::NextPage,
            crate::navigation::Source::Button,
        )
        .unwrap()
        .wait()
        .await
        .unwrap();
    let second = wait(&connection, |v| {
        !v.output_pending && matches!(v.context(), Context::ArticleReading { first_line: 23, .. })
    })
    .await;
    assert!(second.received > first.received && second.frame.revision > first.frame.revision);
    assert_eq!(
        connection.shutdown().await.unwrap(),
        CloseOutcome::Acknowledged
    );
}

#[tokio::test]
async fn notice_pages_read_as_the_reader_with_ranges_inferred_from_each_page_down() {
    // pmore hides the range on pages 3 and 4; each exact PageDown still reaches
    // the next page and the connection reports the station's own range.
    let page = |n| crate::replay::full_load_notice_page(n, Some("http://127.0.0.1:9")).unwrap();
    let connection =
        Connection::start_fast_article_load_probe(page(1), (2..=5).map(page).collect()).unwrap();
    connection.connect().unwrap();
    let mut view = wait(&connection, |v| {
        !v.output_pending && matches!(v.context(), Context::ArticleReading { first_line: 1, .. })
    })
    .await;
    for (first, last, percent) in [(23, 45, 10), (45, 67, 15), (67, 89, 20), (89, 111, 25)] {
        connection
            .request_navigate(
                view.stamp(),
                crate::navigation::Intent::NextPage,
                crate::navigation::Source::Button,
            )
            .unwrap()
            .wait()
            .await
            .unwrap();
        view = wait(&connection, |v| {
            !v.output_pending
                && v.context()
                    == Context::ArticleReading {
                        first_line: first,
                        last_line: last,
                        percent,
                    }
        })
        .await;
        let notice = crate::reading_notice::notice(&view.frame).is_some();
        assert_eq!(notice, matches!(first, 45 | 67), "{first}");
        assert_eq!(view.reading_notice.is_some(), notice);
        assert!(
            matches!(
                crate::navigation::analyze(&view.frame),
                Context::Unknown { .. }
            ) == notice
        );
    }
    assert_eq!(
        connection.shutdown().await.unwrap(),
        CloseOutcome::Acknowledged
    );
}

#[tokio::test]
async fn a_page_down_stopped_at_the_last_page_start_places_a_notice_end_page() {
    // 50 lines: from 23~45, pmore's PageDown stops at line 28, the start of
    // the full last page, and that page shows the notice footer.
    let page = |first: usize, last: usize, footer: String| {
        let mut text = String::from("\x1b[0m\x1b[2J");
        for (row, line) in (first..=last).enumerate() {
            text.push_str(&format!(
                "\x1b[{};1HNotice synthetic line {line:04}",
                row + 1
            ));
        }
        text.push_str(&format!(
            "\x1b[24;1H\x1b[30;47m\x1b[2K{footer}\x1b[0m\x1b[24;80H"
        ));
        crate::encoding::encode(&text).unwrap()
    };
    let notice = "\x1b[1;37;41m ▲此頁內容會依閱讀者不同,原文未必有您的資料 ";
    let connection = Connection::start_fast_article_load_probe(
        page(
            1,
            23,
            " 瀏覽 第 1/3 頁 (46%) 目前顯示: 第 1~23 行 (y)回應(X)推文(h)說明".into(),
        ),
        vec![
            page(23, 45, format!("瀏覽 第 2/3 頁 (90%) {notice}")),
            page(28, 50, format!("瀏覽 第 3/3 頁 (100%) {notice}")),
        ],
    )
    .unwrap();
    connection.connect().unwrap();
    let mut view = wait(&connection, |v| {
        !v.output_pending && matches!(v.context(), Context::ArticleReading { first_line: 1, .. })
    })
    .await;
    for expected in [(23, 45, 90), (28, 50, 100)] {
        connection
            .request_navigate(
                view.stamp(),
                crate::navigation::Intent::NextPage,
                crate::navigation::Source::Button,
            )
            .unwrap()
            .wait()
            .await
            .unwrap();
        view = wait(&connection, |v| {
            !v.output_pending
                && v.context()
                    == Context::ArticleReading {
                        first_line: expected.0,
                        last_line: expected.1,
                        percent: expected.2,
                    }
        })
        .await;
        assert!(view.reading_notice.is_some());
    }
    assert_eq!(
        connection.shutdown().await.unwrap(),
        CloseOutcome::Acknowledged
    );
}
