use super::{MockCore, connected, every_method, hello_reply, pair, terminal};
use crate::CoreBackend;
use serde_json::json;
use sheprd_backend::{Backend, Role, Size, TerminalId};
use std::thread;

fn request(
    local: usize,
    history: Option<u32>,
    cols: u16,
    observer_cols: Option<u16>,
) -> serde_json::Value {
    let (core, mut mock) = if observer_cols.is_some() {
        let (client, server) = pair();
        let mock = thread::spawn(move || {
            let methods: Vec<_> = every_method()
                .into_iter()
                .filter(|method| *method != "terminal.get")
                .collect();
            MockCore::accept(server, &hello_reply("0.1.13", &methods)).0
        });
        (crate::Core::over(client).unwrap(), mock.join().unwrap())
    } else {
        connected()
    };
    let mut backend = CoreBackend::new(core, local);
    if let Some(history) = history {
        backend = backend.with_attach_history(history);
    }
    thread::scope(|scope| {
        let attach = scope.spawn(|| {
            backend.attach(
                &TerminalId::new("t1").unwrap(),
                Size::new(cols, 4).unwrap(),
                if observer_cols.is_some() {
                    Role::Observer
                } else {
                    Role::Active
                },
            )
        });
        if let Some(width) = observer_cols {
            let list = mock.request();
            assert_eq!(list["method"], "terminal.list");
            let mut t = terminal("t1");
            t["cols"] = json!(width);
            mock.answer(&list, json!({"terminals": [t]}));
        }
        let req = mock.request();
        let mut t = terminal("t1");
        t["cols"] = json!(cols);
        t["rows"] = json!(4);
        mock.answer(&req, json!({"channel": 5, "terminal": t}));
        attach.join().unwrap().unwrap();
        req
    })
}

#[test]
fn default_and_requested_history_on_wire() {
    assert!(
        request(50_000, None, 120, None)["params"]
            .get("history")
            .is_none()
    );
    assert_eq!(
        request(50_000, Some(10_000), 120, None)["params"]["history"],
        10_000
    );
    assert!(
        request(0, Some(10_000), 120, None)["params"]
            .get("history")
            .is_none()
    );
    assert_eq!(request(7, Some(3), 120, None)["params"]["history"], 3);
    assert_eq!(request(7, Some(20), 120, None)["params"]["history"], 7);
}

#[test]
fn history_respects_row_and_cell_limits() {
    for (cols, expected) in [(120, 10_000), (200, 10_000), (400, 5_000), (4096, 488)] {
        assert_eq!(
            request(usize::MAX, Some(u32::MAX), cols, None)["params"]["history"],
            expected
        );
    }
    assert_eq!(
        request(50_000, Some(10_000), 120, Some(400))["params"]["history"],
        5_000
    );
}
