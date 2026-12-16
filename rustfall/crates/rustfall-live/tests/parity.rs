//! Live mode against the Python brain: tests/fixtures/live.json comes from
//! scripts/gen_live_fixtures.py (match_ax, the choice question, the grounder
//! prompt, act_failed, voiced, resampling, costs, the prompt and tools).

use std::sync::{Arc, Mutex};

use base64::Engine;
use rustfall_brain::decide::{Answer, DecideFuture, DecideInput, Decider, Question};
use rustfall_brain::screen::ScreenFrame;
use rustfall_live::agent::{act_failed, live_prompt, tools};
use rustfall_live::base::{Usage, resample_pcm16, voiced};
use rustfall_live::resolve::{Element, ProviderGrounder, Resolver, match_ax, words};
use rustfall_llm::{CoordinateSpace, EventStream, Provider, Request, StreamEvent};
use serde_json::Value;

fn fixture() -> Value {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/live.json");
    let text = std::fs::read_to_string(p).unwrap().replace("\r\n", "\n");
    serde_json::from_str(&text).unwrap()
}

fn b64(v: &Value) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(v.as_str().unwrap())
        .unwrap()
}

fn elements(v: &Value) -> Vec<Element> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|e| e.as_object().unwrap().clone())
        .collect()
}

#[test]
fn words_match_python() {
    let f = fixture();
    for (text, want) in f["words"].as_object().unwrap() {
        let want: Vec<String> = serde_json::from_value(want.clone()).unwrap();
        assert_eq!(words(text), want, "{text:?}");
    }
}

#[test]
fn targets_match_the_same_elements_with_the_same_scores() {
    let f = fixture();
    let mut n = 0;
    for case in f["match_ax"].as_array().unwrap() {
        let cands = elements(&f["sets"][case["set"].as_str().unwrap()]);
        let got = match_ax(
            case["target"].as_str().unwrap(),
            &cands,
            case["threshold"].as_f64().unwrap(),
        );
        let want = case["index"]
            .as_u64()
            .map(|i| (i as usize, case["score"].as_f64().unwrap()));
        assert_eq!(got, want, "{case}");
        n += 1;
    }
    assert!(n > 100);
}

/// Records the question and answers "none of these".
struct Chooser(Mutex<Vec<Question>>);

impl Decider for Chooser {
    fn name(&self) -> &str {
        "chooser"
    }

    fn decide<'a>(&'a self, questions: &'a [Question], _input: DecideInput<'a>) -> DecideFuture<'a> {
        self.0.lock().unwrap().extend(questions.iter().cloned());
        Box::pin(async move {
            let mut a = Answer::new(&questions[0].name, questions[0].kind, "chooser");
            a.choice = Some("none of these".into());
            Ok(vec![a])
        })
    }
}

#[test]
fn the_choice_question_reads_as_in_python() {
    let f = fixture();
    for case in f["choice"].as_array().unwrap() {
        let chooser = Arc::new(Chooser(Mutex::new(Vec::new())));
        let r = Resolver::new(None, None, Box::new(|| None), Some(chooser.clone()), None);
        let target = case["target"].as_str().unwrap();
        let cands: Vec<Element> = match target {
            "second result" => elements(&f["sets"]["fixture"]),
            "Bob's 'quoted' value" => elements(&f["sets"]["mail"])
                .into_iter()
                .filter(|c| !matches!(c.get("value"), Some(Value::Number(_) | Value::Bool(_))))
                .collect(),
            "anything" => elements(&serde_json::json!([{"role": "AXButton", "title": "x", "w": 0, "h": 0}])),
            _ => elements(&serde_json::json!([
                {"role": "AXTextField", "value": format!("{}'", "v".repeat(60)), "x": 1, "y": 2, "w": 3, "h": 4}
            ])),
        };
        let got = r
            .choice(target, &cands)
            .map(|(q, _)| (q.instructions, q.options.unwrap()));
        let want = case["question"].as_object().map(|q| {
            let options: Vec<String> = serde_json::from_value(q["options"].clone()).unwrap();
            (q["instructions"].as_str().unwrap().to_string(), options)
        });
        assert_eq!(got, want, "{target}");
    }
}

/// A provider that answers one fixed reply in a given coordinate space.
struct Stub(CoordinateSpace, String);

impl Provider for Stub {
    fn name(&self) -> &str {
        "stub:grounder"
    }
    fn format(&self) -> Option<rustfall_llm::WireFormat> {
        None
    }
    fn base_url(&self) -> &str {
        ""
    }
    fn supports_images(&self) -> bool {
        true
    }
    fn coordinate_space(&self) -> CoordinateSpace {
        self.0
    }
    fn stream(&self, _req: Request) -> EventStream {
        let reply = self.1.clone();
        Box::pin(futures_util::stream::iter([Ok(StreamEvent::Text(reply))]))
    }
}

fn frame(w: u32, h: u32) -> ScreenFrame {
    let img = image::RgbImage::from_pixel(w, h, image::Rgb([0, 0, 0]));
    let mut buf = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut buf, image::ImageFormat::Jpeg)
        .unwrap();
    ScreenFrame::new(
        rustfall_llm::Frame {
            jpeg: Arc::new(buf.into_inner()),
            width: w,
            height: h,
        },
        0.0,
    )
}

#[tokio::test]
async fn the_grounder_asks_in_the_provider_coordinate_space() {
    for case in fixture()["grounder"].as_array().unwrap() {
        let space = if case["space"] == "norm1000" {
            CoordinateSpace::Norm1000
        } else {
            CoordinateSpace::Pixels
        };
        let g = ProviderGrounder::new(Box::new(Stub(space, String::new())));
        let (w, h) = (case["w"].as_u64().unwrap() as u32, case["h"].as_u64().unwrap() as u32);
        assert_eq!(
            g.prompt(case["target"].as_str().unwrap(), w, h),
            case["prompt"].as_str().unwrap()
        );
    }
    let f = frame(1000, 800);
    let grid = ProviderGrounder::new(Box::new(Stub(CoordinateSpace::Norm1000, "click 500 500".into())));
    assert_eq!(grid.locate("Search", &f).await, Some((500, 400)));
    let px = ProviderGrounder::new(Box::new(Stub(CoordinateSpace::Pixels, "sure\nclick 500 500".into())));
    assert_eq!(px.locate("Search", &f).await, Some((500, 500)));
    let none = ProviderGrounder::new(Box::new(Stub(CoordinateSpace::Pixels, "say \"not found\"".into())));
    assert_eq!(none.locate("Search", &f).await, None);
}

#[test]
fn act_outcomes_read_as_in_python() {
    for case in fixture()["act_failed"].as_array().unwrap() {
        let s = case["status"].as_str().unwrap();
        assert_eq!(act_failed(s), case["failed"].as_bool().unwrap(), "{s:?}");
    }
}

#[test]
fn voice_energy_and_resampling_match_python() {
    let f = fixture();
    for case in f["voiced"].as_array().unwrap() {
        let pcm = b64(&case["pcm"]);
        assert_eq!(
            voiced(&pcm, 0.01),
            case["voiced"].as_bool().unwrap(),
            "{}",
            case["name"]
        );
        assert_eq!(
            voiced(&pcm, 0.005),
            case["voiced_005"].as_bool().unwrap(),
            "{}",
            case["name"]
        );
    }
    for case in f["resample"].as_array().unwrap() {
        let (src, dst) = (
            case["src"].as_u64().unwrap() as u32,
            case["dst"].as_u64().unwrap() as u32,
        );
        assert_eq!(
            resample_pcm16(&b64(&case["pcm"]), src, dst),
            b64(&case["out"]),
            "{src} -> {dst}"
        );
    }
}

#[test]
fn costs_match_python() {
    for case in fixture()["cost"].as_array().unwrap() {
        let u = &case["usage"];
        let n = |k: &str| u[k].as_u64().unwrap_or(0);
        let usage = Usage {
            in_text: n("in_text"),
            in_audio: n("in_audio"),
            in_image: n("in_image"),
            out_text: n("out_text"),
            out_audio: n("out_audio"),
        };
        let model = case["model"].as_str().unwrap();
        assert!(
            (usage.cost(model) - case["cost"].as_f64().unwrap()).abs() < 1e-12,
            "{model}"
        );
        assert_eq!(usage.total(), case["total"].as_u64().unwrap());
    }
}

#[test]
fn the_prompt_and_tools_are_the_python_ones() {
    let f = fixture();
    if !cfg!(windows) {
        assert_eq!(live_prompt(), f["prompt"].as_str().unwrap());
    }
    let want = f["tools"].as_array().unwrap();
    let got = tools();
    assert_eq!(got.len(), want.len());
    for (g, w) in got.iter().zip(want) {
        assert_eq!(g.name, w["name"]);
        assert_eq!(g.description, w["description"]);
        assert_eq!(g.parameters, w["parameters"], "{}", g.name);
    }
}
