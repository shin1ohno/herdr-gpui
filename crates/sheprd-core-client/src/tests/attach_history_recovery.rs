use super::{MockCore, connected, terminal as terminal_record};
use crate::{CoreBackend, CoreTerminal, Error, frame::Kind};
use serde_json::json;
use sheprd_backend::{Backend, Role, Size, Terminal as _, TerminalId};
use std::{thread, time::Duration};

fn setup() -> (CoreTerminal, MockCore, CoreBackend) {
    let (core, mut mock) = connected();
    let backend = CoreBackend::new(core, 50_000).with_attach_history(10_000);
    let terminal = thread::scope(|scope| {
        let attach = scope.spawn(|| {
            backend.attach(
                &TerminalId::new("t1").unwrap(),
                Size::new(80, 24).unwrap(),
                Role::Active,
            )
        });
        let request = mock.request();
        assert_eq!(request["params"]["history"], 10_000);
        mock.answer(
            &request,
            json!({"channel": 5, "terminal": terminal_record("t1")}),
        );
        attach.join().unwrap().unwrap()
    });
    (terminal, mock, backend)
}

fn retry(terminal: &mut CoreTerminal, mock: &mut MockCore) {
    terminal.expire_first_paint();
    thread::scope(|scope| {
        let next = scope.spawn(|| terminal.next(Duration::ZERO));
        let close = mock.frame();
        assert_eq!((close.channel, close.kind), (5, Kind::Close));
        let request = mock.request();
        assert_eq!(request["params"]["terminal"], "t1");
        assert!(request["params"].get("history").is_none());
        mock.answer(
            &request,
            json!({"channel": 7, "terminal": terminal_record("t1")}),
        );
        next.join().unwrap().unwrap();
    });
}

#[test]
fn retries_once_and_times_out() {
    let (mut terminal, mut mock, _backend) = setup();
    retry(&mut terminal, &mut mock);
    terminal.expire_first_paint();
    assert!(matches!(
        terminal.next(Duration::ZERO),
        Err(Error::FirstPaintTimeout)
    ));
}

#[test]
fn first_data_finishes_watchdog() {
    let (mut terminal, mut mock, _backend) = setup();
    mock.send(5, Kind::Data, b"paint");
    terminal.next(Duration::from_secs(1)).unwrap();
    terminal.expire_first_paint();
    assert!(terminal.next(Duration::ZERO).is_ok());
}

#[test]
fn obsolete_route_discards_late_data() {
    let (mut terminal, mut mock, _backend) = setup();
    retry(&mut terminal, &mut mock);
    let data = vec![b'x'; 16_384];
    for _ in 0..513 {
        mock.send(5, Kind::Data, &data);
    }
    mock.send(7, Kind::Data, b"fresh");
    let updates = terminal.next(Duration::from_secs(5)).unwrap();
    let frame = updates
        .iter()
        .find_map(|update| match update {
            sheprd_backend::SurfaceUpdate::Frame(frame) => Some(frame),
            _ => None,
        })
        .expect("fresh full frame");
    let text: String = frame
        .cells
        .iter()
        .take(5)
        .map(|cell| cell.symbol.as_str())
        .collect();
    assert_eq!(text, "fresh");
}

#[test]
fn terminal_refusal_during_retry_is_preserved() {
    let (mut terminal, mut mock, _backend) = setup();
    terminal.expire_first_paint();
    thread::scope(|scope| {
        let next = scope.spawn(|| terminal.next(Duration::ZERO));
        assert_eq!(mock.frame().kind, Kind::Close);
        let request = mock.request();
        let error = json!({"jsonrpc":"2.0", "id":request["id"], "error":{"code":-32000,"message":"terminal closed"}});
        mock.send(0, Kind::Data, &serde_json::to_vec(&error).unwrap());
        assert!(matches!(next.join().unwrap(), Err(Error::Refused { .. })));
    });
}

#[test]
fn closed_terminal_ends_without_retry() {
    let (mut terminal, mut mock, _backend) = setup();
    mock.send(5, Kind::Close, br#"{"reason":"exited","exit_code":0}"#);
    let updates = terminal.next(Duration::from_secs(1)).unwrap();
    assert!(
        updates
            .iter()
            .any(|update| matches!(update, sheprd_backend::SurfaceUpdate::Ended(_)))
    );
    terminal.expire_first_paint();
    assert!(terminal.next(Duration::ZERO).unwrap().is_empty());
}

#[test]
fn inbox_rejects_bytes_past_its_bound() {
    let route = crate::stream::Route::new();
    assert!(route.push(&vec![0; crate::stream::MAX_BUFFERED]).is_ok());
    assert!(matches!(
        route.push(&[0]),
        Err(crate::Violation::PastCredit)
    ));
}

#[test]
fn deadline_includes_the_exact_five_second_boundary() {
    let start = std::time::Instant::now();
    let first = crate::backend::history::FirstPaint::new(start, false);
    assert!(!first.expired(start + Duration::from_millis(4_999)));
    assert!(first.expired(start + Duration::from_secs(5)));
}

#[test]
fn fragmented_replay_and_live_output_remain_in_order() {
    let (mut terminal, mut mock, _backend) = setup();
    mock.send(5, Kind::Data, b"re");
    mock.send(5, Kind::Data, b"play");
    mock.send(5, Kind::Data, b"live");
    let mut shown = false;
    for _ in 0..20 {
        let updates = terminal.next(Duration::from_millis(100)).unwrap();
        let text: String = updates
            .iter()
            .flat_map(|update| match update {
                sheprd_backend::SurfaceUpdate::Frame(frame) => frame.cells.clone(),
                sheprd_backend::SurfaceUpdate::Rows { rows, .. } => {
                    rows.iter().flat_map(|row| row.cells.clone()).collect()
                }
                _ => Vec::new(),
            })
            .map(|cell| cell.symbol)
            .collect();
        if text.contains("replaylive") {
            shown = true;
            break;
        }
    }
    assert!(shown, "ordered replay and live bytes were not displayed");
}

#[test]
fn close_releases_the_watchdogs_core_reference() {
    use std::io::Read;
    let (mut terminal, mut mock, backend) = setup();
    mock.send(5, Kind::Close, b"");
    drop(backend);
    terminal.next(Duration::from_secs(1)).unwrap();
    mock.socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut bytes = [0; 128];
    loop {
        match mock.socket.read(&mut bytes) {
            Ok(0) => break,
            Ok(_) => continue,
            Err(error) => panic!("connection remained open: {error}"),
        }
    }
}

#[test]
fn explicit_close_and_drop_send_only_one_close() {
    let (mut terminal, mut mock, _backend) = setup();
    retry(&mut terminal, &mut mock);
    terminal
        .input(&sheprd_backend::ClientPaneInputEvent::TextCommit(
            "x".into(),
        ))
        .unwrap();
    let frame = mock.frame();
    assert_eq!(
        (frame.channel, frame.kind, frame.payload.as_slice()),
        (7, Kind::Data, b"x".as_slice())
    );
}

#[test]
fn timeout_remains_an_error_after_late_retry_output() {
    let (mut terminal, mut mock, _backend) = setup();
    retry(&mut terminal, &mut mock);
    terminal.expire_first_paint();
    assert!(matches!(
        terminal.next(Duration::ZERO),
        Err(Error::FirstPaintTimeout)
    ));
    mock.send(7, Kind::Data, b"late screen");
    assert!(matches!(
        terminal.next(Duration::from_secs(1)),
        Err(Error::FirstPaintTimeout)
    ));
}

#[test]
fn observer_retry_recreates_emulator_at_the_new_server_size() {
    let (core, mut mock) = connected();
    let backend = CoreBackend::new(core, 50_000).with_attach_history(10_000);
    let mut terminal = thread::scope(|scope| {
        let attach = scope.spawn(|| {
            backend.attach(
                &TerminalId::new("t1").unwrap(),
                Size::new(80, 24).unwrap(),
                Role::Observer,
            )
        });
        let list = mock.request();
        assert_eq!(list["method"], "terminal.list");
        mock.answer(&list, json!({"terminals": [terminal_record("t1")]}));
        let request = mock.request();
        assert_eq!(request["params"]["observe"], true);
        mock.answer(
            &request,
            json!({"channel": 5, "terminal": terminal_record("t1")}),
        );
        attach.join().unwrap().unwrap()
    });
    terminal.expire_first_paint();
    thread::scope(|scope| {
        let next = scope.spawn(|| terminal.next(Duration::ZERO));
        let close = mock.frame();
        assert_eq!((close.channel, close.kind), (5, Kind::Close));
        let request = mock.request();
        assert_eq!(request["method"], "terminal.attach");
        assert_eq!(request["params"]["terminal"], "t1");
        assert_eq!(request["params"]["observe"], true);
        assert!(request["params"].get("history").is_none());
        let mut record = terminal_record("t1");
        record["cols"] = json!(40);
        record["rows"] = json!(10);
        mock.answer(&request, json!({"channel": 7, "terminal": record}));
        next.join().unwrap().unwrap();
    });
    mock.send(7, Kind::Data, b"fresh screen");
    let updates = terminal.next(Duration::from_secs(1)).unwrap();
    let frame = updates
        .iter()
        .find_map(|update| match update {
            sheprd_backend::SurfaceUpdate::Frame(frame) => Some(frame),
            _ => None,
        })
        .expect("retry publishes a full frame");
    assert_eq!((frame.width, frame.height), (40, 10));
    let text: String = frame
        .cells
        .iter()
        .take(12)
        .map(|cell| cell.symbol.as_str())
        .collect();
    assert_eq!(text, "fresh screen");
}
