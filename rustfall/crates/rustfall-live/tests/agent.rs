//! The live agent's tools and events on a scripted host (tests/test_live.py,
//! tests/test_live_agent_refs.py): no session, no network.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustfall_brain::elements::ElementStore;
use rustfall_brain::screen::{FrameRing, ScreenFrame};
use rustfall_live::agent::{LiveAgent, LiveHost};
use rustfall_live::base::BoxFut;
use rustfall_live::fake::FakeLiveBackend;
use rustfall_live::resolve::{AxSource, Element, Resolver};
use rustfall_live::{LiveBackend, LiveEvent};
use serde_json::{Map, Value, json};

fn fixture() -> Vec<Element> {
    let v = json!([
        {"role": "AXTextField", "placeholder": "Search", "id": "search-field", "x": 907, "y": 558, "w": 259, "h": 20},
        {"role": "AXButton", "label": "Search", "id": "search-button", "x": 1172, "y": 558, "w": 57, "h": 20},
        {"role": "AXButton", "title": "Jev result 1", "id": "result-1", "x": 907, "y": 612, "w": 90, "h": 16},
        {"role": "AXButton", "title": "Jev result 2", "id": "result-2", "x": 907, "y": 632, "w": 90, "h": 16},
    ]);
    v.as_array()
        .unwrap()
        .iter()
        .map(|e| e.as_object().unwrap().clone())
        .collect()
}

type Act = Box<dyn Fn(&str) -> String + Send + Sync>;

struct Host {
    ring: Arc<FrameRing>,
    emitted: Mutex<Vec<(String, Value)>>,
    acted: Mutex<Vec<String>>,
    act: Act,
    tasks: Mutex<Vec<String>>,
    stops: AtomicUsize,
}

impl Host {
    fn new(act: Act) -> Arc<Host> {
        let ring = Arc::new(FrameRing::new(4));
        let img = image::RgbImage::from_pixel(1280, 831, image::Rgb([0, 0, 0]));
        let mut buf = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut buf, image::ImageFormat::Jpeg)
            .unwrap();
        let frame = rustfall_llm::Frame {
            jpeg: Arc::new(buf.into_inner()),
            width: 1280,
            height: 831,
        };
        ring.push(ScreenFrame::new(frame, 0.0), None);
        Arc::new(Host {
            ring,
            emitted: Mutex::default(),
            acted: Mutex::default(),
            act,
            tasks: Mutex::default(),
            stops: AtomicUsize::new(0),
        })
    }

    fn ok() -> Arc<Host> {
        Host::new(Box::new(|l| format!("{l} (ok)")))
    }

    fn events(&self) -> Vec<(String, Value)> {
        self.emitted.lock().unwrap().clone()
    }
}

impl LiveHost for Host {
    fn emit(&self, kind: &str, data: Value) {
        self.emitted.lock().unwrap().push((kind.into(), data));
    }
    fn emit_voice(&self, _pcm: &[u8]) {
        self.emitted.lock().unwrap().push(("voice".into(), Value::Null));
    }
    fn now(&self) -> f64 {
        1000.0
    }
    fn ring(&self) -> Arc<FrameRing> {
        self.ring.clone()
    }
    fn live_act(&self, lines: Vec<String>) -> BoxFut<'_, Vec<String>> {
        Box::pin(async move {
            let mut out = Vec::new();
            for l in lines {
                self.acted.lock().unwrap().push(l.clone());
                out.push((self.act)(&l));
            }
            out
        })
    }
    fn delegate(&self, text: &str) -> Result<Value, String> {
        if text == "busy" {
            return Err("busy, stop the active task first".into());
        }
        self.tasks.lock().unwrap().push(text.into());
        Ok(json!({"task_id": 7, "state": "active"}))
    }
    fn wait_idle(&self) -> BoxFut<'_, ()> {
        Box::pin(async {})
    }
    fn task(&self, id: i64) -> Option<Value> {
        Some(json!({"task_id": id, "state": "done", "notes": ["first", "all done"]}))
    }
    fn add_task(&self, text: &str) -> Result<i64, String> {
        self.tasks.lock().unwrap().push(text.into());
        Ok(3)
    }
    fn task_list(&self) -> Vec<Value> {
        (1..=10).map(|i| json!({"task_id": i})).collect()
    }
    fn stop(&self) -> BoxFut<'_, ()> {
        self.stops.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {})
    }
    fn live_closed(&self, _id: u64) -> BoxFut<'_, ()> {
        Box::pin(async {})
    }
}

/// AX answers in turn (the last one repeats); counts the reads.
struct Ax(Mutex<Vec<Vec<Element>>>, AtomicUsize);

impl Ax {
    fn new(answers: Vec<Vec<Element>>) -> Arc<Ax> {
        Arc::new(Ax(Mutex::new(answers), AtomicUsize::new(0)))
    }
}

impl AxSource for Ax {
    fn query(&self) -> BoxFut<'_, Option<Vec<Element>>> {
        Box::pin(async move {
            self.1.fetch_add(1, Ordering::SeqCst);
            let mut a = self.0.lock().unwrap();
            if a.len() > 1 {
                Some(a.remove(0))
            } else {
                a.first().cloned()
            }
        })
    }
}

fn agent_with(host: Arc<Host>, ax: Option<Arc<dyn AxSource>>) -> (Arc<LiveAgent>, Arc<FakeLiveBackend>) {
    let ring = host.ring.clone();
    let resolver = Resolver::new(
        ax,
        None,
        Box::new(move || rustfall_brain::screen::FrameSource::newest(&*ring)),
        None,
        None,
    );
    let backend = Arc::new(FakeLiveBackend::new("fixture", None, 300, 0.0));
    let agent = LiveAgent::new(host, backend.clone(), Arc::new(resolver), None, false);
    (agent, backend)
}

fn agent(host: Arc<Host>) -> (Arc<LiveAgent>, Arc<FakeLiveBackend>) {
    agent_with(host, Some(Ax::new(vec![fixture()])))
}

fn lines(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[tokio::test]
async fn text_commands_keep_at_refs_and_emails_verbatim() {
    let (a, _) = agent(Host::ok());
    assert_eq!(a.tool_find("Search button").await["ref"], "t1");
    for line in [
        "type \"alice@t1\"",
        "type \"bob@t99, hi\"",
        "type \"ping @t1\"",
        "type 'ask @\"Search button\"'",
        "say \"Look at @t1\"",
    ] {
        assert_eq!(a.resolve_line(line).await.as_deref(), Ok(line));
    }
}

#[tokio::test]
async fn drag_and_point_resolve_their_targets() {
    let (a, _) = agent(Host::ok());
    assert_eq!(
        a.resolve_line("drag @\"search field\" @\"Search button\"")
            .await
            .as_deref(),
        Ok("drag 1036 568 1200 568")
    );
    assert_eq!(
        a.resolve_line("drag @t1 @t2").await.as_deref(),
        Ok("drag 1036 568 1200 568")
    );
    assert_eq!(a.resolve_line("point @t2").await.as_deref(), Ok("point 1200 568"));
    assert_eq!(
        a.resolve_line("point @\"search field\"").await.as_deref(),
        Ok("point 1036 568")
    );
    assert_eq!(
        a.resolve_line("point @t2 \"Press here, not @t1\"").await.as_deref(),
        Ok("point 1200 568 \"Press here, not @t1\"")
    );
    assert_eq!(
        a.resolve_line("point \"see @t1\"").await.as_deref(),
        Ok("point \"see @t1\"")
    );
    for bad in ["drag @t2 100 100", "drag 1200 568 100 100"] {
        let e = a.resolve_line(bad).await.unwrap_err();
        assert!(e.contains("raw coordinates"), "{bad}: {e}");
    }
}

#[tokio::test]
async fn act_rejects_raw_coordinates_and_unknown_refs() {
    let (a, _) = agent(Host::ok());
    let raw = a.tool_act(lines(&["click 100 100"])).await.unwrap();
    assert!(raw["ok"] == false && raw["error"].as_str().unwrap().contains("raw coordinates"));
    let r = a.tool_act(lines(&["click @t9"])).await.unwrap();
    assert!(r["ok"] == false && r["error"].as_str().unwrap().contains("unknown ref t9"));
    let found = a.tool_find("Search button").await;
    assert_eq!(
        (found["found"].clone(), found["via"].clone()),
        (json!(true), json!("ax"))
    );
    let by_ref = a
        .tool_act(lines(&[&format!("click @{}", found["ref"].as_str().unwrap())]))
        .await
        .unwrap();
    assert_eq!(by_ref["ok"], true);
    let near = a.tool_act(lines(&["click 1200 567"])).await.unwrap(); // within 16 px of a find result
    assert_eq!(near["ok"], true);
    let missing = a.tool_act(lines(&["click @\"the moon\""])).await.unwrap();
    assert_eq!(missing["error"], "could not find 'the moon' on screen");
    assert_eq!(
        a.tool_act(vec![]).await.unwrap(),
        json!({"ok": false, "error": "no lines"})
    );
}

#[tokio::test]
async fn find_circles_what_it_found() {
    let host = Host::ok();
    let (a, _) = agent(host.clone());
    a.tool_find("second result").await;
    let (kind, data) = &host.events()[0];
    assert_eq!(kind, "ink.draw");
    assert_eq!(data["params"], json!({"x": 938, "y": 626, "w": 28, "h": 28}));
    assert_eq!(
        a.tool_find("the moon").await,
        json!({"ok": true, "found": false, "target": "the moon"})
    );
}

#[tokio::test]
async fn act_stops_after_a_refused_line_but_not_after_typing_those_words() {
    let host = Host::new(Box::new(|l| {
        if l.starts_with("press") {
            format!("{l} (denied: risky element button \"Send (ok)\" (not confirmed))")
        } else {
            format!("{l} (ok)")
        }
    }));
    let (a, _) = agent(host.clone());
    let typed = a
        .tool_act(lines(&["type \"busy\"", "type \"error log\""]))
        .await
        .unwrap();
    assert_eq!(typed["ok"], true);
    assert_eq!(typed["done"].as_array().unwrap().len(), 2);
    let denied = a
        .tool_act(lines(&["type \"hello\"", "press return", "type \"after\""]))
        .await
        .unwrap();
    assert_eq!(denied["ok"], false);
    assert!(denied["error"].as_str().unwrap().contains("not confirmed"));
    assert_eq!(
        *host.acted.lock().unwrap(),
        ["type \"busy\"", "type \"error log\"", "type \"hello\"", "press return"]
    );
}

#[tokio::test]
async fn draw_draws_at_found_targets_and_never_acts() {
    let host = Host::new(Box::new(|l| {
        if l.starts_with("box") {
            format!("{l} (not drawn)")
        } else {
            format!("{l} (ok)")
        }
    }));
    let (a, _) = agent(host.clone());
    let circle = a.tool_draw(lines(&["circle @\"Search button\" 30"])).await.unwrap();
    assert_eq!(circle["ok"], true, "{circle}");
    assert_eq!(circle["done"][0], "circle 1200 568 30 (ok)");
    let click = a.tool_draw(lines(&["click 10 10"])).await.unwrap();
    assert_eq!(click["ok"], false);
    assert!(click["error"].as_str().unwrap().contains("not a draw line"));
    assert!(host.acted.lock().unwrap().iter().all(|l| !l.starts_with("click")));
}

#[tokio::test]
async fn an_interruption_discards_the_unfinished_reply() {
    for complete_after_interrupt in [false, true] {
        let host = Host::ok();
        let (a, _) = agent(host.clone());
        a.on_event(LiveEvent::TranscriptOut("click 10 10\ntype \"rm -rf ~\"\n".into()));
        a.on_event(LiveEvent::Interrupted);
        if complete_after_interrupt {
            a.on_event(LiveEvent::TurnComplete);
        }
        assert_eq!(a.agent_text(), "");
        a.on_event(LiveEvent::TranscriptOut("Okay, ".into()));
        a.on_event(LiveEvent::TranscriptOut("I stopped.".into()));
        a.on_event(LiveEvent::TurnComplete);
        let ev = host.events();
        assert_eq!(
            ev[1],
            (
                "live.activity".into(),
                json!({"who": "agent", "active": false, "interrupted": true})
            )
        );
        let finals: Vec<&Value> = ev
            .iter()
            .filter(|(k, d)| k == "live.transcript" && d["final"] == true)
            .map(|(_, d)| d)
            .collect();
        assert_eq!(
            finals,
            [&json!({"role": "agent", "text": "Okay, I stopped.", "final": true})]
        );
        assert_eq!(a.metrics().interrupts, 1);
        assert!(host.acted.lock().unwrap().is_empty(), "a discarded reply never runs");
        assert!(!a.trace().iter().any(|t| t.to_string().contains("rm -rf")));
    }
}

async fn results(b: &FakeLiveBackend, n: usize) -> Vec<(String, Value)> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let r = b.results.lock().unwrap().clone();
            if r.len() >= n {
                return r;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("tool results")
}

fn call(id: &str, name: &str, args: Value) -> LiveEvent {
    LiveEvent::ToolCall {
        call_id: id.into(),
        name: name.into(),
        args: args.as_object().cloned().unwrap_or_else(Map::new),
    }
}

#[tokio::test]
async fn tool_calls_answer_the_backend() {
    let host = Host::ok();
    let (a, b) = agent(host.clone());
    a.on_event(call("c1", "say", json!({"text": "hello"})));
    a.on_event(call("c2", "nope", json!({})));
    a.on_event(call("c3", "find", json!({"target": "x", "extra": 1})));
    a.on_event(call("c4", "act", json!({"lines": "press tab\n\n"})));
    let r = results(&b, 4).await;
    let by = |n: &str| r.iter().find(|(k, _)| k == n).unwrap().1.clone();
    assert_eq!(by("say"), json!({"ok": true}));
    assert_eq!(by("nope"), json!({"ok": false, "error": "unknown tool nope"}));
    assert!(
        by("find")["error"]
            .as_str()
            .unwrap()
            .starts_with("bad arguments: find() got an unexpected keyword argument 'extra'")
    );
    assert_eq!(by("act"), json!({"ok": true, "done": ["press tab (ok)"]}));
    assert!(host.events().iter().any(|(k, d)| k == "say" && d["text"] == "hello"));
    assert_eq!(a.metrics().tool_calls.len(), 4);
}

#[tokio::test]
async fn a_withdrawn_call_ends_without_a_reply_and_a_stop_answers_stopped() {
    let host = Host::ok();
    // AX never finds the target, so find waits out its 600 ms.
    let (a, b) = agent_with(host, Some(Ax::new(vec![vec![]])));
    a.on_event(call("c1", "find", json!({"target": "moon"})));
    tokio::time::sleep(Duration::from_millis(50)).await;
    a.on_event(LiveEvent::ToolCancel(vec!["c1".into()]));
    a.on_event(call("c2", "find", json!({"target": "moon"})));
    tokio::time::sleep(Duration::from_millis(50)).await;
    a.cancel_tools();
    let r = results(&b, 1).await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    let r2 = b.results.lock().unwrap().clone();
    assert_eq!(r, r2, "the withdrawn call never answered");
    assert_eq!(
        r,
        [("find".to_string(), json!({"ok": false, "error": "stopped by the user"}))]
    );
}

#[tokio::test]
async fn tasks_delegate_add_list_and_stop() {
    let host = Host::ok();
    let (a, b) = agent(host.clone());
    let d = a.tool_task("delegate", "book a table").await;
    assert_eq!(d["task_id"], 7);
    assert_eq!(a.tool_task("delegate", " ").await["error"], "delegate needs text");
    assert_eq!(
        a.tool_task("delegate", "busy").await["error"],
        "busy, stop the active task first"
    );
    assert_eq!(a.tool_task("add", "later").await, json!({"ok": true, "task_id": 3}));
    assert_eq!(a.tool_task("status", "").await["tasks"].as_array().unwrap().len(), 8);
    a.tool_task("stop", "").await;
    assert_eq!(host.stops.load(Ordering::SeqCst), 1);
    tokio::time::timeout(Duration::from_secs(2), async {
        while b.texts.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        b.texts.lock().unwrap()[0],
        "[Freefall note] Delegated task #7 ended (done): all done"
    );
}

#[tokio::test]
async fn frames_go_fast_while_the_user_talks() {
    let (a, _) = agent(Host::ok());
    assert_eq!(a.frame_gap(), 3.0);
    a.heard_voice();
    assert_eq!(a.frame_gap(), 1.0);
}

#[tokio::test]
async fn the_ax_poll_finds_a_target_that_appears_late() {
    let ax = Ax::new(vec![vec![], fixture()]);
    let r = Resolver::new(Some(ax.clone()), None, Box::new(|| None), None, None);
    let found = r.find("second result", Duration::from_millis(50)).await.unwrap();
    assert_eq!(found.via, "ax");
    assert_eq!(ax.1.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_matching_pushed_table_wakes_a_fresh_read_but_its_coordinates_are_not_used() {
    let store = Arc::new(ElementStore::default());
    let moved = {
        let mut f = fixture();
        f[3].insert("x".into(), json!(400));
        f
    };
    let ax = Ax::new(vec![vec![], moved]);
    let mut r = Resolver::new(Some(ax.clone()), None, Box::new(|| None), None, Some(store.clone()));
    r.poll = Duration::from_secs(30);
    let r = Arc::new(r);
    let lookup = tokio::spawn({
        let r = r.clone();
        async move { r.find("second result", Duration::from_secs(30)).await }
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    // An unchanged push of no table, then a table that names the target.
    let els: Vec<Value> = fixture()
        .into_iter()
        .enumerate()
        .map(|(i, mut e)| {
            e.insert("n".into(), json!(i + 1));
            Value::Object(e)
        })
        .collect();
    let data = json!({"table": "t1", "frame_seq": 1, "frame": [1280, 831], "elements": els});
    store.receive(data.as_object().unwrap()).unwrap();
    let found = tokio::time::timeout(Duration::from_secs(2), lookup)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!((found.x, found.y), (445, 640), "fresh AX coordinates");
    assert_eq!(ax.1.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn the_fake_backend_runs_the_fixture_through_the_agent() {
    let host = Host::ok();
    let (a, b) = agent(host.clone());
    a.start().await.unwrap();
    assert_eq!(
        *b.tools.lock().unwrap(),
        ["act", "find", "check", "say", "draw", "task"]
    );
    let tone: Vec<u8> = (0..14400)
        .flat_map(|i| ((0.3 * 32767.0 * (i as f64 * 0.0576).sin()) as i16).to_le_bytes())
        .collect();
    for pcm in [tone.clone(), vec![0; 24000], tone, vec![0; 24000]] {
        for c in pcm.chunks(1920) {
            a.feed_audio(c);
        }
    }
    let r = results(&b, 2).await;
    assert!(
        r[0].1["done"][0].as_str().unwrap().starts_with("click 1036 568"),
        "{r:?}"
    );
    a.close().await;
    assert!(a.is_closed());
    assert!(b.frames_sent.lock().unwrap().to_owned() >= 1);
    let _ = b.name();
}
