//! The planner prompt and turn context are the Python brain's, byte for byte.
//! Fixtures: `PYTHONPATH=src python3 rustfall/scripts/gen_prompt_fixtures.py`.

use rustfall_brain::prompt::{Platform, PromptOptions, TurnContext, build_context, system_prompt};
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
        };
        let got = system_prompt(&o).unwrap();
        assert_eq!(got, case["prompt"].as_str().unwrap(), "case {case:?}");
    }
}

#[test]
fn turn_contexts_match_python() {
    for case in fixtures()["contexts"].as_array().unwrap() {
        let confirmed: Vec<String> = case["confirmed"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        let got = build_context(&TurnContext {
            task: case["task"].as_str().unwrap(),
            width: 1280,
            height: 800,
            t: 0.0,
            turn: case["turn"].as_u64().unwrap() as u32,
            max_turns: case["max_turns"].as_u64().unwrap() as u32,
            held: "none",
            confirmed: &confirmed,
            feedback: &[],
            dry_run: case["dry_run"].as_bool().unwrap(),
            space: space(case["space"].as_str().unwrap()),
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
