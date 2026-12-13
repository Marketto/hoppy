//! Request handlers ([`ControlState::handle`]) and the JSON views they answer with.

use super::*;

/// Who asked (`requested_by`), for consent and the `ai: off` rule. Unknown values count as
/// `"cli"`.
pub(super) fn requested_by(req: &Value) -> &str {
    match req["requested_by"].as_str() {
        Some(r @ ("ai" | "tray" | "cli")) => r,
        _ => "cli",
    }
}

pub(super) fn str_arg<'a>(req: &'a Value, key: &str) -> Result<&'a str> {
    req[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .with_context(|| format!("missing \"{key}\""))
}

pub(super) fn unix(t: std::time::SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// JSON view of a link (directions from this device): `files` (also as `dir`, older clients)
/// and `messages` (spec §8.6); `can_send`/`can_receive` are about files,
/// `can_send_messages`/`can_receive_messages` about messages (`ai` `off` = neither).
pub fn link_json(l: &Link) -> Value {
    let messages_on = l.ai != LinkAi::Off;
    json!({
        "id": l.id,
        "device_id": l.peer_id,
        "device_name": l.peer_name,
        "files": l.dir.as_str(),
        "messages": l.msg.as_str(),
        "dir": l.dir.as_str(),
        "ai": l.ai.as_str(),
        "summary": describe_link(LinkTerms::of(l)),
        "can_send": l.dir.can_send(),
        "can_receive": l.dir.can_receive(),
        "can_send_messages": messages_on && l.msg.can_send(),
        "can_receive_messages": messages_on && l.msg.can_receive(),
        "opened_by_me": l.opened_by_me,
        "created_unix": l.created_unix,
        "fingerprint": l.peer_fingerprint(),
    })
}

/// JSON view of an inbox entry (text as received: untrusted, not sanitized). `channel`:
/// `""` = default. A files note (`kind: "files"`) adds `names` (published, already cleaned
/// by spec §4) and `paths` (where they are on this computer).
pub fn message_json(e: &InboxEntry) -> Value {
    let mut v = json!({
        "seq": e.seq,
        "from_id": e.from_id,
        "from_name": e.from_name,
        "link_id": e.link_id,
        "channel": e.channel,
        "kind": e.kind.as_str(),
        "text": e.text,
        "received_unix": unix(e.received),
    });
    if let InboxKind::Files { names, dir } = &e.kind {
        v["names"] = json!(names);
        v["paths"] = json!(
            names
                .iter()
                .map(|n| dir.join(n).to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        );
    }
    v
}

/// The optional `channel` of a request (spec §8.5): `None` = default.
pub fn channel_arg(req: &Value) -> Result<Option<String>> {
    match &req["channel"] {
        Value::Null => Ok(None),
        Value::String(c) if c.is_empty() => Ok(None),
        Value::String(c) if hoppy_core::protocol::is_valid_channel(c) => Ok(Some(c.clone())),
        _ => bail!(
            "\"channel\" is 1 to {} characters among A-Z a-z 0-9 . _ -",
            hoppy_core::protocol::MAX_CHANNEL_LEN
        ),
    }
}

/// Where a send goes: a peer, and the link to use (if any).
struct Target {
    peer: Peer,
    link: Option<Link>,
}

impl ControlState {
    /// Answers one request (the token was checked already).
    pub fn handle(&self, req: &Value) -> Value {
        let cmd = req["cmd"].as_str().unwrap_or("");
        let result = match cmd {
            "status" => Ok(self.status()),
            "devices" => Ok(self.devices()),
            "links" => Ok(
                json!({"links": self.links().table.list().iter().map(link_json).collect::<Vec<_>>()}),
            ),
            "link_open" => self.link_open(req),
            "link_close" => self.link_close(req),
            "send_files" => self.send_files(req),
            "send_text" => self.send_text(req),
            "send_message" => self.send_message(req),
            "inbox" => self.inbox(req),
            "received" => self.received(req),
            "trusted" => Ok(self.trusted()),
            "forget" => self.forget(req),
            "verify_code" => self.verify_code(req),
            "update" => Ok(self.update(req)),
            "settings" => self.settings(),
            "settings_set" => self.settings_set(req),
            "" => Err(anyhow!("missing \"cmd\"")),
            other => Err(anyhow!("unknown command {other:?}")),
        };
        match result {
            Ok(Value::Object(mut map)) => {
                map.insert("ok".into(), Value::Bool(true));
                Value::Object(map)
            }
            Ok(other) => json!({"ok": true, "result": other}),
            Err(e) => err(format!("{e:#}")),
        }
    }

    fn status(&self) -> Value {
        let d = &self.local.device;
        json!({
            "version": env!("CARGO_PKG_VERSION"),
            "pid": std::process::id(),
            "device": {"id": d.id, "name": d.name, "platform": d.platform},
            "fingerprint": self.local.fingerprint(),
            "receiving": self.discovery.transfer_port() != 0,
            "receive_dir": self.receive_dir().map(|d| shown_path(&d)),
            // v1 sessions are always encrypted (ADR 0010); plaintext only with v0 devices.
            "encryption": {"protocol": "v1 Noise XX", "plaintext_with_old_devices": self.local.policy.allow_plaintext},
            "update": self.update_known().map(|u| update_json(&u)),
            "links": self.links().table.list().len(),
            "inbox_last_seq": self.links().inbox.last_seq(),
            // Devices whose messages without a link arrive here without asking until this
            // process exits (the local user's "don't ask again"; memory only).
            "messages_auto": self.links().message_trust.ids(),
        })
    }

    fn device_json(&self, p: &Peer) -> Value {
        let entry = self.local.trust.get(&p.device.id);
        let trust = match &entry {
            None => "new",
            Some(e) if e.verified => "verified",
            Some(_) => "known",
        };
        let link = self.links().table.for_peer(&p.device.id);
        json!({
            "id": p.device.id,
            "name": p.device.name,
            "platform": p.device.platform,
            "addr": p.addr.to_string(),
            "trust": trust,
            "verified": entry.as_ref().is_some_and(|e| e.verified),
            "encrypted": p.crypto.unwrap_or(0) >= 1,
            "links": p.supports_links(),
            "link_id": link.map(|l| l.id),
            "messages_auto": self.links().message_trust.ids().contains(&p.device.id),
        })
    }

    fn devices(&self) -> Value {
        let list: Vec<Value> = self
            .discovery
            .peers()
            .iter()
            .filter(|p| !p.device.id.is_empty() && p.device.id != self.local.device.id)
            .map(|p| self.device_json(p))
            .collect();
        json!({"devices": list})
    }

    /// What this device remembers about `id`: `(None, "")` = never seen. A discovered peer
    /// has not proven its key yet, so this is the pinned entry for its id (a session with
    /// another key is refused as KeyChanged before anything is sent).
    pub(super) fn trust_of(&self, id: &str) -> (Option<TrustState>, String) {
        match self.local.trust.get(id) {
            None => (None, String::new()),
            Some(e) => (
                Some(if e.verified {
                    TrustState::Verified
                } else {
                    TrustState::Known
                }),
                e.fingerprint,
            ),
        }
    }

    /// Known/Verified in the trust store, or with an open link (whose key is pinned).
    pub(super) fn is_trusted(&self, id: &str) -> bool {
        !id.is_empty()
            && (self.local.trust.get(id).is_some() || self.links().table.for_peer(id).is_some())
    }

    /// A discovered device by exact id, or by (case-insensitive) name; waits up to
    /// [`FIND_WAIT`] for it to show up. Names come from unauthenticated datagrams, so a
    /// trusted device ([`Self::is_trusted`]) wins over unknown namesakes (for every
    /// requester), two trusted namesakes need the id, and an AI (`by == "ai"`) never gets a
    /// new device by name: it must give the exact id.
    pub(super) fn find_peer(&self, wanted: &str, by: &str) -> Result<Peer> {
        let w = wanted.to_lowercase();
        let deadline = Instant::now() + FIND_WAIT;
        let mut refreshed = false;
        loop {
            let peers = self.discovery.peers();
            if let Some(p) = peers
                .iter()
                .find(|p| !p.device.id.is_empty() && p.device.id == wanted)
            {
                return Ok(p.clone());
            }
            let (trusted, unknown): (Vec<&Peer>, Vec<&Peer>) = peers
                .iter()
                .filter(|p| !p.device.id.is_empty() && p.device.name.to_lowercase() == w)
                .partition(|p| self.is_trusted(&p.device.id));
            match trusted.len() {
                1 => return Ok(trusted[0].clone()),
                0 => {}
                _ => bail!(
                    "several known devices are called {:?}: use the id (see `hoppy link \
                     devices`)",
                    display_name(wanted)
                ),
            }
            if by != "ai" {
                match unknown.len() {
                    1 => return Ok(unknown[0].clone()),
                    0 => {}
                    _ => bail!(
                        "several devices are called {:?}: use the id (see `hoppy link devices`)",
                        display_name(wanted)
                    ),
                }
            }
            if Instant::now() >= deadline {
                if !unknown.is_empty() {
                    bail!(
                        "{:?} is a new device (never used from this computer): an AI may address \
                         it only by its exact id (see list_devices), and the user should verify \
                         it first",
                        display_name(wanted)
                    );
                }
                bail!(
                    "no nearby device called {:?} (is Hoppy open there, on the same network?)",
                    display_name(wanted)
                );
            }
            if !refreshed {
                self.discovery.refresh();
                refreshed = true;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// The peer of a known link (it must still be discovered to reach it).
    fn link_peer(&self, link: &Link) -> Result<Peer> {
        self.find_peer(&link.peer_id, "cli").with_context(|| {
            format!(
                "{} is not reachable now (switched off or out of the network?)",
                display_name(&link.peer_name)
            )
        })
    }

    /// `to` (link id or device), or `link`, or `device`.
    fn target(&self, req: &Value) -> Result<Target> {
        let table = &self.links().table;
        if let Some(id) = req["link"].as_str() {
            let link = table
                .get(id)
                .with_context(|| format!("no open link {id} (see `hoppy link list`)"))?;
            return Ok(Target {
                peer: self.link_peer(&link)?,
                link: Some(link),
            });
        }
        let wanted = match req["device"].as_str() {
            Some(d) => d,
            None => str_arg(req, "to").context("missing \"to\" (a device or a link id)")?,
        };
        if let Some(link) = table.get(wanted) {
            return Ok(Target {
                peer: self.link_peer(&link)?,
                link: Some(link),
            });
        }
        let peer = self.find_peer(wanted, requested_by(req))?;
        let link = table.for_peer(&peer.device.id);
        Ok(Target { peer, link })
    }

    fn link_open(&self, req: &Value) -> Result<Value> {
        let by = requested_by(req);
        let device = str_arg(req, "device")?;
        let terms = link_terms_arg(req)?;
        let peer = self.find_peer(device, by)?;
        if !peer.supports_links() {
            bail!(
                "{} does not support links (older Hoppy, or not encrypted)",
                display_name(&peer.device.name)
            );
        }
        // ADR 0012 point 3: never silent, whoever asked, unless the user ticked "don't ask
        // again until Hoppy closes" for this device (same key) and these options (files,
        // messages and AI mode); spec §8.4: show the trust state. A combination an older peer
        // cannot take (spec §8.6) is refused before asking.
        let id = hoppy_core::links::new_link_id();
        hoppy_core::link_open_field(
            &id,
            &display_name(&peer.device.name),
            peer.links,
            terms.files,
            terms.messages,
            terms.ai,
        )
        .map_err(friendly)?;
        let (trust, fingerprint) = self.trust_of(&peer.device.id);
        let what = Allow::Link(terms);
        if !self.allowed.allows(&what, &peer.device.id, &fingerprint) {
            match self
                .ui
                .confirm_ai_link(&peer, terms, by, trust, &fingerprint)
            {
                Consent::No => {
                    bail!("not allowed on this device: the user said no (or did not answer)")
                }
                Consent::Yes => {}
                Consent::YesUntilExit => self.allowed.allow(what, &peer.device.id, &fingerprint),
            }
        }
        let mut code = None;
        let outcome = open_link_split(
            &peer,
            &self.local,
            Some(&self.discovery),
            terms.files,
            terms.messages,
            terms.ai,
            &mut |p| {
                if let Progress::Session(s) = p {
                    code = s.sas.as_ref().map(|s| s.text.clone());
                    self.note_session(&s);
                }
            },
        )
        .map_err(friendly)?;
        match outcome {
            LinkOpenOutcome::Opened(link) => {
                self.ui.link_opened(&link);
                let mut v = json!({"link": link_json(&link)});
                if let Some(code) = code {
                    v["code"] = Value::String(code);
                }
                Ok(v)
            }
            LinkOpenOutcome::Declined(reason) => bail!(
                "{} declined the link ({})",
                display_name(&peer.device.name),
                peer_reason(reason.as_deref())
            ),
        }
    }

    fn link_close(&self, req: &Value) -> Result<Value> {
        let table = &self.links().table;
        let wanted = match req["id"].as_str() {
            Some(id) => id,
            None => str_arg(req, "device").context("missing \"id\" (a link id or a device)")?,
        };
        let w = wanted.to_lowercase();
        let link = table
            .get(wanted)
            .or_else(|| {
                table
                    .list()
                    .into_iter()
                    .find(|l| l.peer_id == wanted || l.peer_name.to_lowercase() == w)
            })
            .with_context(|| format!("no open link {wanted:?} (see `hoppy link list`)"))?;
        let told = match self.link_peer(&link) {
            Ok(peer) => close_link(
                &link.id,
                &peer,
                &self.local,
                Some(&self.discovery),
                &mut |_| {},
            )
            .is_ok(),
            Err(_) => false,
        };
        // close_link forgets it first; make sure it is gone even if the peer is not around.
        table.remove(&link.id, LinkEnd::Closed);
        self.ui.link_closed(&link);
        Ok(json!({"closed": link.id, "device_name": link.peer_name, "peer_told": told}))
    }

    /// The link to send files (`message: false`) or a message on, if it lets this device
    /// send them (spec §8.6; else a normal offer is used).
    fn sending_link(target: &Target, message: bool) -> Option<&Link> {
        target.link.as_ref().filter(|l| {
            if message {
                l.msg.can_send()
            } else {
                l.dir.can_send()
            }
        })
    }

    fn send_files(&self, req: &Value) -> Result<Value> {
        let channel = channel_arg(req)?;
        let raw = req["paths"]
            .as_array()
            .filter(|a| !a.is_empty())
            .context("missing \"paths\" (absolute file paths)")?;
        let mut paths = Vec::new();
        for p in raw {
            let p = PathBuf::from(p.as_str().context("\"paths\" are strings")?);
            if !p.is_absolute() {
                bail!("{} is not an absolute path", p.display());
            }
            if !p.is_file() {
                bail!(
                    "{} is not a file (folders arrive in a later version)",
                    p.display()
                );
            }
            paths.push(p);
        }
        let target = self.target(req)?;
        if let Some(l) = &target.link
            && !l.dir.can_send()
            && req["link"].is_string()
        {
            bail!(
                "link {} does not let this device send files to {} (files: {})",
                l.id,
                display_name(&l.peer_name),
                way_words(l.dir)
            );
        }
        let link = Self::sending_link(&target, false);
        self.check_ai_allowed(req, &target.peer, link)?;
        if requested_by(req) == "ai" {
            paths = self.confirm_ai_send(req, &target.peer, link, &paths)?;
        }
        self.deliver(&target, link, channel.as_deref(), &paths)
    }

    /// `send_text`: the text becomes one file (`crate::textfile`) sent like `send_files`, in
    /// a private temporary folder removed when this returns. An AI's text is its own content,
    /// not a file from disk: no project-folder check, but on a link whose AI mode is not
    /// `auto` the local user confirms it ([`Self::confirm_ai_text`]).
    fn send_text(&self, req: &Value) -> Result<Value> {
        let channel = channel_arg(req)?;
        let text = req["text"].as_str().context("missing \"text\"")?;
        let name = match &req["name"] {
            Value::Null => "",
            v => v.as_str().context("\"name\" is a string")?,
        };
        crate::textfile::check_text(text)?;
        let default = crate::textfile::default_name_now();
        crate::textfile::file_name(name, &default)?;
        let target = self.target(req)?;
        if let Some(l) = &target.link
            && !l.dir.can_send()
            && req["link"].is_string()
        {
            bail!(
                "link {} does not let this device send files to {} (files: {})",
                l.id,
                display_name(&l.peer_name),
                way_words(l.dir)
            );
        }
        let link = Self::sending_link(&target, false);
        self.check_ai_allowed(req, &target.peer, link)?;
        let file = crate::textfile::TextFile::create(name, text, &default)?;
        if requested_by(req) == "ai" {
            self.confirm_ai_text(&target.peer, link, file.name(), file.len())?;
        }
        let mut reply = self.deliver(
            &target,
            link,
            channel.as_deref(),
            &[file.path().to_path_buf()],
        )?;
        reply["name"] = json!(file.name());
        reply["bytes"] = json!(file.len());
        Ok(reply)
    }

    /// Sends `paths` on `link` (no question on the other side when it allows it) or as an
    /// ordinary offer (on `channel` if given).
    fn deliver(
        &self,
        target: &Target,
        link: Option<&Link>,
        channel: Option<&str>,
        paths: &[PathBuf],
    ) -> Result<Value> {
        let name = display_name(&target.peer.device.name);
        match link {
            Some(l) => {
                let out = send_files_on_link(
                    &l.id,
                    &target.peer,
                    &self.local,
                    Some(&self.discovery),
                    channel,
                    paths,
                    &mut |_| {},
                )
                .map_err(friendly)?;
                link_result(out, &name, &l.id)?;
                Ok(
                    json!({"delivered": true, "via": "link", "link_id": l.id, "device_name": name, "files": paths.len()}),
                )
            }
            None => {
                let d = Some(&*self.discovery);
                let out = match channel {
                    Some(c) => {
                        send_files_on_channel(c, &target.peer, &self.local, d, paths, &mut |p| {
                            self.note_progress(p)
                        })
                    }
                    None => send_to_peer(&target.peer, &self.local, d, paths, &mut |p| {
                        self.note_progress(p)
                    }),
                }
                .map_err(friendly)?;
                if let SendOutcome::Declined(r) = out {
                    bail!("{name} declined ({})", peer_reason(r.as_deref()));
                }
                Ok(
                    json!({"delivered": true, "via": "offer", "device_name": name, "files": paths.len()}),
                )
            }
        }
    }

    fn send_message(&self, req: &Value) -> Result<Value> {
        let text = req["text"].as_str().context("missing \"text\"")?;
        let channel = channel_arg(req)?;
        let kind = match req["kind"].as_str() {
            Some("prompt") => TextKind::Prompt,
            _ => TextKind::Text,
        };
        let target = self.target(req)?;
        let link = Self::sending_link(&target, true);
        if link.is_none()
            && let Some(l) = &target.link
            && req["link"].is_string()
        {
            bail!(
                "link {} does not let this device send messages to {} (messages: {})",
                l.id,
                display_name(&l.peer_name),
                way_words(l.msg)
            );
        }
        self.check_ai_allowed(req, &target.peer, link)?;
        let name = display_name(&target.peer.device.name);
        let out = send_message(
            &target.peer,
            &self.local,
            Some(&self.discovery),
            link.map(|l| l.id.as_str()),
            channel.as_deref(),
            kind,
            text,
            // Without a link the other user is asked, with the code on screen.
            &mut |p| {
                if link.is_none() {
                    self.note_progress(p)
                }
            },
        )
        .map_err(friendly)?;
        let link_id = link.map(|l| l.id.clone()).unwrap_or_default();
        link_result(out, &name, &link_id)?;
        Ok(json!({
            "delivered": true,
            "via": if link.is_some() { "link" } else { "offer" },
            "link_id": link.map(|l| l.id.clone()),
            "device_name": name,
        }))
    }

    fn inbox(&self, req: &Value) -> Result<Value> {
        let inbox = &self.links().inbox;
        let after = req["after"].as_u64().unwrap_or(0);
        let wait = Duration::from_millis(req["wait_ms"].as_u64().unwrap_or(0).min(MAX_WAIT_MS));
        let channel = channel_arg(req)?;
        let found = if req["consume"].as_bool() == Some(true) {
            // One reader per channel (spec §8.5): taken entries go to nobody else.
            inbox.take(channel.as_deref().unwrap_or(""), wait)
        } else if let Some(c) = &channel {
            // A UI view of one channel: nothing is taken.
            let deadline = Instant::now() + wait;
            let mut cursor = after;
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                let batch = inbox.wait_since(cursor, left);
                cursor = batch.last().map_or(cursor, |e| e.seq);
                let mine: Vec<InboxEntry> = batch.into_iter().filter(|e| &e.channel == c).collect();
                if !mine.is_empty() || Instant::now() >= deadline {
                    break mine;
                }
            }
        } else if !wait.is_zero() {
            inbox.wait_since(after, wait)
        } else {
            inbox.since(after)
        };
        Ok(json!({
            "messages": found.iter().map(message_json).collect::<Vec<_>>(),
            "last_seq": inbox.last_seq(),
        }))
    }
}

fn link_result(out: LinkSendOutcome, name: &str, link_id: &str) -> Result<()> {
    match out {
        LinkSendOutcome::Delivered => Ok(()),
        LinkSendOutcome::Declined(r) => {
            let r = peer_reason(r.as_deref());
            let hint = if r == "link_direction" {
                ": the link does not allow this direction"
            } else {
                ""
            };
            bail!("{name} declined ({r}){hint}")
        }
        LinkSendOutcome::LinkUnknown => bail!(
            "{name} no longer knows link {link_id} (it restarted or closed it): open a new link"
        ),
    }
}

/// A decline reason sent by the other device: untrusted, shown short and clean.
fn peer_reason(r: Option<&str>) -> String {
    let r = crate::display_text(r.unwrap_or(""), 64);
    if r.is_empty() { "no reason".into() } else { r }
}

/// Core errors with the hints the CLI gives elsewhere.
fn friendly(e: Error) -> anyhow::Error {
    match e {
        Error::Unreachable(detail) => anyhow!(
            "cannot reach the device ({detail}): check that Hoppy is open there, on the same \
             network (Windows: `hoppy firewall --fix` there)"
        ),
        Error::KeyChanged(name) => {
            let name = display_name(&name);
            anyhow!(
                "the security key of {name} has changed: nothing was sent (if it was reinstalled, \
             `hoppy trust forget \"{name}\"`; otherwise someone may be pretending to be it)"
            )
        }
        other => anyhow!(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::test_util::*;

    #[test]
    fn names_prefer_trusted_devices_and_ai_needs_an_id_for_new_ones() {
        let ui = Arc::new(FakeUi::default());
        let st = state_with(ui.clone());
        let _n = [
            neighbour(&st, "twin-new", "Twin"),
            neighbour(&st, "twin-known", "Twin"),
            neighbour(&st, "solo-new", "Solo"),
            neighbour(&st, "pair-1", "Pair"),
            neighbour(&st, "pair-2", "Pair"),
        ];
        wait_peers(&st, 5);
        pin(&st, "twin-known", "Twin", "aa11");
        pin(&st, "pair-1", "Pair", "bb22");
        pin(&st, "pair-2", "Pair", "cc33");
        // A trusted device wins over an unknown namesake, for every requester.
        for by in ["ai", "cli"] {
            assert_eq!(st.find_peer("twin", by).unwrap().device.id, "twin-known");
        }
        // Two trusted namesakes: ask for the id.
        let e = st.find_peer("Pair", "cli").unwrap_err();
        assert!(e.to_string().contains("use the id"), "{e}");
        // A new device: the CLI may use its name, an AI only its exact id.
        assert_eq!(st.find_peer("solo", "cli").unwrap().device.id, "solo-new");
        let e = st.find_peer("Solo", "ai").unwrap_err();
        assert!(e.to_string().contains("exact id"), "{e}");
        assert_eq!(
            st.find_peer("solo-new", "ai").unwrap().device.id,
            "solo-new"
        );

        // link_open shows the trust state to the local user (who says no here).
        let e = st
            .handle(&json!({"cmd": "link_open", "device": "Twin", "requested_by": "ai"}))
            .to_string();
        assert!(e.contains("said no"), "{e}");
        let e = st
            .handle(&json!({"cmd": "link_open", "device": "solo-new", "requested_by": "ai"}))
            .to_string();
        assert!(e.contains("said no"), "{e}");
        assert_eq!(
            *ui.asked.lock().unwrap(),
            ["twin-known:ai:Some(Known):aa11", "solo-new:ai:None:"]
        );
    }
}
