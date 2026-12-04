use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};

#[test]
fn reports_test_only_edges_and_paths_with_source_lines() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/attribute-scope");
    let output = Command::new(env!("CARGO_BIN_EXE_kivio-native-module-graph"))
        .arg(fixture)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let graph: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        graph["modules"],
        json!(["owner", "production", "test_support"])
    );
    let edges = graph["edges"].as_array().unwrap();
    let outgoing: Vec<_> = edges
        .iter()
        .filter(|edge| edge["from"] == "owner")
        .map(|edge| {
            format!(
                "{}:{} {} {} {}",
                edge["file"].as_str().unwrap(),
                edge["line"],
                edge["to"].as_str().unwrap(),
                edge["path"].as_str().unwrap(),
                edge["test_only"],
            )
        })
        .collect();
    assert_eq!(
        outgoing,
        [
            "src-tauri/src/owner/inline/attached.rs:1 production super::super::super::production false",
            "src-tauri/src/relocated/attached.rs:1 production crate::production false",
            "src-tauri/src/owner.rs:5 test_support crate::test_support::read true",
            "src-tauri/src/owner.rs:9 test_support crate::test_support::Fixture true",
            "src-tauri/src/owner.rs:11 test_support super::test_support::read true",
        ]
    );
    assert_eq!(
        graph["strongly_connected"],
        json!([["owner", "test_support"]])
    );
    assert_eq!(
        graph["strongly_connected_without_test_only_references"],
        json!([])
    );
}
