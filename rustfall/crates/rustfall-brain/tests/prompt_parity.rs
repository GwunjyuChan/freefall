//! The planner prompt and turn context are the Python brain's, byte for byte.
//! Fixtures: `PYTHONPATH=src python3 rustfall/scripts/gen_prompt_fixtures.py`.

use rustfall_brain::prompt::{Platform, PromptOptions, TurnContext, build_context, system_prompt};
use rustfall_brain::screen::DisplayGeometry;
use rustfall_llm::CoordinateSpace;
use serde_json::Value;

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/prompts.json")).unwrap()
}

fn space(s: &str) -> CoordinateSpace {
    if s == "norm1000" {
        CoordinateSpace::Norm1000
    } else {
        CoordinateSpace::Pixels
    }
}

#[test]
fn system_prompts_match_python() {
    for case in fixtures()["prompts"].as_array().unwrap() {
        let o = PromptOptions {
            space: space(case["space"].as_str().unwrap()),
            platform: Platform::parse(case["platform"].as_str().unwrap()).unwrap(),
            language: case["language"].as_str().unwrap().into(),
            app_client: case["app_client"].as_bool().unwrap(),
            draw: case["draw"].as_bool().unwrap(),
            elements: case["elements"].as_bool().unwrap_or(false),
            guide: case["guide"].as_bool().unwrap_or(false),
            pointer: case["pointer"].as_bool().unwrap_or(false),
            draw_visible: case["draw_visible"].as_bool().unwrap_or(false),
        };
        let got = system_prompt(&o).unwrap();
        assert_eq!(got, case["prompt"].as_str().unwrap(), "case {case:?}");
    }
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| a.iter().map(|s| s.as_str().unwrap().to_string()).collect())
        .unwrap_or_default()
}

#[test]
fn turn_contexts_match_python() {
    for case in fixtures()["contexts"].as_array().unwrap() {
        let (confirmed, feedback) = (strings(&case["confirmed"]), strings(&case["feedback"]));
        let (notes, transcript, hints) = (
            strings(&case["notes"]),
            strings(&case["transcript"]),
            strings(&case["hints"]),
        );
        let display = case["display"].as_array().map(|d| {
            let n = |i: usize| d[i].as_f64().unwrap();
            DisplayGeometry::new(d[0].as_i64().unwrap(), n(1), n(2), n(3), n(4), n(5))
        });
        let cursor = case["cursor"]
            .as_array()
            .map(|c| (c[0].as_i64().unwrap(), c[1].as_i64().unwrap()));
        let elements = strings(&case["elements"]);
        let app_notes = case["app_notes"]
            .as_array()
            .map(|a| (a[0].as_str().unwrap().to_string(), strings(&a[1])));
        let got = build_context(&TurnContext {
            t: case["t"].as_f64().unwrap_or(0.0),
            display,
            windows_brain: false,
            turn: case["turn"].as_u64().unwrap() as u32,
            max_turns: case["max_turns"].as_u64().unwrap() as u32,
            held: case["held"].as_str().unwrap_or("none"),
            confirmed: &confirmed,
            feedback: &feedback,
            tasks_summary: case["tasks_summary"].as_str().unwrap_or(""),
            notes: &notes,
            transcript: &transcript,
            cursor_px: cursor,
            hints: &hints,
            dry_run: case["dry_run"].as_bool().unwrap(),
            elements: &elements,
            elements_truncated: case["elements_truncated"].as_bool().unwrap_or(false),
            guide: case["guide"].as_bool().unwrap_or(false),
            app_notes: app_notes.as_ref(),
            ..TurnContext::new(
                case["task"].as_str().unwrap(),
                case["width"].as_u64().unwrap_or(1280) as u32,
                case["height"].as_u64().unwrap_or(800) as u32,
                space(case["space"].as_str().unwrap()),
            )
        });
        assert_eq!(got, case["context"].as_str().unwrap(), "case {}", case["task"]);
    }
}

#[test]
fn bad_language_is_refused() {
    let o = PromptOptions {
        language: "english!".into(),
        ..Default::default()
    };
    assert!(system_prompt(&o).is_err());
}
