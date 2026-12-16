//! Element tables parse and print as the Python brain's (`elements.py`).
//! Fixtures: `PYTHONPATH=src python3 rustfall/scripts/gen_element_fixtures.py`.

use rustfall_brain::elements::{MAX_ELEMENTS, parse_table};
use rustfall_llm::CoordinateSpace;
use serde_json::{Value, json};

#[test]
fn tables_match_python() {
    let cases: Value = serde_json::from_str(include_str!("fixtures/elements.json")).unwrap();
    for case in cases.as_array().unwrap() {
        let got = parse_table(case["input"].as_object().unwrap());
        if let Some(err) = case.get("error") {
            assert_eq!(
                got.unwrap_err(),
                err.as_str().unwrap(),
                "case {}",
                case["input"]["table"]
            );
            continue;
        }
        let t = got.unwrap();
        let name = &case["table"];
        assert_eq!(json!(t.table), *name);
        assert_eq!(json!(t.frame_seq), case["frame_seq"], "{name}");
        assert_eq!(json!([t.width, t.height]), case["size"], "{name}");
        assert_eq!(json!(t.truncated), case["truncated"], "{name}");
        let els: Vec<Value> = t.elements.iter().map(|(n, e)| json!([n, e])).collect();
        assert_eq!(json!(els), case["elements"], "{name}");
        assert_eq!(
            json!(t.lines(CoordinateSpace::Pixels, MAX_ELEMENTS)),
            case["lines_pixels"],
            "{name}"
        );
        assert_eq!(
            json!(t.lines(CoordinateSpace::Norm1000, MAX_ELEMENTS)),
            case["lines_grid"],
            "{name}"
        );
        assert_eq!(json!(t.lines(CoordinateSpace::Pixels, 3)), case["lines_3"], "{name}");
        assert_eq!(json!(t.state_text(40)), case["state"], "{name}");
        assert_eq!(json!(t.state_text(2)), case["state_2"], "{name}");
    }
}
