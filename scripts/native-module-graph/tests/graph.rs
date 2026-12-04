use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};

fn read_graph(root: &Path) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_kivio-native-module-graph"))
        .arg(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn edge_evidence(edge: &Value) -> String {
    format!(
        "{}:{} {} {} {}",
        edge["file"].as_str().unwrap(),
        edge["line"],
        edge["to"].as_str().unwrap(),
        edge["path"].as_str().unwrap(),
        edge["test_only"],
    )
}

#[test]
fn reports_test_only_edges_and_paths_with_source_lines() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/attribute-scope");
    let graph = read_graph(&fixture);
    assert_eq!(
        graph["modules"],
        json!(["owner", "production", "test_support"])
    );
    let edges = graph["edges"].as_array().unwrap();
    let outgoing: Vec<_> = edges
        .iter()
        .filter(|edge| edge["from"] == "owner")
        .map(edge_evidence)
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

#[test]
fn application_utilities_do_not_reintroduce_feature_cycles() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let graph = read_graph(&root);
    let violations: Vec<_> = graph["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|edge| {
            !edge["test_only"].as_bool().unwrap()
                && matches!(
                    (edge["from"].as_str().unwrap(), edge["to"].as_str().unwrap()),
                    ("atomic_file", "chat") | ("proc", "chat" | "dock")
                )
        })
        .map(edge_evidence)
        .collect();
    assert!(
        violations.is_empty(),
        "Shared native modules must not depend on Chat or Dock:\n{}",
        violations.join("\n")
    );
    for component in graph["strongly_connected_without_test_only_references"]
        .as_array()
        .unwrap()
    {
        assert!(
            !component.as_array().unwrap().iter().any(|module| matches!(
                module.as_str(),
                Some("computer_control" | "html_preview" | "notes" | "screenshot" | "windows")
            )),
            "Independent native owners should remain outside feature cycles: {component}",
        );
    }
}
