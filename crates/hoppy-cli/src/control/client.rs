//! [`Client`]: the `hoppy link|msg` CLI and `hoppy mcp` side of the control channel.

use super::*;

/// Client of the control channel (CLI subcommands, `hoppy mcp`).
#[derive(Debug, Clone)]
pub struct Client {
    port: u16,
    token: String,
}

impl Client {
    /// Reads [`CONTROL_FILE`] from [`config::state_dir`]; fails with [`NOT_RUNNING`].
    pub fn connect() -> Result<Self> {
        let file = config::state_dir()?.join(CONTROL_FILE);
        Self::from_file(&file)
    }

    /// Reads a control file (tests); [`NOT_RUNNING`] if it is missing or damaged, or its
    /// process is gone (a stale file after a crash).
    pub fn from_file(file: &Path) -> Result<Self> {
        let (port, token, pid) = read_control_file(file).map_err(|_| anyhow!(NOT_RUNNING))?;
        if !crate::platform::process_alive(pid) {
            bail!(NOT_RUNNING);
        }
        Ok(Self { port, token })
    }

    /// Sends one command (`{"cmd":..,..}`; the token is added) and returns the reply, or its
    /// `error` as an `Err`. Blocks as long as the command runs (a transfer, a question to a
    /// user, an inbox wait). The receiver first proves it knows the token (`hello` →
    /// [`server_proof`]); nothing else is sent to a listener that cannot.
    pub fn request(&self, cmd: Value) -> Result<Value> {
        let Value::Object(mut map) = cmd else {
            bail!("a command is a JSON object");
        };
        map.insert("token".into(), Value::String(self.token.clone()));
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
            .map_err(|_| anyhow!(NOT_RUNNING))?;
        let mut reader = BufReader::new(stream.try_clone()?);
        let nonce = new_token();
        stream.write_all(format!("{}\n", json!({"hello": nonce})).as_bytes())?;
        stream.set_read_timeout(Some(PRE_AUTH_DEADLINE))?;
        let mut hello = String::new();
        (&mut reader)
            .take(4096)
            .read_line(&mut hello)
            .map_err(|_| anyhow!(NOT_RUNNING))?;
        let proof = serde_json::from_str::<Value>(&hello)
            .ok()
            .and_then(|v| v["proof"].as_str().map(str::to_owned))
            .unwrap_or_default();
        if !tokens_equal(&proof, &server_proof(&self.token, &nonce)) {
            bail!("{NOT_RUNNING} (another program answers on its control port; nothing was sent)");
        }
        stream.set_read_timeout(None)?;
        let mut line = Value::Object(map).to_string();
        line.push('\n');
        stream.write_all(line.as_bytes())?;
        let mut answer = String::new();
        reader
            .take(64 << 20)
            .read_line(&mut answer)
            .context("reading the answer of the running Hoppy")?;
        if answer.is_empty() {
            bail!("the running Hoppy closed the connection without answering");
        }
        let v: Value = serde_json::from_str(&answer).context("invalid answer from Hoppy")?;
        if v["ok"].as_bool() == Some(true) {
            Ok(v)
        } else {
            bail!("{}", v["error"].as_str().unwrap_or("unknown error"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_file_means_not_running() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(CONTROL_FILE);
        // A port nobody listens on (bound then dropped).
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        write_control_file(&file, port, &new_token()).unwrap();
        let c = Client::from_file(&file).unwrap();
        let e = c.request(json!({"cmd": "status"})).unwrap_err();
        assert_eq!(e.to_string(), NOT_RUNNING);
        fs::write(&file, b"{}").unwrap();
        assert!(Client::from_file(&file).is_err());
        // A pid that is gone: not running, without connecting.
        #[cfg(unix)]
        {
            let mut child = std::process::Command::new("true").spawn().unwrap();
            let dead = child.id();
            child.wait().unwrap();
            let body = json!({"port": port, "token": new_token(), "pid": dead}).to_string();
            fs::write(&file, body).unwrap();
            let e = Client::from_file(&file).unwrap_err();
            assert_eq!(e.to_string(), NOT_RUNNING);
        }
        assert!(crate::platform::process_alive(std::process::id()));
        assert!(!crate::platform::process_alive(0));
    }

    #[test]
    fn client_refuses_a_listener_without_the_token() {
        // Another program on the stale port: it answers hello, but cannot prove the token.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut first = String::new();
            r.read_line(&mut first).unwrap();
            (&s).write_all(b"{\"ok\":true,\"proof\":\"00\"}\n").unwrap();
            let mut rest = String::new();
            let _ = r.read_line(&mut rest);
            (first, rest)
        });
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(CONTROL_FILE);
        write_control_file(&file, port, &new_token()).unwrap();
        let c = Client::from_file(&file).unwrap();
        let e = c
            .request(json!({"cmd": "send_message", "text": "secret"}))
            .unwrap_err();
        assert!(e.to_string().starts_with(NOT_RUNNING), "{e}");
        let (first, rest) = seen.join().unwrap();
        assert!(
            first.contains("hello") && !first.contains("token"),
            "{first}"
        );
        assert!(rest.is_empty(), "nothing after a failed proof: {rest}");
    }
}
