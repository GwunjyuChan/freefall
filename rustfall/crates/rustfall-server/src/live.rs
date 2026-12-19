//! Live mode in a session (live_start, live_stop, live_act and ax_query in
//! server/session.py): the session is the agent's [`LiveHost`].

use std::sync::{Arc, Weak};
use std::time::Duration;

use rustfall_brain::decide::{Decider, decider_spec, get_decider};
use rustfall_brain::screen::{FrameRing, FrameSource};
use rustfall_config::{Env, split_spec};
use rustfall_live::agent::{LiveAgent, LiveHost};
use rustfall_live::base::BoxFut;
use rustfall_live::resolve::{AxSource, Element, ProviderGrounder, Resolver};
use rustfall_live::{LiveBackend, make_backend};
use serde_json::{Value, json};

use crate::protocol::{VOICE_OUT, hex_id};
use crate::session::{DRY_RUN_ONLY, Session, scripted, voice_stays_local};

/// Refused because "voice stays on this Mac" is on.
pub const VOICE_STAYS_LOCAL: &str = "Voice stays on this Mac is on: Live mode would stream your voice to its model";

/// The session as the live agent sees it: weak, so the agent never keeps a
/// closed session alive.
struct SessionHost(Weak<Session>);

impl SessionHost {
    fn s(&self) -> Option<Arc<Session>> {
        self.0.upgrade()
    }
}

impl LiveHost for SessionHost {
    fn emit(&self, kind: &str, data: Value) {
        if let Some(s) = self.s() {
            s.emit(kind, data);
        }
    }

    fn emit_voice(&self, pcm: &[u8]) {
        if let Some(s) = self.s() {
            s.emit_media(VOICE_OUT, pcm);
        }
    }

    fn now(&self) -> f64 {
        self.s().map_or(0.0, |s| s.clock.now())
    }

    fn ring(&self) -> Arc<FrameRing> {
        self.s().map_or_else(|| Arc::new(FrameRing::new(1)), |s| s.ring.clone())
    }

    fn live_act(&self, lines: Vec<String>) -> BoxFut<'_, Vec<String>> {
        Box::pin(async move {
            match self.s() {
                Some(s) => s.live_act(lines).await,
                None => vec!["error: session closed".into()],
            }
        })
    }

    fn delegate(&self, text: &str) -> Result<Value, String> {
        let s = self.s().ok_or("session closed")?;
        s.start(text, None, false).map_err(|e| e.why())
    }

    fn wait_idle(&self) -> BoxFut<'_, ()> {
        Box::pin(async move {
            while let Some(s) = self.s() {
                if !s.has_job() {
                    return;
                }
                drop(s);
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
    }

    fn task(&self, id: i64) -> Option<Value> {
        self.s()?.task_described(id)
    }

    fn add_task(&self, text: &str) -> Result<i64, String> {
        let s = self.s().ok_or("session closed")?;
        let id = s.add_task(text)?;
        s.publish_tasks();
        Ok(id)
    }

    fn task_list(&self) -> Vec<Value> {
        match self.s().map(|s| s.task_list()) {
            Some(Value::Array(a)) => a,
            _ => Vec::new(),
        }
    }

    fn stop(&self) -> BoxFut<'_, ()> {
        Box::pin(async move {
            if let Some(s) = self.s() {
                s.stop(true).await;
            }
        })
    }

    fn live_closed(&self, id: u64) -> BoxFut<'_, ()> {
        Box::pin(async move {
            if let Some(s) = self.s()
                && s.live().is_some_and(|a| a.id == id)
            {
                s.live_stop(true, true).await;
            }
        })
    }
}

/// The client's accessibility elements through `ax.query`.
struct SessionAx(Weak<Session>);

impl AxSource for SessionAx {
    fn query(&self) -> BoxFut<'_, Option<Vec<Element>>> {
        Box::pin(async move { self.0.upgrade()?.ax_query().await })
    }
}

impl Session {
    /// Actionable elements of the session's target app (only that app when
    /// one is set; the frontmost app only without a target), in frame px.
    /// None: the client did not answer.
    pub async fn ax_query(&self) -> Option<Vec<Element>> {
        let key = format!("ax_{}", hex_id());
        let reply = self.request(&key, "ax.query", 2.0, json!({"query_id": key})).await?;
        let els = reply.get("elements").and_then(Value::as_array)?;
        Some(els.iter().filter_map(|e| e.as_object().cloned()).collect())
    }

    /// Start Live: the backend, the resolver and the agent. The client gets
    /// a `live.state` either way; Err carries the reason it was refused.
    pub async fn live_start(self: &Arc<Self>, provider: Option<&str>, speak: bool) -> Result<(), String> {
        if self.live().is_some() {
            return Ok(());
        }
        let cfg = self.config();
        let spec = provider
            .filter(|p| !p.is_empty())
            .unwrap_or(&cfg.live_provider)
            .to_string();
        if voice_stays_local(cfg) && split_spec(&spec).0 != "fake" {
            // Live streams the microphone to its model; "voice stays on this
            // Mac" (stt = whisper-local) rules that out, so refuse in code.
            let error = self.lang().tr(VOICE_STAYS_LOCAL);
            self.emit("live.state", json!({"on": false, "provider": spec, "error": error}));
            return Err("live mode is off while voice stays on this Mac".into());
        }
        let secrets = self.cfg.secrets();
        let redact = |t: &str| rustfall_llm::redact::redact(t, &secrets);
        let mut backend: Option<Arc<dyn LiveBackend>> = None;
        let started = async {
            let env: &dyn Env = self.cfg.env.as_ref();
            let b = make_backend(&spec, cfg, env, cfg.live_silence_ms)?;
            backend = Some(b.clone());
            // A grounder that cannot be built leaves the accessibility tiers.
            let grounder = (!cfg.grounder.is_empty())
                .then(|| rustfall_llm::get_provider(&cfg.grounder, cfg, env).ok())
                .flatten()
                .map(ProviderGrounder::new);
            let ax: Option<Arc<dyn AxSource>> = self
                .has_capability("ax.query")
                .then(|| Arc::new(SessionAx(Arc::downgrade(self))) as Arc<dyn AxSource>);
            let decider: Option<Arc<dyn Decider>> = get_decider(&decider_spec(cfg, env), cfg, env).ok();
            let elements = self.target_app().is_some().then(|| self.elements.clone());
            let ring = self.ring.clone();
            let resolver = Resolver::new(ax, grounder, Box::new(move || ring.newest()), decider.clone(), elements);
            let host: Arc<dyn LiveHost> = Arc::new(SessionHost(Arc::downgrade(self)));
            let agent = LiveAgent::new(host, b, Arc::new(resolver), decider, speak);
            agent.start().await?;
            Ok::<_, String>(agent)
        }
        .await;
        let agent = match started {
            Ok(a) => a,
            Err(e) => {
                // Say why (no key, a dead proxy) instead of a bare "cannot start".
                let reason: String = redact(&e).split_whitespace().collect::<Vec<_>>().join(" ");
                let reason = self
                    .lang()
                    .tr(&rustfall_brain::commands::text::take_chars(&reason, 300));
                eprintln!("Live startup failed: {reason}");
                let name = match &backend {
                    Some(b) => {
                        let n = b.name();
                        b.close().await;
                        n
                    }
                    None => spec.clone(),
                };
                self.emit(
                    "live.state",
                    json!({"on": false, "provider": redact(&name), "error": reason}),
                );
                return Err(reason);
            }
        };
        let (name, fps) = (agent.backend.name(), agent.backend.max_fps());
        self.set_live(Some(agent));
        self.clear_talk_audio();
        self.emit(
            "live.state",
            json!({"on": true, "provider": name, "fps": fps, "audio_rate": 24000}),
        );
        self.label("Listening");
        Ok(())
    }

    /// End Live. `disconnected`: the provider closed it.
    pub async fn live_stop(&self, notify: bool, disconnected: bool) {
        let Some(agent) = self.take_live() else { return };
        agent.close().await;
        // A replacement may have started while the old backend was closing.
        if notify && self.live().is_none() {
            let mut data = json!({"on": false, "provider": agent.backend.name()});
            if disconnected {
                data["error"] = json!(self.lang().tr("live session closed"));
            }
            self.emit("live.state", data);
        }
    }

    /// Live tool `act`: the same path as MCP act (safety gate, modes). Takes
    /// the one acting turn before the first await, so no typed task, instant
    /// command or delegate starts while this line is in flight.
    pub async fn live_act(self: &Arc<Self>, lines: Vec<String>) -> Vec<String> {
        let Some(_turn) = self.take_acting_turn() else {
            return vec!["busy: a delegated task is running (task stop to cancel it)".into()];
        };
        async {
            let mode = self.mode();
            if let Err(e) = self.validate_mode(&mode) {
                return vec![format!("error: {e}")];
            }
            if self.live().is_some_and(|a| scripted(&a.backend.name())) && !self.scripted_ok(&mode) {
                return vec![format!("denied: {DRY_RUN_ONLY}")];
            }
            if let Err(e) = self.wait_fresh().await {
                return vec![format!("error: {e}")];
            }
            let out = match self.brain(false) {
                Ok(b) => b.raw(&lines).await.unwrap_or_else(|e| vec![format!("error: {e}")]),
                Err(e) => vec![format!("error: {}", e.message())],
            };
            self.label("Listening");
            out
        }
        .await
    }
}
