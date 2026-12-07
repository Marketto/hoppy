//! The control channel (ADR 0012 §4) end to end: two receivers on loopback, each with links
//! and a control server, driven through `control::Client` like `hoppy link|msg` and
//! `hoppy mcp` do.

use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use hoppy::control::{self, Client, Consent, ControlGuard, ControlState, ControlUi, LinkTerms};
use hoppy_core::transfer::serve;
use hoppy_core::{
    DeviceInfo, Discovery, DiscoveryConfig, Link, LinkAi, LinkDir, Links, Local, Message,
    MessageAnswer, Offer, Peer, ReceiveHandler, SessionInfo, TrustState,
};
use serde_json::{Value, json};

/// The remote user's "yes" to link openings and to messages that ask.
struct Yes;

impl ReceiveHandler for Yes {
    fn decide(&self, _: &Offer, _: SocketAddr, _: &SessionInfo) -> bool {
        false
    }
    fn link_request(
        &self,
        _: SocketAddr,
        _: &Offer,
        _: &SessionInfo,
        _: LinkDir,
        _: LinkDir,
        _: LinkAi,
    ) -> bool {
        true
    }
    fn message_request(
        &self,
        _: SocketAddr,
        _: &Offer,
        _: &SessionInfo,
        _: Option<&Link>,
        _: &Message,
    ) -> MessageAnswer {
        MessageAnswer::Accept
    }
}

/// The local user's answer to "open a link?", and who asked.
struct LocalUser {
    answer: Mutex<bool>,
    asked: Mutex<Vec<String>>,
}

impl ControlUi for LocalUser {
    fn confirm_ai_link(
        &self,
        d: &Peer,
        terms: LinkTerms,
        by: &str,
        trust: Option<TrustState>,
        _: &str,
    ) -> Consent {
        self.asked.lock().unwrap().push(format!(
            "{}/{}/{}/{}/{by}/{trust:?}",
            d.device.name,
            terms.files.as_str(),
            terms.messages.as_str(),
            terms.ai.as_str()
        ));
        (*self.answer.lock().unwrap()).into()
    }
}

struct Node {
    client: Client,
    user: Arc<LocalUser>,
    files: tempfile::TempDir,
    discovery: Arc<Discovery>,
    _guard: ControlGuard,
    _cfg: tempfile::TempDir,
}

/// A receiver with links + control channel; `seed`: the discovery port of another node.
fn node(id: &str, name: &str, seed: Option<u16>) -> Node {
    let me = DeviceInfo {
        id: id.into(),
        name: name.into(),
        platform: "linux".into(),
    };
    let local = Local::ephemeral(me.clone()).with_links(Links::new());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut cfg = DiscoveryConfig::new(me, listener.local_addr().unwrap().port());
    cfg.bind_port = 0;
    cfg.use_multicast = false;
    cfg.links = true;
    cfg.seeds = seed
        .map(|p| SocketAddr::from(([127, 0, 0, 1], p)))
        .into_iter()
        .collect();
    let discovery = Arc::new(Discovery::start(cfg).unwrap());
    local.links().unwrap().table.watch(&discovery);
    let files = tempfile::tempdir().unwrap();
    let (out, l2) = (files.path().to_path_buf(), local.clone());
    thread::spawn(move || serve(listener, out, l2, Arc::new(Yes)));
    let user = Arc::new(LocalUser {
        answer: Mutex::new(true),
        asked: Mutex::new(Vec::new()),
    });
    let cfg_dir = tempfile::tempdir().unwrap();
    let file = cfg_dir.path().join(control::CONTROL_FILE);
    let state = ControlState::new(discovery.clone(), local, user.clone()).unwrap();
    let guard = control::serve_at(Arc::new(state), &file).unwrap();
    Node {
        client: Client::from_file(&file).unwrap(),
        user,
        files,
        discovery,
        _guard: guard,
        _cfg: cfg_dir,
    }
}

fn ai(mut v: Value) -> Value {
    v["requested_by"] = json!("ai");
    v
}

fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ok() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn control_channel_end_to_end() {
    let a = node("id-a", "PC-A", None);
    let b = node("id-b", "PC-B", Some(a.discovery.local_port()));
    // B queries A at start; A learns B from it (nodes without multicast unicast to peers).
    wait_for("both nodes to see each other", || {
        a.discovery.peers().len() == 1 && b.discovery.peers().len() == 1
    });

    let devices = a.client.request(json!({"cmd": "devices"})).unwrap();
    let d = &devices["devices"][0];
    assert_eq!(
        (d["name"].as_str(), d["links"].as_bool()),
        (Some("PC-B"), Some(true))
    );
    assert_eq!(d["trust"], "new");

    // A new device: an AI must use its exact id, not a name (nobody is asked).
    let e = a
        .client
        .request(ai(
            json!({"cmd": "link_open", "device": "pc-b", "ai": "off"}),
        ))
        .unwrap_err();
    assert!(e.to_string().contains("exact id"), "{e}");
    assert!(a.user.asked.lock().unwrap().is_empty());

    // The local user says no: nothing goes on the wire.
    *a.user.answer.lock().unwrap() = false;
    let e = a
        .client
        .request(ai(
            json!({"cmd": "link_open", "device": "id-b", "ai": "off"}),
        ))
        .unwrap_err();
    assert!(e.to_string().contains("not allowed on this device"), "{e}");
    assert!(
        b.client.request(json!({"cmd": "links"})).unwrap()["links"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    *a.user.answer.lock().unwrap() = true;

    // ai: off link — the AI may not use it; the CLI may send files on it.
    let opened = a
        .client
        .request(ai(
            json!({"cmd": "link_open", "device": "id-b", "ai": "off"}),
        ))
        .unwrap();
    let link_id = opened["link"]["id"].as_str().unwrap().to_string();
    assert_eq!(opened["link"]["dir"], "both");
    assert_eq!(
        a.user.asked.lock().unwrap().last().unwrap(),
        "PC-B/both/both/off/ai/None",
        "the local user saw who asked"
    );
    let b_links = b.client.request(json!({"cmd": "links"})).unwrap();
    assert_eq!(b_links["links"][0]["id"], link_id.as_str());
    assert_eq!(b_links["links"][0]["opened_by_me"], false);

    // Not `tempdir()`: its `.tmp…` name is hidden, which never counts as a project folder;
    // nor the system temp on Windows, which is under `AppData` (never a project either).
    let src = tempfile::Builder::new()
        .prefix("hoppy-proj")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    let file = src.path().join("note.txt");
    std::fs::write(&file, b"over the link").unwrap();
    let send_files = json!({"cmd": "send_files", "to": "PC-B", "paths": [file.to_str().unwrap()]});
    let e = a.client.request(ai(send_files.clone())).unwrap_err();
    assert!(e.to_string().contains("ai: off"), "{e}");
    let e = a
        .client
        .request(ai(
            json!({"cmd": "send_message", "to": link_id, "text": "hi"}),
        ))
        .unwrap_err();
    assert!(e.to_string().contains("ai: off"), "{e}");
    let sent = a.client.request(send_files).unwrap();
    assert_eq!(sent["via"], "link");
    assert_eq!(
        std::fs::read(b.files.path().join("note.txt")).unwrap(),
        b"over the link"
    );

    // Reopen with ai: auto (replaces the old link): messages straight to B's inbox.
    let opened = a
        .client
        .request(ai(
            json!({"cmd": "link_open", "device": "id-b", "dir": "send", "messages": "send",
                   "ai": "auto"}),
        ))
        .unwrap();
    let link_id = opened["link"]["id"].as_str().unwrap().to_string();
    let waiter = {
        let c = b.client.clone();
        thread::spawn(move || c.request(json!({"cmd": "inbox", "after": 0, "wait_ms": 10_000})))
    };
    let sent = a
        .client
        .request(ai(json!({"cmd": "send_message", "to": "PC-B", "text": "run the tests\nplease", "kind": "prompt"})))
        .unwrap();
    assert_eq!(
        (sent["via"].as_str(), sent["link_id"].as_str()),
        (Some("link"), Some(link_id.as_str()))
    );
    let inbox = waiter.join().unwrap().unwrap();
    // ai: auto: files of the AI's project folder go without a local question (LocalUser has
    // none: it answers no to `confirm_ai_files`).
    let auto_file = src.path().join("auto.txt");
    std::fs::write(&auto_file, b"auto").unwrap();
    let project = src.path().to_str().unwrap();
    let sent = a
        .client
        .request(ai(json!({"cmd": "send_files", "to": "PC-B",
                           "paths": [auto_file.to_str().unwrap()], "project_root": project})))
        .unwrap();
    assert_eq!(sent["via"], "link");
    assert_eq!(
        std::fs::read(b.files.path().join("auto.txt")).unwrap(),
        b"auto"
    );
    // Outside the project folder (or without one), even an `auto` link asks the local user
    // first; LocalUser says no, so nothing is sent.
    let elsewhere = tempfile::tempdir().unwrap();
    let secret = elsewhere.path().join("secret.txt");
    std::fs::write(&secret, b"secret").unwrap();
    for project in [Some(project), None] {
        let e = a
            .client
            .request(ai(json!({"cmd": "send_files", "to": "PC-B",
                               "paths": [secret.to_str().unwrap()], "project_root": project})))
            .unwrap_err();
        assert!(e.to_string().contains("said no"), "{e}");
    }
    assert!(!b.files.path().join("secret.txt").exists());
    // Channels (spec §8.5): two AI sessions on each PC, each reading only its own channel.
    let site_reader = {
        let c = b.client.clone();
        thread::spawn(move || {
            c.request(ai(
                json!({"cmd": "inbox", "channel": "site", "consume": true,
                                 "wait_ms": 10_000}),
            ))
        })
    };
    for (channel, text) in [("app", "for app"), ("site", "for site")] {
        let sent = a
            .client
            .request(ai(
                json!({"cmd": "send_message", "to": "PC-B", "text": text,
                                "kind": "prompt", "channel": channel}),
            ))
            .unwrap();
        assert_eq!(sent["via"], "link");
    }
    let site = site_reader.join().unwrap().unwrap();
    assert_eq!(site["messages"].as_array().unwrap().len(), 1, "{site}");
    assert_eq!(site["messages"][0]["text"], "for site");
    assert_eq!(site["messages"][0]["channel"], "site");
    let chan_file = src.path().join("chan.txt");
    std::fs::write(&chan_file, b"chan").unwrap();
    a.client
        .request(ai(json!({"cmd": "send_files", "to": "PC-B",
                           "paths": [chan_file.to_str().unwrap()], "channel": "app",
                           "project_root": project})))
        .unwrap();
    let take = |channel: &str| {
        b.client
            .request(ai(
                json!({"cmd": "inbox", "channel": channel, "consume": true,
                                "wait_ms": 5_000}),
            ))
            .unwrap()["messages"]
            .as_array()
            .unwrap()
            .clone()
    };
    let app = take("app");
    assert_eq!(app[0]["text"], "for app");
    let app = if app.len() == 1 {
        take("app")
    } else {
        app[1..].to_vec()
    };
    assert_eq!(app[0]["kind"], "files", "{app:?}");
    assert_eq!(app[0]["names"], json!(["chan.txt"]));
    let path = app[0]["paths"][0].as_str().unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"chan");
    let none = b
        .client
        .request(ai(
            json!({"cmd": "inbox", "channel": "site", "consume": true}),
        ))
        .unwrap();
    assert!(
        none["messages"].as_array().unwrap().is_empty(),
        "taken once"
    );
    let e = b
        .client
        .request(json!({"cmd": "inbox", "channel": "a b", "consume": true}))
        .unwrap_err();
    assert!(e.to_string().contains("channel"), "{e}");
    let e = a
        .client
        .request(json!({"cmd": "send_message", "to": "PC-B", "text": "x", "channel": "a/b"}))
        .unwrap_err();
    assert!(e.to_string().contains("channel"), "{e}");
    // The default channel still holds the first prompt (not taken by the channel readers).
    let default = take("");
    assert_eq!(default[0]["text"], "run the tests\nplease");

    let m = &inbox["messages"][0];
    assert_eq!(m["text"], "run the tests\nplease");
    assert_eq!(
        (m["kind"].as_str(), m["from_name"].as_str()),
        (Some("prompt"), Some("PC-A"))
    );
    assert_eq!(m["link_id"], link_id.as_str());

    // Messages send (from A): B may not send on it, so B's message goes as a normal offer
    // (asked on A — A's handler says yes to messages).
    let back = b
        .client
        .request(ai(
            json!({"cmd": "send_message", "to": "PC-A", "text": "done"}),
        ))
        .unwrap();
    assert_eq!(back["via"], "offer");
    let got = a
        .client
        .request(json!({"cmd": "inbox", "after": 0}))
        .unwrap();
    assert_eq!(got["messages"][0]["text"], "done");
    assert_eq!(got["messages"][0]["link_id"], Value::Null);
    // Naming the link explicitly from the wrong side is an error.
    let e = b
        .client
        .request(json!({"cmd": "send_message", "link": link_id, "text": "x"}))
        .unwrap_err();
    assert!(
        e.to_string()
            .contains("does not let this device send messages"),
        "{e}"
    );

    // Spec §8.6: files only A → B, messages both ways. B's reply goes on the link; B's files
    // cannot (a normal offer, which A's user declines here).
    let opened = a
        .client
        .request(
            json!({"cmd": "link_open", "device": "id-b", "files": "send",
                        "messages": "both", "ai": "auto"}),
        )
        .unwrap();
    assert_eq!(
        (&opened["link"]["files"], &opened["link"]["messages"]),
        (&json!("send"), &json!("both"))
    );
    assert_eq!(
        a.user.asked.lock().unwrap().last().unwrap(),
        "PC-B/send/both/auto/cli/Some(Known)"
    );
    let theirs = &b.client.request(json!({"cmd": "links"})).unwrap()["links"][0];
    assert_eq!(
        (&theirs["files"], &theirs["messages"], &theirs["dir"]),
        (&json!("recv"), &json!("both"), &json!("recv"))
    );
    assert_eq!(
        (&theirs["can_send"], &theirs["can_send_messages"]),
        (&json!(false), &json!(true))
    );
    let back = b
        .client
        .request(ai(
            json!({"cmd": "send_message", "to": "PC-A", "text": "on the link"}),
        ))
        .unwrap();
    assert_eq!(back["via"], "link");
    let reply_file = src.path().join("reply.txt");
    std::fs::write(&reply_file, b"reply").unwrap();
    let e = b
        .client
        .request(json!({"cmd": "send_files", "to": "PC-A",
                        "paths": [reply_file.to_str().unwrap()]}))
        .unwrap_err();
    assert!(e.to_string().contains("declined"), "a normal offer: {e}");

    // Messages only: files never go on the link.
    a.client
        .request(
            json!({"cmd": "link_open", "device": "id-b", "files": "none",
                        "messages": "both", "ai": "auto"}),
        )
        .unwrap();
    let only = b.client.request(json!({"cmd": "links"})).unwrap()["links"][0].clone();
    assert_eq!(
        (&only["files"], &only["messages"]),
        (&json!("none"), &json!("both"))
    );
    let e = a
        .client
        .request(json!({"cmd": "send_files", "link": only["id"], "paths": [reply_file.to_str().unwrap()]}))
        .unwrap_err();
    assert!(
        e.to_string()
            .contains("does not let this device send files"),
        "{e}"
    );
    let e = a
        .client
        .request(
            json!({"cmd": "link_open", "device": "id-b", "files": "none",
                        "messages": "none"}),
        )
        .unwrap_err();
    assert!(e.to_string().contains("files or messages"), "{e}");

    // Close by device name: gone on both sides.
    let closed = a
        .client
        .request(json!({"cmd": "link_close", "id": "pc-b"}))
        .unwrap();
    assert_eq!(closed["peer_told"], true);
    for n in [&a, &b] {
        let links = n.client.request(json!({"cmd": "links"})).unwrap();
        assert!(links["links"].as_array().unwrap().is_empty());
    }
    let status = a.client.request(json!({"cmd": "status"})).unwrap();
    assert_eq!(status["device"]["name"], "PC-A");
    assert_eq!(status["links"], 0);
}

/// AI assistant commands on a real pair: the code of the link's session is shown for the human
/// to compare, never marked verified; forgetting is refused when the local user does not
/// answer (the default).
#[test]
fn verification_code_and_forget_need_the_human() {
    let a = node("id-a", "PC-A", None);
    let b = node("id-b", "PC-B", Some(a.discovery.local_port()));
    wait_for("both nodes to see each other", || {
        a.discovery.peers().len() == 1 && b.discovery.peers().len() == 1
    });
    let e = a
        .client
        .request(ai(json!({"cmd": "verify_code", "device": "id-b"})))
        .unwrap_err();
    assert!(e.to_string().contains("no remembered device"), "{e}");
    let opened = a
        .client
        .request(ai(json!({"cmd": "link_open", "device": "id-b"})))
        .unwrap();
    let code = opened["code"].as_str().unwrap().to_owned();
    let shown = a
        .client
        .request(ai(json!({"cmd": "verify_code", "device": "PC-B"})))
        .unwrap();
    assert_eq!(shown["emoji"], code.as_str(), "the code of that session");
    assert_eq!(shown["names_en"].as_array().unwrap().len(), 4);
    assert_eq!(shown["verified"], false);
    assert_eq!(shown["confirm_shown"], false, "this UI cannot ask");
    let trusted = a.client.request(json!({"cmd": "trusted"})).unwrap();
    assert_eq!(trusted["devices"][0]["id"], "id-b");
    assert_eq!(
        trusted["devices"][0]["verified"], false,
        "never marked by a tool"
    );
    assert_eq!(trusted["devices"][0]["online"], true);

    let e = a
        .client
        .request(ai(json!({"cmd": "forget", "device": "id-b"})))
        .unwrap_err();
    assert!(e.to_string().contains("said no"), "{e}");
    let trusted = a.client.request(json!({"cmd": "trusted"})).unwrap();
    assert_eq!(
        trusted["devices"].as_array().unwrap().len(),
        1,
        "still known"
    );
    let status = a.client.request(json!({"cmd": "status"})).unwrap();
    assert_eq!(status["links"], 1);
    assert_eq!(status["encryption"]["protocol"], "v1 Noise XX");
}
