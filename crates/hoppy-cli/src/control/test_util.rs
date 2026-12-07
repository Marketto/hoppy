//! Fixtures shared by the control channel tests.

use super::*;
use hoppy_core::{DeviceInfo, DiscoveryConfig, Links, PeerKey};
use std::sync::Mutex;

#[derive(Default)]
pub(super) struct FakeUi {
    pub(super) answer: Mutex<Consent>,
    pub(super) asked: Mutex<Vec<String>>,
    /// `receive_dir`.
    pub(super) dir: Mutex<Option<PathBuf>>,
    /// `update_status`.
    pub(super) update: Mutex<Option<UpdateStatus>>,
    /// `can_confirm_code`.
    pub(super) codes: AtomicBool,
    /// `settings_changed` calls.
    pub(super) settings: AtomicUsize,
}

impl ControlUi for FakeUi {
    fn confirm_ai_link(
        &self,
        d: &Peer,
        _: LinkTerms,
        by: &str,
        trust: Option<TrustState>,
        fp: &str,
    ) -> Consent {
        self.asked
            .lock()
            .unwrap()
            .push(format!("{}:{by}:{trust:?}:{fp}", d.device.id));
        *self.answer.lock().unwrap()
    }

    /// `files:ID:AI|none:N:OUTSIDE NAMES:remember`.
    fn confirm_ai_files(&self, d: &Peer, ask: &AiFiles) -> Consent {
        let outside: Vec<String> = ask
            .outside
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        self.asked.lock().unwrap().push(format!(
            "files:{}:{}:{}:{}:{}",
            d.device.id,
            ask.link_ai.map_or("none", LinkAi::as_str),
            ask.paths.len(),
            outside.join(","),
            ask.can_remember
        ));
        *self.answer.lock().unwrap()
    }

    fn receive_dir(&self) -> Option<PathBuf> {
        self.dir.lock().unwrap().clone()
    }

    fn update_status(&self) -> Option<UpdateStatus> {
        self.update.lock().unwrap().clone()
    }

    /// `forget:ID:BY`.
    fn confirm_forget(&self, id: &str, _: &TrustEntry, by: &str) -> Consent {
        self.asked.lock().unwrap().push(format!("forget:{id}:{by}"));
        *self.answer.lock().unwrap()
    }

    fn can_confirm_code(&self) -> bool {
        self.codes.load(Ordering::SeqCst)
    }

    /// `code:ID:EMOJI`.
    fn confirm_code(&self, d: &PeerKey, sas: &Sas) -> Consent {
        self.asked
            .lock()
            .unwrap()
            .push(format!("code:{}:{}", d.id, sas.text));
        *self.answer.lock().unwrap()
    }

    fn settings_changed(&self) {
        self.settings.fetch_add(1, Ordering::SeqCst);
    }
}

pub(super) fn device(id: &str, name: &str) -> DeviceInfo {
    DeviceInfo {
        id: id.into(),
        name: name.into(),
        platform: "linux".into(),
    }
}

pub(super) fn state_with(ui: Arc<FakeUi>) -> Arc<ControlState> {
    let me = device("me-id", "Me");
    let mut cfg = DiscoveryConfig::new(me.clone(), 0);
    cfg.use_multicast = false;
    cfg.bind_port = 0;
    cfg.links = true;
    let discovery = Arc::new(Discovery::start(cfg).unwrap());
    let local = Local::ephemeral(me).with_links(Links::new());
    Arc::new(ControlState::new(discovery, local, ui).unwrap())
}

pub(super) fn state() -> Arc<ControlState> {
    state_with(Arc::new(FakeUi::default()))
}

/// A discovery-only node announcing `id`/`name` to `st` (kept alive by the caller).
pub(super) fn neighbour(st: &ControlState, id: &str, name: &str) -> Discovery {
    let mut cfg = DiscoveryConfig::new(device(id, name), 1);
    cfg.use_multicast = false;
    cfg.bind_port = 0;
    cfg.links = true;
    cfg.seeds = vec![SocketAddr::from((
        Ipv4Addr::LOCALHOST,
        st.discovery.local_port(),
    ))];
    Discovery::start(cfg).unwrap()
}

pub(super) fn wait_peers(st: &ControlState, n: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while st.discovery.peers().len() < n {
        assert!(Instant::now() < deadline, "peers never showed up");
        thread::sleep(Duration::from_millis(20));
    }
}

pub(super) fn pin(st: &ControlState, id: &str, name: &str, fp: &str) {
    st.local
        .trust
        .pin(&PeerKey::new(&device(id, name), fp.into()))
        .unwrap();
}
