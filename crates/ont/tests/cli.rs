use std::fs;
use std::path::Path;

use assert_cmd::Command;
use predicates::str::contains;
use tempfile::TempDir;

const KNOWN_GOOD: &str = r#"{
  "items": [
    {
      "id": "meeting-decisions-list",
      "title": "Meetings that produced decisions",
      "natural_language_intent": "Find meetings whose activities produced a decision content node.",
      "query_kind": "read",
      "ontology_tags": ["gist", "activity", "content"],
      "fixtures": ["meeting-decisions"],
      "typeql": "match $m isa Meeting; $d isa Decision; ($m, $d) isa produced_decision; fetch $m, $d;",
      "expected": { "kind": "non_empty" },
      "prompt_export": "include"
    }
  ]
}"#;

const NEGATIVE: &str = r#"{
  "id": "missing-relation-roles",
  "title": "Relation without explicit roles",
  "natural_language_intent": "Demonstrate a malformed relation pattern with missing roles.",
  "query_kind": "read",
  "ontology_tags": ["gist", "negative"],
  "fixtures": ["meeting-decisions"],
  "typeql": "match $r ($a, $b) isa produced_decision; fetch $r;",
  "expected": { "kind": "row_count", "value": 0 },
  "prompt_export": "bad_to_good"
}"#;

const MANIFEST: &str = r#"{
  "version": 1,
  "ontology_package": "fixture-ontology",
  "fixtures": [
    {
      "id": "meeting-decisions",
      "schema": "fixtures/meeting-decisions-schema.tql",
      "data": "fixtures/meeting-decisions-data.tql"
    }
  ]
}"#;

fn write(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, body).unwrap();
}

fn build_repo() -> TempDir {
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    let corpus = repo.join("corpus");
    write(&corpus.join("manifest.json"), MANIFEST);
    write(
        &corpus.join("fixtures/meeting-decisions-schema.tql"),
        "define entity Meeting; entity Decision;\n",
    );
    write(
        &corpus.join("fixtures/meeting-decisions-data.tql"),
        "insert $m isa Meeting; $d isa Decision;\n",
    );
    write(&corpus.join("queries/meeting-decisions.json"), KNOWN_GOOD);
    write(
        &corpus.join("negative/missing-relation-roles.json"),
        NEGATIVE,
    );
    dir
}

#[test]
fn version_json_emits_one_object_to_stdout() {
    let assert = Command::cargo_bin("ont")
        .unwrap()
        .args(["version", "--format", "json"])
        .assert()
        .success();
    let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(parsed["name"], "ont");
    assert!(parsed["library"]["name"].as_str().unwrap() == "vibe-ontology");
}

#[test]
fn version_text_prints_human_summary() {
    Command::cargo_bin("ont")
        .unwrap()
        .args(["version", "--format", "text"])
        .assert()
        .success()
        .stdout(contains("ont"))
        .stdout(contains("library: vibe-ontology"));
}

#[test]
fn corpus_validate_reports_ok_for_valid_corpus() {
    let dir = build_repo();
    let assert = Command::cargo_bin("ont")
        .unwrap()
        .args([
            "corpus",
            "validate",
            "--repo",
            dir.path().to_str().unwrap(),
            "--format",
            "json",
        ])
        .assert()
        .success();
    let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(parsed["status"], "ok");
    assert_eq!(parsed["counts"]["total"], 2);
    assert_eq!(parsed["counts"]["known_good"], 1);
    assert_eq!(parsed["counts"]["negative"], 1);
}

#[test]
fn corpus_list_filters_by_tag() {
    let dir = build_repo();
    let assert = Command::cargo_bin("ont")
        .unwrap()
        .args([
            "corpus",
            "list",
            "--repo",
            dir.path().to_str().unwrap(),
            "--tag",
            "negative",
            "--format",
            "json",
        ])
        .assert()
        .success();
    let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(parsed["matched"], 1);
    assert_eq!(parsed["items"][0]["id"], "missing-relation-roles");
}

#[test]
fn corpus_validate_fails_on_missing_manifest() {
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("corpus")).unwrap();
    Command::cargo_bin("ont")
        .unwrap()
        .args(["corpus", "validate", "--repo", dir.path().to_str().unwrap()])
        .assert()
        .failure()
        .stderr(contains("manifest not found"));
}

#[test]
fn completions_bash_writes_to_stdout() {
    let assert = Command::cargo_bin("ont")
        .unwrap()
        .args(["completions", "bash"])
        .assert()
        .success();
    let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
    assert!(
        stdout.contains("_ont"),
        "expected completion script for ont, got: {stdout}"
    );
}

#[test]
fn no_subcommand_prints_help() {
    Command::cargo_bin("ont")
        .unwrap()
        .assert()
        .success()
        .stdout(contains("Vibe Machine ontology control surface"))
        .stdout(contains("corpus"))
        .stdout(contains("tui"));
}

#[test]
fn help_includes_all_subcommands() {
    Command::cargo_bin("ont")
        .unwrap()
        .arg("--help")
        .assert()
        .success()
        .stdout(contains("tui"))
        .stdout(contains("corpus"))
        .stdout(contains("diff"))
        .stdout(contains("import-vocabulary"))
        .stdout(contains("validate-migration"))
        .stdout(contains("validate-package"))
        .stdout(contains("version"))
        .stdout(contains("split-apply-units"))
        .stdout(contains("check-questions"))
        .stdout(contains("completions"));
}

#[test]
fn split_apply_units_writes_units_and_reports_hashes() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    write(&root.join("data/docs.tql"), "put $r isa Thing;\n");
    write(
        &root.join("generated/apply-units/data/docs/0009.tql"),
        "stale\n",
    );
    write(
        &root.join("generated/apply-units/data/other/0001.tql"),
        "kept\n",
    );

    let output = Command::cargo_bin("ont")
        .unwrap()
        .args(["--format", "json", "split-apply-units", "--root"])
        .arg(root)
        .args([
            "--source",
            "data/docs.tql",
            "--manifest",
            "manifests/m.json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report["paths"],
        serde_json::json!(["generated/apply-units/data/docs/0001.tql"])
    );
    assert_eq!(report["artifacts"][0]["kind"], "apply-unit");
    assert_eq!(report["artifacts"][0]["sha256"].as_str().unwrap().len(), 64);
    assert_eq!(
        fs::read_to_string(root.join("generated/apply-units/data/docs/0001.tql")).unwrap(),
        "# Generated executable apply unit from data/docs.tql\n# manifest: manifests/m.json\n\nput $r isa Thing;\n"
    );
    assert!(!root
        .join("generated/apply-units/data/docs/0009.tql")
        .exists());
    assert!(root
        .join("generated/apply-units/data/other/0001.tql")
        .exists());
}

#[test]
fn import_vocabulary_emits_batches_and_json_report() {
    let dir = TempDir::new().unwrap();
    let ttl_path = dir.path().join("oslc.ttl");
    let out_dir = dir.path().join("out");
    write(
        &ttl_path,
        r#"
@prefix owl:  <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix skos: <http://www.w3.org/2004/02/skos/core#> .
@prefix dct:  <http://purl.org/dc/terms/> .
@prefix cm:   <http://open-services.net/ns/cm#> .

<http://open-services.net/ns/cm#> a owl:Ontology ;
    dct:title "OSLC CM"@en ;
    owl:versionInfo "3.0" .

cm:Defect a owl:Class ;
    rdfs:label "Defect"@en ;
    skos:altLabel "Bug"@en, "Defect"@en ;
    skos:definition "A software flaw."@en .
"#,
    );

    let output = Command::cargo_bin("ont")
        .unwrap()
        .args(["--format", "json", "import-vocabulary", "--input"])
        .arg(&ttl_path)
        .args([
            "--scheme-key",
            "oslc-cm",
            "--domain",
            "software-engineering",
            "--output-dir",
        ])
        .arg(&out_dir)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "ok");
    assert_eq!(report["schemeKey"], "oslc-cm");
    assert_eq!(report["schemeVersion"], "3.0");
    assert_eq!(report["conceptCount"], 1);
    assert_eq!(report["validation"]["s13DeduplicatedCount"], 1);
    assert_eq!(report["applied"], false);
    assert!(report["outputFiles"].as_array().unwrap().len() >= 3);
}

#[test]
fn import_vocabulary_strict_fails_on_s27_conflict() {
    let dir = TempDir::new().unwrap();
    let ttl_path = dir.path().join("bad.ttl");
    write(
        &ttl_path,
        r#"
@prefix skos: <http://www.w3.org/2004/02/skos/core#> .
@prefix ex:   <http://example.org/> .

ex:S a skos:ConceptScheme ; skos:prefLabel "Bad"@en .
ex:A a skos:Concept ; skos:prefLabel "A"@en ; skos:topConceptOf ex:S .
ex:B a skos:Concept ; skos:prefLabel "B"@en ; skos:broader ex:A ; skos:related ex:A .
"#,
    );

    Command::cargo_bin("ont")
        .unwrap()
        .args(["import-vocabulary", "--input"])
        .arg(&ttl_path)
        .args(["--scheme-key", "bad", "--strict"])
        .assert()
        .failure()
        .stderr(contains("S27"));
}
