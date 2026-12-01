//! The listener: `control.json`, the token/HMAC `hello` handshake, limits and deadlines.

use super::*;

/// Binds `127.0.0.1:0`, writes [`CONTROL_FILE`] in [`config::state_dir`], serves until the
/// guard drops.
pub fn serve(state: Arc<ControlState>) -> io::Result<ControlGuard> {
    let dir = config::state_dir().map_err(|e| io::Error::other(format!("{e:#}")))?;
    serve_at(state, &dir.join(CONTROL_FILE))
}

/// [`serve`] with an explicit control file (tests).
pub fn serve_at(state: Arc<ControlState>, file: &Path) -> io::Result<ControlGuard> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    let token = new_token();
    write_control_file(file, port, &token)?;
    let stop = Arc::new(AtomicBool::new(false));
    let active = Arc::new(AtomicUsize::new(0));
    {
        let (stop, token) = (stop.clone(), token.clone());
        thread::Builder::new()
            .name("hoppy-control".into())
            .spawn(move || accept_loop(listener, state, token, stop, active))?;
    }
    Ok(ControlGuard {
        file: file.to_path_buf(),
        port,
        token,
        stop,
    })
}

/// Keeps the control channel open; dropping it stops accepting and deletes the file (if it
/// is still ours).
#[derive(Debug)]
pub struct ControlGuard {
    file: PathBuf,
    port: u16,
    token: String,
    stop: Arc<AtomicBool>,
}

impl ControlGuard {
    pub fn port(&self) -> u16 {
        self.port
    }
    pub fn file(&self) -> &Path {
        &self.file
    }
}

impl Drop for ControlGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the accept loop.
        let _ = TcpStream::connect_timeout(
            &SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)),
            Duration::from_millis(200),
        );
        if read_control_file(&self.file).is_ok_and(|(_, t, _)| t == self.token) {
            let _ = fs::remove_file(&self.file);
        }
    }
}

pub(super) fn write_control_file(file: &Path, port: u16, token: &str) -> io::Result<()> {
    let dir = file.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let body = json!({"port": port, "token": token, "pid": std::process::id()}).to_string();
    let tmp = dir.join(format!(
        ".{CONTROL_FILE}.{}.{}.tmp",
        std::process::id(),
        &new_token()[..8]
    ));
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let written = opts
        .open(&tmp)
        .and_then(|mut f| f.write_all(body.as_bytes()).and_then(|_| f.sync_all()))
        .and_then(|_| fs::rename(&tmp, file));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// `(port, token, pid)` from a control file.
pub(super) fn read_control_file(file: &Path) -> io::Result<(u16, String, u32)> {
    let v: Value = serde_json::from_slice(&fs::read(file)?)?;
    let port = v["port"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p != 0);
    let token = v["token"].as_str().filter(|t| !t.is_empty());
    let pid = v["pid"]
        .as_u64()
        .and_then(|p| u32::try_from(p).ok())
        .filter(|p| *p != 0);
    match (port, token, pid) {
        (Some(p), Some(t), Some(pid)) => Ok((p, t.to_string(), pid)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "damaged control file",
        )),
    }
}

fn accept_loop(
    listener: TcpListener,
    state: Arc<ControlState>,
    token: String,
    stop: Arc<AtomicBool>,
    active: Arc<AtomicUsize>,
) {
    for conn in listener.incoming() {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let Ok(mut stream) = conn else { continue };
        if !stream.peer_addr().is_ok_and(|a| a.ip().is_loopback()) {
            continue;
        }
        if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            active.fetch_sub(1, Ordering::SeqCst);
            let _ = reply(&mut stream, &err("busy: too many control connections"));
            continue;
        }
        let (state, token, counter) = (state.clone(), token.clone(), active.clone());
        let spawned = thread::Builder::new()
            .name("hoppy-control-conn".into())
            .spawn(move || {
                let _ = serve_connection(stream, &state, &token);
                counter.fetch_sub(1, Ordering::SeqCst);
            });
        if spawned.is_err() {
            // The closure (and its counter decrement) never ran.
            active.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

fn reply(stream: &mut TcpStream, v: &Value) -> io::Result<()> {
    let mut line = v.to_string();
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    stream.flush()
}

pub(super) fn err(msg: impl std::fmt::Display) -> Value {
    json!({"ok": false, "error": msg.to_string()})
}

/// HMAC-SHA256 (RFC 2104) over `sha2`, for the server proof of the `hello` handshake.
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let pad = |b: u8| k.map(|x| x ^ b);
    let mut inner = Sha256::new();
    inner.update(pad(0x36));
    inner.update(msg);
    let mut outer = Sha256::new();
    outer.update(pad(0x5c));
    outer.update(inner.finalize());
    outer.finalize().into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What the receiver answers to `{"hello": nonce}`: proof that it knows the token, so a
/// client never sends a request (paths, texts, the token) to whatever process took a stale
/// port. Bound to this purpose so it is never a valid token or request.
pub fn server_proof(token: &str, nonce: &str) -> String {
    let mut msg = b"hoppy-control-server-proof\0".to_vec();
    msg.extend_from_slice(nonce.as_bytes());
    hex(&hmac_sha256(token.as_bytes(), &msg))
}

/// A `hello` nonce: 32..=128 hex characters.
fn valid_nonce(n: &str) -> bool {
    (32..=128).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_hexdigit())
}

/// One request line (newline included), at most `MAX_REQUEST + 1` bytes kept. With a
/// `deadline`, the whole line must arrive before it (each read waits only for what is left),
/// else `TimedOut`; without one, each read waits [`READ_TIMEOUT`]. `Ok(empty)` = EOF.
fn read_request_line(
    reader: &mut BufReader<TcpStream>,
    deadline: Option<Instant>,
) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    loop {
        let timeout = match deadline {
            Some(d) => {
                let left = d.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "first request too slow",
                    ));
                }
                left
            }
            None => READ_TIMEOUT,
        };
        reader.get_ref().set_read_timeout(Some(timeout))?;
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            return Ok(line);
        }
        let (take, done) = match buf.iter().position(|&b| b == b'\n') {
            Some(i) => (i + 1, true),
            None => (buf.len(), false),
        };
        let room = (MAX_REQUEST + 1).saturating_sub(line.len());
        line.extend_from_slice(&buf[..take.min(room)]);
        reader.consume(take);
        if done || line.len() > MAX_REQUEST {
            return Ok(line);
        }
    }
}

/// Requests on one connection, one line each, until EOF, an error or a bad token. Before
/// the first valid token the whole exchange (an optional `hello`, then the first request)
/// must arrive within [`PRE_AUTH_DEADLINE`].
fn serve_connection(stream: TcpStream, state: &ControlState, token: &str) -> io::Result<()> {
    let mut out = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    let pre_auth = Instant::now() + PRE_AUTH_DEADLINE;
    let mut authenticated = false;
    let mut said_hello = false;
    loop {
        let line = read_request_line(&mut reader, (!authenticated).then_some(pre_auth))?;
        if line.is_empty() {
            return Ok(());
        }
        if line.len() > MAX_REQUEST {
            return reply(&mut out, &err("request too large"));
        }
        let req: Value = match serde_json::from_slice(&line) {
            Ok(v @ Value::Object(_)) => v,
            _ => return reply(&mut out, &err("invalid request: one JSON object per line")),
        };
        if !authenticated && !said_hello && req.get("token").is_none() {
            match req["hello"].as_str() {
                Some(nonce) if valid_nonce(nonce) => {
                    said_hello = true;
                    reply(
                        &mut out,
                        &json!({"ok": true, "proof": server_proof(token, nonce)}),
                    )?;
                    continue;
                }
                Some(_) => return reply(&mut out, &err("invalid hello")),
                None => {}
            }
        }
        let given = req["token"].as_str().unwrap_or("");
        if !tokens_equal(given, token) {
            return reply(&mut out, &err("bad token"));
        }
        authenticated = true;
        // Only in-process callers are the tray; the label is a courtesy, not a boundary.
        if req["requested_by"] == "tray" {
            reply(
                &mut out,
                &err("requested_by \"tray\" is reserved to the app itself"),
            )?;
            continue;
        }
        reply(&mut out, &state.handle(&req))?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::test_util::*;

    fn raw(port: u16, payload: &[u8]) -> String {
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        s.write_all(payload).unwrap();
        let mut out = String::new();
        BufReader::new(s).read_line(&mut out).unwrap();
        out
    }

    #[test]
    fn round_trip_token_and_limits() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(CONTROL_FILE);
        let st = state();
        let guard = serve_at(st.clone(), &file).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let client = Client::from_file(&file).unwrap();
        let status = client.request(json!({"cmd": "status"})).unwrap();
        assert_eq!(status["device"]["name"], "Me");
        assert_eq!(status["inbox_last_seq"], 0);
        assert_eq!(
            client.request(json!({"cmd": "devices"})).unwrap()["devices"],
            json!([])
        );
        let e = client.request(json!({"cmd": "nope"})).unwrap_err();
        assert!(e.to_string().contains("unknown command"), "{e}");

        // Bad token: refused, connection closed.
        let bad = raw(guard.port(), b"{\"token\":\"00\",\"cmd\":\"status\"}\n");
        assert!(bad.contains("bad token"), "{bad}");
        // Not an object.
        assert!(raw(guard.port(), b"[1]\n").contains("invalid request"));
        // Oversize line: refused without reading it all as a request.
        let mut big = vec![b'x'; MAX_REQUEST + 10];
        big.push(b'\n');
        assert!(raw(guard.port(), &big).contains("request too large"));

        // Several requests on one connection.
        let token = read_control_file(&file).unwrap().1;
        // `tray` is only for in-process callers: refused on the socket, connection kept.
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, guard.port())).unwrap();
        let line =
            format!("{{\"token\":\"{token}\",\"cmd\":\"status\",\"requested_by\":\"tray\"}}\n");
        s.write_all(line.as_bytes()).unwrap();
        let mut r = BufReader::new(s);
        let mut out = String::new();
        r.read_line(&mut out).unwrap();
        assert!(out.contains("reserved"), "{out}");
        // Hello: the server proves it knows the token (and only once, before the token).
        let nonce = "ab".repeat(16);
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, guard.port())).unwrap();
        s.write_all(format!("{{\"hello\":\"{nonce}\"}}\n").as_bytes())
            .unwrap();
        let mut r = BufReader::new(s);
        let mut out = String::new();
        r.read_line(&mut out).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["proof"], server_proof(&token, &nonce));
        assert_ne!(v["proof"], server_proof(&new_token(), &nonce));
        assert!(raw(guard.port(), b"{\"hello\":\"short\"}\n").contains("invalid hello"));

        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, guard.port())).unwrap();
        let line = format!("{{\"token\":\"{token}\",\"cmd\":\"links\"}}\n");
        s.write_all(format!("{line}{line}").as_bytes()).unwrap();
        let mut r = BufReader::new(s);
        for _ in 0..2 {
            let mut out = String::new();
            r.read_line(&mut out).unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&out).unwrap(),
                json!({"ok": true, "links": []})
            );
        }

        // Inbox: wait, then a message arrives.
        let links = st.local.links().unwrap().clone();
        let waiter = {
            let c = client.clone();
            thread::spawn(move || c.request(json!({"cmd": "inbox", "after": 0, "wait_ms": 5000})))
        };
        thread::sleep(Duration::from_millis(100));
        links
            .inbox
            .push("p", "Peer", None, TextKind::Prompt, "hello\nworld");
        let got = waiter.join().unwrap().unwrap();
        assert_eq!(got["messages"][0]["text"], "hello\nworld");
        assert_eq!(got["messages"][0]["kind"], "prompt");
        assert_eq!(got["last_seq"], 1);

        // Unknown device: clear error after a short wait; the UI is not asked.
        // (`Client::request` itself goes through the hello handshake above.)
        let e = client
            .request(json!({"cmd": "link_open", "device": "ghost", "requested_by": "ai"}))
            .unwrap_err();
        assert!(e.to_string().contains("no nearby device"), "{e}");
        let e = client
            .request(json!({"cmd": "send_files", "to": "ghost", "paths": ["relative.txt"]}))
            .unwrap_err();
        assert!(e.to_string().contains("absolute"), "{e}");

        drop(guard);
        assert!(!file.exists(), "control.json removed on drop");
        let e = Client::from_file(&file).unwrap_err();
        assert!(e.to_string().contains("Hoppy is not running"));
    }

    #[test]
    fn hmac_matches_rfc_4231() {
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // Case 6: a key longer than the block.
        assert_eq!(
            hex(&hmac_sha256(
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn first_request_has_a_whole_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(CONTROL_FILE);
        let guard = serve_at(state(), &file).unwrap();
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, guard.port())).unwrap();
        let start = Instant::now();
        // One byte a second never completes a line: closed at the deadline, not after 30 s.
        let closed = loop {
            if s.write_all(b" ").is_err() {
                break true;
            }
            let mut probe = [0u8; 1];
            s.set_read_timeout(Some(Duration::from_millis(1000)))
                .unwrap();
            match s.read(&mut probe) {
                Ok(0) => break true,
                Ok(_) => {}
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        || e.kind() == io::ErrorKind::TimedOut => {}
                Err(_) => break true,
            }
            if start.elapsed() > Duration::from_secs(15) {
                break false;
            }
        };
        assert!(closed, "slow first request was not cut");
        let took = start.elapsed();
        assert!(
            took >= Duration::from_secs(4) && took < Duration::from_secs(9),
            "{took:?}"
        );
    }
}
