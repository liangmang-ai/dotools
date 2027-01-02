use dotools_protocol::*;
use serde_json::{Value, json};
use std::collections::BTreeSet;

const GUIDE: &str = include_str!("../../../docs/PLUGIN_DEVELOPMENT.md");

fn sample() -> Value {
    serde_json::from_str(include_str!(
        "../../../examples/plugins/dotools-repo/plugin.json"
    ))
    .unwrap()
}

#[test]
fn valid_inner_dots_and_windows_case_are_not_traversal_or_scope_changes() {
    for (path, root, valid) in [
        ("/tmp/report..final.txt", "/tmp", true),
        ("/tmp/../secret", "/tmp", false),
        ("/TMP/file", "/tmp", false),
        (r"C:\Users\me\report..final.txt", r"c:\users\ME", true),
        (r"C:\Users\me\..\secret", r"c:\users\me", false),
        (r"C:\Users\me2\file", r"c:\users\me", false),
        (r"\\server\Share\file", r"\\SERVER\share", true),
    ] {
        let mut m = sample();
        m["action"] = json!({"type":"open_path","path":path});
        m["permissions"] = json!([{"kind":"open_path","allowed_roots":[root]}]);
        assert_eq!(
            parse_strict_plugin_str(&m.to_string()).is_ok(),
            valid,
            "{path}"
        );
    }
    let mut m = sample();
    m["runtime"] = json!("js");
    m.as_object_mut().unwrap().remove("action");
    for (entry, valid) in [
        ("dist/report..final.js", true),
        ("dist/../main.js", false),
        (r"dist\..\main.js", false),
    ] {
        m["entry"] = json!(entry);
        assert_eq!(
            parse_strict_plugin_str(&m.to_string()).is_ok(),
            valid,
            "{entry}"
        );
    }
}

#[test]
fn regex_length_uses_unicode_characters() {
    for (length, valid) in [(100, true), (256, true), (257, false)] {
        let mut m = sample();
        m["triggers"] = json!([{"type":"regex","pattern":"字".repeat(length)}]);
        assert_eq!(parse_strict_plugin_str(&m.to_string()).is_ok(), valid);
    }
}

#[test]
fn plugin_ids_reject_windows_devices_even_with_extensions() {
    for id in [
        "con",
        "prn",
        "aux",
        "nul.x",
        "com1",
        "com9.file",
        "lpt1.s",
        "lpt9",
    ] {
        let mut m = sample();
        m["id"] = json!(id);
        assert!(parse_strict_plugin_str(&m.to_string()).is_err(), "{id}");
    }
    for id in ["console", "com10", "a.nul", "prn-tool"] {
        let mut m = sample();
        m["id"] = json!(id);
        parse_strict_plugin_str(&m.to_string()).unwrap();
    }
}

#[test]
fn published_schema_matches_host_versions_examples_and_guide() {
    let schema: Value = serde_json::from_str(PLUGIN_JSON_SCHEMA_2020_12).unwrap();
    assert_eq!(
        schema["properties"]["schema_version"]["const"],
        CURRENT_SCHEMA_VERSION
    );
    assert_eq!(
        schema["properties"]["api_version"]["const"],
        CURRENT_API_VERSION
    );
    let validator = jsonschema::draft202012::new(&schema).unwrap();
    for example in [
        include_str!("../../../examples/plugins/dotools-repo/plugin.json"),
        include_str!("../../../examples/plugins/review-issues/plugin.json"),
        include_str!("../../../examples/plugins/temperature-converter/plugin.json"),
    ] {
        assert!(validator.is_valid(&serde_json::from_str(example).unwrap()));
        parse_strict_plugin_str(example).unwrap();
    }

    let mut examples = GUIDE.split("```json").skip(1).map(|section| {
        serde_json::from_str::<Value>(section.split_once("```").unwrap().0).unwrap()
    });
    let template = examples.next().unwrap();
    parse_strict_plugin_str(&template.to_string()).unwrap();
    let fragments = examples.next().unwrap();
    let mut documented = BTreeSet::new();
    for item in fragments.as_array().unwrap() {
        let mut manifest = template.clone();
        manifest
            .as_object_mut()
            .unwrap()
            .extend(item.as_object().unwrap().clone());
        parse_strict_plugin_str(&manifest.to_string()).unwrap();
        documented.insert(item["action"]["type"].as_str().unwrap());
    }
    let advertised = schema["$defs"]["action"]["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .map(|action| action["properties"]["type"]["const"].as_str().unwrap())
        .collect::<BTreeSet<_>>();
    assert_eq!(documented, advertised);
}

#[test]
fn schema_hint_is_editor_only_and_keeps_strict_validation() {
    let mut example: Value = serde_json::from_str(include_str!(
        "../../../examples/plugins/dotools-repo/plugin.json"
    ))
    .unwrap();
    let with_hint = parse_strict_plugin_str(&example.to_string()).unwrap();
    let hint = example.as_object_mut().unwrap().remove("$schema").unwrap();
    assert_eq!(hint, "../../../schema/plugin.v1.json");
    let without_hint = parse_strict_plugin_str(&example.to_string()).unwrap();
    assert_eq!(with_hint, without_hint);
    assert_eq!(
        canonical_manifest_json_and_hash(&with_hint).unwrap(),
        canonical_manifest_json_and_hash(&without_hint).unwrap()
    );
    for invalid in [json!(""), json!({}), json!(false), json!("a".repeat(2049))] {
        example["$schema"] = invalid;
        assert!(parse_strict_plugin_str(&example.to_string()).is_err());
    }
    example["$schema"] = json!("https://invalid.example/schema.json");
    assert_eq!(
        parse_strict_plugin_str(&example.to_string()).unwrap(),
        without_hint
    );
    example["action"]["$schema"] = json!("nested");
    assert!(parse_strict_plugin_str(&example.to_string()).is_err());
}
