//! Live TypeDB 3.14 integration tests for `vibe_ontology::vocabulary` (`one-avvo.6.4`).
//!
//! Spins up a real throwaway TypeDB server, installs `ontology-gist` +
//! `ontology-lingo/schema/vocabularies.tql` + `data/vocabularies-categories.tql`,
//! and exercises:
//!   1. Importing OSLC Turtle (with SKOS-XL, English-first literals, S13 dedup,
//!      nested collections, hierarchy, related, crosswalks), SEON OWL/RDF-XML,
//!      Schema.org JSON-LD, and CDEvents JSON Schema directory (`_defs/`).
//!   2. Idempotent re-import of the same version (zero duplicate entities/labels/events).
//!   3. Dry-run V10 diff preview before writing a newer version.
//!   4. V10 version re-import (new concepts added, changed definition archived to
//!      `historyNote`, removed concepts marked `deprecated true`, crosswalks preserved).
//!   5. Executing ALL 10 real competency queries `v01`..`v10` from `ontology-lingo/queries/`.
//!   6. S13 label deduplication + S27 / S46 conflict detection (warn vs `--strict` fail).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use futures::StreamExt;
use typedb_driver::answer::QueryAnswer;
use typedb_driver::{
    Addresses, Credentials, DriverOptions, DriverTlsConfig, TransactionType, TypeDBDriver,
};

use vibe_ontology::apply::{apply_schema, apply_write, create_database, TypeDbTarget};
use vibe_ontology::vocabulary::{
    import_vocabulary, ImportMode, ImportOptions, ParseOptions,
};

mod common;
use common::TypeDbServer;

const OSLC_CM_V30_TTL: &str = r#"
@prefix rdf:    <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix rdfs:   <http://www.w3.org/2000/01/rdf-schema#> .
@prefix owl:    <http://www.w3.org/2002/07/owl#> .
@prefix skos:   <http://www.w3.org/2004/02/skos/core#> .
@prefix skosxl: <http://www.w3.org/2008/05/skos-xl#> .
@prefix dct:    <http://purl.org/dc/terms/> .
@prefix cm:     <http://open-services.net/ns/cm#> .

<http://open-services.net/ns/cm#> a owl:Ontology ;
    dct:title "OSLC Change Management"@en, "Gestion des changements OSLC"@fr ;
    dct:description "Sample projection of OSLC Change Management terms."@en ;
    owl:versionInfo "3.0" ;
    dct:publisher <https://www.oasis-open.org/> .

<https://www.oasis-open.org/> rdfs:label "OASIS Open"@en .

cm:WorkItem a owl:Class ;
    skos:topConceptOf <http://open-services.net/ns/cm#> ;
    rdfs:label "Work Item"@en ;
    skos:notation "OSLC-CM-00" ;
    skos:definition "A general tracked unit of engineering activity or request."@en .

cm:ChangeRequest a owl:Class ;
    rdfs:subClassOf cm:WorkItem ;
    rdfs:label "Change Request"@en, "Änderungsantrag"@de ;
    skos:altLabel "Work Request"@en ;
    skos:notation "OSLC-CM-01" ;
    skos:definition "A tracked request to alter a software artifact or address a problem."@en .

cm:Defect a owl:Class ;
    rdfs:subClassOf cm:ChangeRequest ;
    skosxl:prefLabel [ a skosxl:Label ; skosxl:literalForm "Defect"@en ],
                     [ a skosxl:Label ; skosxl:literalForm "Defekt"@de ] ;
    skosxl:altLabel  [ a skosxl:Label ; skosxl:literalForm "Bug"@en ],
                     [ a skosxl:Label ; skosxl:literalForm "Defect"@en ] ;
    skos:altLabel "Software Fault"@en ;
    skos:hiddenLabel "bug"@en, "glitch"@en, "Bug"@en ;
    skos:notation "OSLC-CM-02" ;
    skos:definition "A flaw in software causing unexpected behavior."@en ;
    skos:scopeNote "Used for verified product faults rather than new feature requests."@en ;
    skos:example "Null pointer exception raised when saving an empty form."@en ;
    skos:note "Core defect term mapped across issue trackers."@en ;
    skos:editorialNote "Reviewed during 3.0 alignment pass."@en ;
    skos:changeNote "Initial OSLC CM 3.0 import."@en ;
    skos:related cm:Task ;
    skos:narrowMatch <https://nemo.inf.ufes.br/seon/SPO#SoftwareIssue> .

cm:Task a owl:Class ;
    rdfs:subClassOf cm:ChangeRequest ;
    rdfs:label "Task"@en ;
    skos:altLabel "Action Item"@en ;
    skos:notation "OSLC-CM-03" ;
    skos:definition "A bounded unit of engineering work scheduled to fulfill a change request."@en .

cm:tracksChangeSet a rdf:Property ;
    rdfs:label "tracks change set"@en ;
    skos:notation "OSLC-CM-P1" ;
    skos:definition "Property connecting a change request to the code change set that implements it."@en .

cm:LegacyIssue a owl:Class ;
    rdfs:label "Legacy Issue"@en ;
    skos:hiddenLabel "bug"@en ;
    skos:notation "OSLC-CM-99" ;
    skos:definition "Deprecated generic issue term superseded by Change Request."@en .

cm:CoreCollection a skos:Collection ;
    skos:prefLabel "OSLC Change Management Core"@en ;
    skos:definition "Primary change request and work execution terms."@en ;
    skos:member cm:ChangeRequest, cm:Task, cm:DefectCollection .

cm:DefectCollection a skos:Collection ;
    skos:prefLabel "OSLC Defect Tracking"@en ;
    skos:definition "Nested sub-collection grouping defect concepts."@en ;
    skos:member cm:Defect .
"#;

const OSLC_CM_V31_TTL: &str = r#"
@prefix rdf:    <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix rdfs:   <http://www.w3.org/2000/01/rdf-schema#> .
@prefix owl:    <http://www.w3.org/2002/07/owl#> .
@prefix skos:   <http://www.w3.org/2004/02/skos/core#> .
@prefix skosxl: <http://www.w3.org/2008/05/skos-xl#> .
@prefix dct:    <http://purl.org/dc/terms/> .
@prefix cm:     <http://open-services.net/ns/cm#> .

<http://open-services.net/ns/cm#> a owl:Ontology ;
    dct:title "OSLC Change Management"@en ;
    dct:description "Sample projection of OSLC Change Management terms."@en ;
    owl:versionInfo "3.1" ;
    dct:publisher <https://www.oasis-open.org/> .

<https://www.oasis-open.org/> rdfs:label "OASIS Open"@en .

cm:WorkItem a owl:Class ;
    skos:topConceptOf <http://open-services.net/ns/cm#> ;
    rdfs:label "Work Item"@en ;
    skos:notation "OSLC-CM-00" ;
    skos:definition "A general tracked unit of engineering activity or request."@en .

cm:ChangeRequest a owl:Class ;
    rdfs:subClassOf cm:WorkItem ;
    rdfs:label "Change Request"@en ;
    skos:altLabel "Work Request"@en ;
    skos:notation "OSLC-CM-01" ;
    skos:definition "A tracked request to alter a software artifact or address a problem."@en .

cm:Defect a owl:Class ;
    rdfs:subClassOf cm:ChangeRequest ;
    skosxl:prefLabel [ a skosxl:Label ; skosxl:literalForm "Defect"@en ] ;
    skosxl:altLabel  [ a skosxl:Label ; skosxl:literalForm "Bug"@en ] ;
    skos:altLabel "Software Fault"@en ;
    skos:hiddenLabel "bug"@en, "glitch"@en ;
    skos:notation "OSLC-CM-02" ;
    skos:definition "A confirmed flaw in a software artifact that causes behavior to depart from its specification."@en ;
    skos:scopeNote "Used for verified product faults rather than new feature requests."@en ;
    skos:example "Null pointer exception raised when saving an empty form."@en ;
    skos:note "Core defect term mapped across issue trackers."@en ;
    skos:editorialNote "Reviewed during 3.1 alignment pass."@en ;
    skos:changeNote "Clarified scope relative to specification in 3.1."@en ;
    skos:related cm:Task ;
    skos:narrowMatch <https://nemo.inf.ufes.br/seon/SPO#SoftwareIssue> .

cm:RegressionDefect a skos:Concept ;
    skos:prefLabel "Regression Defect"@en ;
    skos:broader cm:Defect ;
    skos:notation "OSLC-CM-02.1" ;
    skos:definition "A defect that reintroduces a failure in behavior that previously passed."@en .

cm:CriticalRegression a skos:Concept ;
    skos:prefLabel "Critical Regression"@en ;
    skos:broader cm:RegressionDefect ;
    skos:notation "OSLC-CM-02.1.1" ;
    skos:definition "A release-blocking regression defect affecting core user workflows."@en .

cm:Task a owl:Class ;
    rdfs:subClassOf cm:ChangeRequest ;
    rdfs:label "Task"@en ;
    skos:altLabel "Action Item"@en ;
    skos:notation "OSLC-CM-03" ;
    skos:definition "A bounded unit of engineering work scheduled to fulfill a change request."@en .

cm:tracksChangeSet a rdf:Property ;
    rdfs:label "tracks change set"@en ;
    skos:notation "OSLC-CM-P1" ;
    skos:definition "Property connecting a change request to the code change set that implements it."@en .

cm:CoreCollection a skos:Collection ;
    skos:prefLabel "OSLC Change Management Core"@en ;
    skos:definition "Primary change request and work execution terms."@en ;
    skos:member cm:ChangeRequest, cm:Task, cm:DefectCollection .

cm:DefectCollection a skos:Collection ;
    skos:prefLabel "OSLC Defect Tracking"@en ;
    skos:definition "Nested sub-collection grouping defect and regression concepts."@en ;
    skos:member cm:Defect, cm:RegressionDefect .
"#;

const SEON_SPO_OWL: &str = r#"<?xml version="1.0"?>
<!DOCTYPE rdf:RDF [
  <!ENTITY spo "https://nemo.inf.ufes.br/seon/SPO#" >
]>
<rdf:RDF
    xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
    xmlns:rdfs="http://www.w3.org/2000/01/rdf-schema#"
    xmlns:owl="http://www.w3.org/2002/07/owl#"
    xmlns:skos="http://www.w3.org/2004/02/skos/core#"
    xmlns:skosxl="http://www.w3.org/2008/05/skos-xl#"
    xmlns:dct="http://purl.org/dc/terms/"
    xml:base="https://nemo.inf.ufes.br/seon/SPO">

  <owl:Ontology rdf:about="https://nemo.inf.ufes.br/seon/SPO#">
    <dct:title xml:lang="en">SEON Software Process Ontology</dct:title>
    <owl:versionInfo>1.0</owl:versionInfo>
    <dct:publisher>NEMO Research Group</dct:publisher>
  </owl:Ontology>

  <owl:Class rdf:about="&spo;SoftwareIssue">
    <rdfs:label xml:lang="en">Software Issue</rdfs:label>
    <skos:altLabel xml:lang="en">Bug Report</skos:altLabel>
    <skos:hiddenLabel xml:lang="en">bug</skos:hiddenLabel>
    <skos:notation>SEON-ISS-01</skos:notation>
    <rdfs:comment xml:lang="en">An anomaly or work item raised against a software product during development.</rdfs:comment>
  </owl:Class>

  <skos:Concept rdf:about="&spo;QualityGate">
    <skosxl:prefLabel>
      <skosxl:Label>
        <skosxl:literalForm xml:lang="en">Quality Gate</skosxl:literalForm>
      </skosxl:Label>
    </skosxl:prefLabel>
    <skos:altLabel xml:lang="en">Approval Gate</skos:altLabel>
    <skos:hiddenLabel xml:lang="en">gate</skos:hiddenLabel>
    <skos:notation>SEON-QG-01</skos:notation>
    <skos:definition xml:lang="en">A formal verification checkpoint that work must pass before advancing.</skos:definition>
  </skos:Concept>
</rdf:RDF>
"#;

const SCHEMA_ORG_JSONLD: &str = r#"{
  "@context": {
    "rdf": "http://www.w3.org/1999/02/22-rdf-syntax-ns#",
    "rdfs": "http://www.w3.org/2000/01/rdf-schema#",
    "schema": "https://schema.org/",
    "skos": "http://www.w3.org/2004/02/skos/core#"
  },
  "@graph": [
    {
      "@id": "https://schema.org/CreativeWork",
      "@type": "rdfs:Class",
      "rdfs:label": { "@language": "en", "@value": "Creative Work" },
      "rdfs:comment": "The most generic kind of creative work."
    },
    {
      "@id": "https://schema.org/SoftwareSourceCode",
      "@type": "rdfs:Class",
      "rdfs:subClassOf": { "@id": "https://schema.org/CreativeWork" },
      "rdfs:label": "Software Source Code",
      "rdfs:comment": "Computer programming source code."
    },
    {
      "@id": "https://schema.org/codeRepository",
      "@type": "rdf:Property",
      "rdfs:label": "code repository",
      "rdfs:comment": "Link to the repository where the un-compiled source code is located."
    }
  ]
}"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn imports_oslc_seon_schemaorg_cdevents_idempotently_and_passes_v01_to_v10() {
    let mut server = TypeDbServer::start();
    let target = TypeDbTarget::local(server.address.clone());
    let db = "vocab_import_v01_v10";

    setup_lingo_vocabularies_db(&target, db).await;

    let tmp = tempfile::tempdir().expect("tempdir");
    let seon_path = tmp.path().join("seon-spo.owl");
    let schema_org_path = tmp.path().join("schema-org.jsonld");
    let oslc_v30_path = tmp.path().join("oslc-cm-3.0.ttl");
    let oslc_v31_path = tmp.path().join("oslc-cm-3.1.ttl");
    let cdevents_dir = tmp.path().join("cdevents");
    std::fs::create_dir_all(cdevents_dir.join("_defs")).unwrap();

    std::fs::write(&seon_path, SEON_SPO_OWL).unwrap();
    std::fs::write(&schema_org_path, SCHEMA_ORG_JSONLD).unwrap();
    std::fs::write(&oslc_v30_path, OSLC_CM_V30_TTL).unwrap();
    std::fs::write(&oslc_v31_path, OSLC_CM_V31_TTL).unwrap();
    std::fs::write(
        cdevents_dir.join("incidentreported.json"),
        r#"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "$id": "https://cdevents.dev/0.4/schema/incident-reported",
  "title": "Incident Reported",
  "description": "An unplanned service disruption or defect event emitted by delivery tooling.",
  "x-altLabel": ["Production Bug"],
  "x-skos-relatedMatch": "http://open-services.net/ns/cm#Defect",
  "type": "object",
  "properties": {
    "context": {
      "type": "object",
      "properties": {
        "type": { "const": "dev.cdevents.incident.reported.0.2.0" }
      }
    },
    "subject": {
      "type": "object",
      "properties": {
        "type": { "const": "incident" }
      }
    }
  }
}"#,
    )
    .unwrap();
    std::fs::write(
        cdevents_dir.join("_defs/customdata.json"),
        r#"{
  "$id": "https://cdevents.dev/0.4/schema/_defs/customdata",
  "title": "Custom Data",
  "description": "Extensible metadata attached to a CDEvent."
}"#,
    )
    .unwrap();

    // 1. Import SEON SPO (RDF/XML OWL)
    let seon_report = import_vocabulary(
        &[seon_path],
        &ImportOptions {
            parse: ParseOptions {
                scheme_key: Some("seon-spo".into()),
                domains: vec!["software-engineering".into()],
                language: "en".into(),
                ..ParseOptions::default()
            },
            target: Some(target.clone()),
            database: Some(db.into()),
            strict: true,
            ..ImportOptions::default()
        },
    )
    .await
    .expect("import SEON SPO");
    assert!(seon_report.applied);
    assert_eq!(seon_report.concept_count, 2);

    // 2. Import Schema.org (JSON-LD)
    let schema_report = import_vocabulary(
        &[schema_org_path],
        &ImportOptions {
            parse: ParseOptions {
                scheme_key: Some("schema-org".into()),
                name: Some("Schema.org".into()),
                scheme_version: Some("28.0".into()),
                domains: vec!["general-web".into()],
                governing_body: Some("Schema.org Community Group".into()),
                language: "en".into(),
                ..ParseOptions::default()
            },
            target: Some(target.clone()),
            database: Some(db.into()),
            strict: true,
            ..ImportOptions::default()
        },
    )
    .await
    .expect("import Schema.org");
    assert!(schema_report.applied);
    assert_eq!(schema_report.concept_count, 3);

    // 3. Import OSLC CM v3.0 (Turtle + SKOS-XL + S13 dedup + nested collections + crosswalk to SEON)
    let oslc_v30_opts = ImportOptions {
        parse: ParseOptions {
            scheme_key: Some("oslc-cm".into()),
            domains: vec!["software-engineering".into()],
            language: "en".into(),
            ..ParseOptions::default()
        },
        target: Some(target.clone()),
        database: Some(db.into()),
        strict: true,
        imported_at: Some("2026-11-15T10:00:00".into()),
        ..ImportOptions::default()
    };
    let oslc_v30 = import_vocabulary(std::slice::from_ref(&oslc_v30_path), &oslc_v30_opts)
        .await
        .expect("import OSLC v3.0");
    assert!(oslc_v30.applied);
    assert_eq!(oslc_v30.concept_count, 6);
    assert_eq!(oslc_v30.collection_count, 2);
    assert_eq!(oslc_v30.validation.s13_deduplicated_count, 2);
    assert_eq!(oslc_v30.diff.added_count(), 6);

    // 4. Re-import OSLC CM v3.0 identically -> MUST be 100% idempotent no-op!
    let oslc_v30_again = import_vocabulary(&[oslc_v30_path], &oslc_v30_opts)
        .await
        .expect("idempotent re-import OSLC v3.0");
    assert!(oslc_v30_again.applied);
    assert_eq!(oslc_v30_again.diff.added_count(), 0);
    assert_eq!(oslc_v30_again.diff.changed_count(), 0);
    assert_eq!(oslc_v30_again.diff.deprecated_count(), 0);

    // 5. Import CDEvents v0.4 (JSON Schema dir + _defs + crosswalk to OSLC Defect)
    let cde_report = import_vocabulary(
        &[cdevents_dir],
        &ImportOptions {
            parse: ParseOptions {
                scheme_key: Some("cdevents".into()),
                domains: vec!["software-engineering".into()],
                governing_body: Some("Continuous Delivery Foundation".into()),
                language: "en".into(),
                ..ParseOptions::default()
            },
            target: Some(target.clone()),
            database: Some(db.into()),
            strict: true,
            ..ImportOptions::default()
        },
    )
    .await
    .expect("import CDEvents");
    assert!(cde_report.applied);
    assert_eq!(cde_report.import_mode, ImportMode::OntologyGlossaryProjection);
    assert!(cde_report.concept_count >= 3);

    // 6. Dry-run preview of OSLC CM v3.1 (must compute exact diff without mutating DB)
    let oslc_v31_dry = import_vocabulary(
        std::slice::from_ref(&oslc_v31_path),
        &ImportOptions {
            parse: ParseOptions {
                scheme_key: Some("oslc-cm".into()),
                domains: vec!["software-engineering".into()],
                language: "en".into(),
                ..ParseOptions::default()
            },
            target: Some(target.clone()),
            database: Some(db.into()),
            dry_run: true,
            strict: true,
            imported_at: Some("2026-12-08T12:00:00".into()),
            ..ImportOptions::default()
        },
    )
    .await
    .expect("dry-run OSLC v3.1");
    assert!(!oslc_v31_dry.applied);
    assert!(oslc_v31_dry.diff.is_reimport);
    assert_eq!(oslc_v31_dry.diff.added_count(), 2);
    assert_eq!(oslc_v31_dry.diff.changed_count(), 1);
    assert_eq!(oslc_v31_dry.diff.deprecated_count(), 1);

    // 7. Apply OSLC CM v3.1 re-import
    let oslc_v31 = import_vocabulary(
        &[oslc_v31_path],
        &ImportOptions {
            parse: ParseOptions {
                scheme_key: Some("oslc-cm".into()),
                domains: vec!["software-engineering".into()],
                language: "en".into(),
                ..ParseOptions::default()
            },
            target: Some(target.clone()),
            database: Some(db.into()),
            strict: true,
            imported_at: Some("2026-12-08T12:00:00".into()),
            ..ImportOptions::default()
        },
    )
    .await
    .expect("apply OSLC v3.1");
    assert!(oslc_v31.applied);
    assert_eq!(oslc_v31.diff.added_count(), 2);
    assert_eq!(oslc_v31.diff.changed_count(), 1);
    assert_eq!(oslc_v31.diff.deprecated_count(), 1);

    // 8. Seed SchemaTypeReference records for V08 & V09 verification
    apply_write(
        &target,
        db,
        r#"
match
  $cDefect isa VocabularyConcept, has conceptKey "oslc-cm:Defect";
  $exact isa CrosswalkStrength, has name "exactMatch";
insert
  $refDefect isa SchemaTypeReference,
    has schemaTypeKey "sdlc:Defect",
    has targetPackage "sdlc",
    has targetTypeLabel "Defect";
  $al isa conceptAlignedToType,
    links (referenceConcept: $cDefect, schemaType: $refDefect, strength: $exact),
    has alignmentRationale "Adopted OSLC Defect as canonical domain term.",
    has rejectedTerm "Bug";
  $refSlot isa SchemaTypeReference,
    has schemaTypeKey "sdlc:WorkbenchSlot",
    has targetPackage "sdlc",
    has targetTypeLabel "WorkbenchSlot";
"#,
    )
    .await
    .expect("seed SchemaTypeReference for V08/V09");

    // 9. Execute ALL 10 real competency queries V01..V10 from ontology-lingo/queries/!
    let lingo_queries = sibling_repo("ontology-lingo").join("queries");

    // V01: Loaded vocabularies (4 schemes: cdevents, oslc-cm, schema-org, seon-spo)
    let v01 = run_read_query(&target, db, &read_file(&lingo_queries.join("v01-loaded-vocabularies.tql"))).await;
    assert_eq!(v01.len(), 4, "V01 should return 4 loaded vocabularies");
    let v01_keys: BTreeSet<String> = v01.iter().filter_map(|r| r.get("key").cloned()).collect();
    assert_eq!(
        v01_keys,
        BTreeSet::from([
            "cdevents".into(),
            "oslc-cm".into(),
            "schema-org".into(),
            "seon-spo".into()
        ])
    );

    // V02: Scheme concepts & top concepts of oslc-cm (8 concepts including deprecated LegacyIssue)
    let v02 = run_read_query(&target, db, &read_file(&lingo_queries.join("v02-scheme-concepts-and-top-concepts.tql"))).await;
    assert_eq!(v02.len(), 8, "V02 should return 8 OSLC concepts (7 active + 1 deprecated)");
    assert!(v02.iter().any(|r| {
        r.get("conceptKey").map(String::as_str) == Some("oslc-cm:WorkItem")
            && r.get("isTopConcept").map(String::as_str) == Some("true")
    }));

    // V03: Term lookup ("bug" + notation "OSLC-CM-02") across vocabularies with SourceConstruct
    let v03 = run_read_query(&target, db, &read_file(&lingo_queries.join("v03-term-lookup-across-vocabularies.tql"))).await;
    assert!(!v03.is_empty(), "V03 must find matching concepts across schemes");
    assert!(v03.iter().any(|r| {
        r.get("conceptKey").map(String::as_str) == Some("oslc-cm:Defect")
            && r.get("sourceConstruct").map(String::as_str) == Some("owl-class")
            && r.get("matchedField").map(String::as_str) == Some("notation")
    }));
    assert!(v03.iter().any(|r| {
        r.get("schemeKey").map(String::as_str) == Some("cdevents")
            && r.get("sourceConstruct").map(String::as_str) == Some("json-schema")
    }));

    // V04: Concept full record for oslc-cm:Defect (must include historyNote from v3.0!)
    let v04 = run_read_query(&target, db, &read_file(&lingo_queries.join("v04-concept-full-record.tql"))).await;
    let v04_fields: BTreeSet<String> = v04.iter().filter_map(|r| r.get("field").cloned()).collect();
    for expected in [
        "altLabel",
        "hiddenLabel",
        "notation",
        "scopeNote",
        "example",
        "vocabularyNote",
        "editorialNote",
        "historyNote",
        "changeNote",
    ] {
        assert!(
            v04_fields.contains(expected),
            "V04 missing expected field '{expected}', got: {v04_fields:?}"
        );
    }
    assert!(
        v04.iter().any(|r| {
            r.get("field").map(String::as_str) == Some("historyNote")
                && r.get("detail")
                    .is_some_and(|d| d.contains("A flaw in software causing unexpected behavior."))
        }),
        "V04 must contain archived v3.0 definition in historyNote"
    );

    // V05: Direct + transitive hierarchy & symmetric related for oslc-cm:Defect
    let v05 = run_read_query(&target, db, &read_file(&lingo_queries.join("v05-concept-hierarchy-and-related.tql"))).await;
    let v05_pairs: BTreeSet<(String, String)> = v05
        .iter()
        .filter_map(|r| Some((r.get("relationKind")?.clone(), r.get("otherKey")?.clone())))
        .collect();
    assert!(v05_pairs.contains(&("directBroader".into(), "oslc-cm:ChangeRequest".into())));
    assert!(v05_pairs.contains(&("broaderTransitive".into(), "oslc-cm:WorkItem".into())));
    assert!(v05_pairs.contains(&("directNarrower".into(), "oslc-cm:RegressionDefect".into())));
    assert!(v05_pairs.contains(&("narrowerTransitive".into(), "oslc-cm:CriticalRegression".into())));
    assert!(v05_pairs.contains(&("related".into(), "oslc-cm:Task".into())));

    // V06: Collections and nested sub-collections in oslc-cm
    let v06 = run_read_query(&target, db, &read_file(&lingo_queries.join("v06-collections-and-nested-collections.tql"))).await;
    assert!(v06.iter().any(|r| {
        r.get("collectionKey").map(String::as_str) == Some("oslc-cm:CoreCollection")
            && r.get("memberKind").map(String::as_str) == Some("subCollection")
            && r.get("memberKey").map(String::as_str) == Some("oslc-cm:DefectCollection")
    }));
    assert!(v06.iter().any(|r| {
        r.get("collectionKey").map(String::as_str) == Some("oslc-cm:DefectCollection")
            && r.get("memberKind").map(String::as_str) == Some("concept")
            && r.get("memberKey").map(String::as_str) == Some("oslc-cm:RegressionDefect")
    }));

    // V07: Crosswalks including symmetric reverse & broadMatch/narrowMatch inversion!
    let v07 = run_read_query(&target, db, &read_file(&lingo_queries.join("v07-crosswalks-and-inverses.tql"))).await;
    assert!(
        v07.iter().any(|r| {
            r.get("sourceKey").map(String::as_str) == Some("oslc-cm:Defect")
                && r.get("matchKind").map(String::as_str) == Some("narrowMatch")
                && r.get("targetKey").map(String::as_str) == Some("seon-spo:SoftwareIssue")
        }),
        "V07 must preserve OSLC -> SEON narrowMatch after v3.1 re-import"
    );
    assert!(
        v07.iter().any(|r| {
            r.get("sourceKey").map(String::as_str) == Some("seon-spo:SoftwareIssue")
                && r.get("matchKind").map(String::as_str) == Some("broadMatch")
                && r.get("targetKey").map(String::as_str) == Some("oslc-cm:Defect")
        }),
        "V07 must invert narrowMatch -> broadMatch on reverse lookup"
    );
    assert!(
        v07.iter().any(|r| {
            r.get("sourceKey").map(String::as_str) == Some("oslc-cm:Defect")
                && r.get("matchKind").map(String::as_str) == Some("relatedMatch")
                && r.get("targetKey").map(String::as_str) == Some("cdevents:incident-reported")
        }),
        "V07 must symmetrically traverse CDEvents -> OSLC relatedMatch"
    );

    // V08: Aligned live schema types
    let v08 = run_read_query(&target, db, &read_file(&lingo_queries.join("v08-aligned-live-schema-types.tql"))).await;
    assert_eq!(v08.len(), 1);
    assert_eq!(v08[0].get("typeKey").map(String::as_str), Some("sdlc:Defect"));

    // V09: Unaligned live schema types
    let v09 = run_read_query(&target, db, &read_file(&lingo_queries.join("v09-unaligned-schema-types.tql"))).await;
    assert_eq!(v09.len(), 1);
    assert_eq!(
        v09[0].get("typeKey").map(String::as_str),
        Some("sdlc:WorkbenchSlot")
    );

    // V10: Re-import changes for oslc-cm v3.1 (added, definition-changed, deprecated)
    let v10 = run_read_query(&target, db, &read_file(&lingo_queries.join("v10-reimport-changes.tql"))).await;
    let v10_changes: BTreeSet<(String, String)> = v10
        .iter()
        .filter_map(|r| Some((r.get("changeKind")?.clone(), r.get("conceptKey")?.clone())))
        .collect();
    assert_eq!(
        v10_changes,
        BTreeSet::from([
            ("added".into(), "oslc-cm:CriticalRegression".into()),
            ("added".into(), "oslc-cm:RegressionDefect".into()),
            ("definition-changed".into(), "oslc-cm:Defect".into()),
            ("deprecated".into(), "oslc-cm:LegacyIssue".into()),
        ]),
        "V10 must report exact added/definition-changed/deprecated diff for v3.1"
    );

    // Verify VocabularyDomain tagging was persisted cleanly
    let domain_rows = run_read_query(
        &target,
        db,
        r#"match $s isa ConceptScheme, has schemeKey "oslc-cm"; schemeDomain (categorizedScheme: $s, vocabularyDomain: $d); $d has name $dom; select $dom;"#,
    )
    .await;
    assert_eq!(domain_rows.len(), 1);
    assert_eq!(
        domain_rows[0].get("dom").map(String::as_str),
        Some("software-engineering")
    );

    server.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s27_and_s46_warn_by_default_and_fail_under_strict() {
    let mut server = TypeDbServer::start();
    let target = TypeDbTarget::local(server.address.clone());
    let db = "vocab_integrity_test";

    setup_lingo_vocabularies_db(&target, db).await;

    let tmp = tempfile::tempdir().expect("tempdir");
    let conflict_ttl = tmp.path().join("conflicts.ttl");
    std::fs::write(
        &conflict_ttl,
        r#"
@prefix skos: <http://www.w3.org/2004/02/skos/core#> .
@prefix ex:   <http://example.org/conf#> .

ex:Scheme a skos:ConceptScheme ; skos:prefLabel "Conflict Scheme"@en .

ex:Grandparent a skos:Concept ;
    skos:prefLabel "Grandparent"@en ;
    skos:topConceptOf ex:Scheme .

ex:Parent a skos:Concept ;
    skos:prefLabel "Parent"@en ;
    skos:broader ex:Grandparent .

ex:Child a skos:Concept ;
    skos:prefLabel "Child"@en ;
    skos:altLabel "Child"@en, "Kid"@en ;
    skos:hiddenLabel "Kid"@en ;
    skos:broader ex:Parent ;
    skos:related ex:Grandparent ;
    skos:exactMatch ex:Target ;
    skos:broadMatch ex:Target .

ex:Target a skos:Concept ;
    skos:prefLabel "Target"@en ;
    skos:topConceptOf ex:Scheme .
"#,
    )
    .unwrap();

    // Strict mode MUST fail before mutating DB
    let strict_err = import_vocabulary(
        std::slice::from_ref(&conflict_ttl),
        &ImportOptions {
            parse: ParseOptions {
                scheme_key: Some("conf".into()),
                language: "en".into(),
                ..ParseOptions::default()
            },
            target: Some(target.clone()),
            database: Some(db.into()),
            strict: true,
            ..ImportOptions::default()
        },
    )
    .await
    .expect_err("strict mode must reject S27/S46 conflicts");
    let err_msg = strict_err.to_string();
    assert!(err_msg.contains("S27"), "error should mention S27: {err_msg}");
    assert!(err_msg.contains("S46"), "error should mention S46: {err_msg}");

    // Default (non-strict) warns, deduplicates S13, and still imports cleanly
    let report = import_vocabulary(
        &[conflict_ttl],
        &ImportOptions {
            parse: ParseOptions {
                scheme_key: Some("conf".into()),
                language: "en".into(),
                ..ParseOptions::default()
            },
            target: Some(target.clone()),
            database: Some(db.into()),
            strict: false,
            ..ImportOptions::default()
        },
    )
    .await
    .expect("non-strict import should warn and succeed");

    assert!(report.applied);
    assert_eq!(report.status, "warn");
    assert_eq!(report.validation.s13_deduplicated_count, 2);
    assert_eq!(report.validation.s27_conflict_count, 1);
    assert_eq!(report.validation.s46_conflict_count, 1);

    // Verify S13 deduplication in live TypeDB: Child has altLabel "Kid" (not "Child") and zero hiddenLabel
    let alt_rows = run_read_query(
        &target,
        db,
        r#"match $c isa VocabularyConcept, has conceptKey "conf:Child", has altLabel $a; select $a;"#,
    )
    .await;
    assert_eq!(alt_rows.len(), 1);
    assert_eq!(alt_rows[0].get("a").map(String::as_str), Some("Kid"));

    let hidden_rows = run_read_query(
        &target,
        db,
        r#"match $c isa VocabularyConcept, has conceptKey "conf:Child", has hiddenLabel $h; select $h;"#,
    )
    .await;
    assert!(hidden_rows.is_empty());

    server.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reimport_removes_dropped_edges_labels_notes_collections_crosswalks_and_definitions() {
    let mut server = TypeDbServer::start();
    let target = TypeDbTarget::local(server.address.clone());
    let db = "vocab_reimport_reconcile";

    setup_lingo_vocabularies_db(&target, db).await;

    let tmp = tempfile::tempdir().expect("tempdir");
    let ext_path = tmp.path().join("ext.ttl");
    let rec_v1_path = tmp.path().join("rec-v1.ttl");
    let rec_v2_path = tmp.path().join("rec-v2.ttl");
    let rec_v3_path = tmp.path().join("rec-v3.ttl");

    std::fs::write(
        &ext_path,
        r#"
@prefix skos: <http://www.w3.org/2004/02/skos/core#> .
@prefix dct:  <http://purl.org/dc/terms/> .
@prefix ext:  <http://example.org/ext#> .

<http://example.org/ext#> a skos:ConceptScheme ;
    dct:title "External Targets"@en ;
    dct:hasVersion "1.0" .

ext:Alpha a skos:Concept ; skos:prefLabel "Alpha"@en ; skos:topConceptOf <http://example.org/ext#> .
ext:Beta  a skos:Concept ; skos:prefLabel "Beta"@en  ; skos:topConceptOf <http://example.org/ext#> .
ext:Gamma a skos:Concept ; skos:prefLabel "Gamma"@en ; skos:topConceptOf <http://example.org/ext#> .
"#,
    )
    .unwrap();

    std::fs::write(
        &rec_v1_path,
        r#"
@prefix skos: <http://www.w3.org/2004/02/skos/core#> .
@prefix dct:  <http://purl.org/dc/terms/> .
@prefix rec:  <http://example.org/rec#> .
@prefix ext:  <http://example.org/ext#> .

<http://example.org/rec#> a skos:ConceptScheme ;
    dct:title "Reconcile Scheme"@en ;
    dct:description "Scheme description present only in v1."@en ;
    dct:hasVersion "1.0" ;
    dct:publisher "Org One" .

rec:Root a skos:Concept ;
    skos:topConceptOf <http://example.org/rec#> ;
    skos:prefLabel "Root"@en ;
    skos:definition "Root v1 definition."@en .

rec:Item a skos:Concept ;
    skos:topConceptOf <http://example.org/rec#> ;
    skos:broader rec:Root ;
    skos:related rec:Peer ;
    skos:prefLabel "Item"@en ;
    skos:definition "Item v1 definition to be dropped."@en ;
    skos:altLabel "KeepAlt"@en, "DropAlt"@en ;
    skos:hiddenLabel "keep-hid"@en, "drop-hid"@en ;
    skos:notation "N-KEEP", "N-DROP" ;
    skos:scopeNote "Keep scope"@en, "Drop scope"@en ;
    skos:example "Keep ex"@en, "Drop ex"@en ;
    skos:note "Keep note"@en, "Drop note"@en ;
    skos:editorialNote "Keep ed"@en, "Drop ed"@en ;
    skos:changeNote "Keep chg"@en, "Drop chg"@en ;
    skos:historyNote "Keep hist"@en, "Drop hist"@en ;
    skos:exactMatch ext:Alpha ;
    skos:closeMatch ext:Beta .

rec:Peer a skos:Concept ;
    skos:broader rec:Root ;
    skos:prefLabel "Peer"@en ;
    skos:definition "Peer v1 definition."@en .

rec:Doomed a skos:Concept ;
    skos:topConceptOf <http://example.org/rec#> ;
    skos:broader rec:Root ;
    skos:related rec:Peer ;
    skos:prefLabel "Doomed"@en ;
    skos:definition "Will be removed in v2."@en ;
    skos:relatedMatch ext:Gamma .

rec:MainCol a skos:Collection ;
    skos:prefLabel "Main Collection v1"@en ;
    skos:definition "Collection description present only in v1."@en ;
    skos:member rec:Item, rec:Doomed, rec:SubColKeep, rec:SubColDrop .

rec:SubColKeep a skos:Collection ;
    skos:prefLabel "Sub Collection Keep"@en ;
    skos:member rec:Peer, rec:Item .

rec:SubColDrop a skos:Collection ;
    skos:prefLabel "Sub Collection Drop"@en ;
    skos:member rec:Doomed .
"#,
    )
    .unwrap();

    std::fs::write(
        &rec_v2_path,
        r#"
@prefix skos: <http://www.w3.org/2004/02/skos/core#> .
@prefix dct:  <http://purl.org/dc/terms/> .
@prefix rec:  <http://example.org/rec#> .
@prefix ext:  <http://example.org/ext#> .

<http://example.org/rec#> a skos:ConceptScheme ;
    dct:title "Reconcile Scheme"@en ;
    dct:hasVersion "2.0" ;
    dct:publisher "Org Two" .

rec:Root a skos:Concept ;
    skos:topConceptOf <http://example.org/rec#> ;
    skos:prefLabel "Root"@en ;
    skos:definition "Root v1 definition."@en .

rec:Item a skos:Concept ;
    skos:broader rec:Peer ;
    skos:prefLabel "Item"@en ;
    skos:altLabel "KeepAlt"@en ;
    skos:hiddenLabel "keep-hid"@en ;
    skos:notation "N-KEEP" ;
    skos:scopeNote "Keep scope"@en ;
    skos:example "Keep ex"@en ;
    skos:note "Keep note"@en ;
    skos:editorialNote "Keep ed"@en ;
    skos:changeNote "Keep chg"@en ;
    skos:historyNote "Keep hist"@en ;
    skos:exactMatch ext:Beta .

rec:Peer a skos:Concept ;
    skos:broader rec:Root ;
    skos:prefLabel "Peer"@en ;
    skos:definition "Peer v2 definition."@en .

rec:MainCol a skos:Collection ;
    skos:prefLabel "Main Collection v2"@en ;
    skos:member rec:Item, rec:SubColKeep .

rec:SubColKeep a skos:Collection ;
    skos:prefLabel "Sub Collection Keep"@en ;
    skos:member rec:Peer .
"#,
    )
    .unwrap();

    // v3 is structurally identical to v2 at version 3.0 to ensure archived historyNotes survive
    std::fs::write(
        &rec_v3_path,
        std::fs::read_to_string(&rec_v2_path)
            .unwrap()
            .replace("\"2.0\"", "\"3.0\""),
    )
    .unwrap();

    // 1. Seed external target vocabulary
    let ext_report = import_vocabulary(
        &[ext_path],
        &ImportOptions {
            parse: ParseOptions {
                scheme_key: Some("ext".into()),
                language: "en".into(),
                ..ParseOptions::default()
            },
            target: Some(target.clone()),
            database: Some(db.into()),
            strict: true,
            ..ImportOptions::default()
        },
    )
    .await
    .expect("import ext");
    assert_eq!(ext_report.status, "ok");

    // 2. Import reconcile v1.0
    let v1_report = import_vocabulary(
        &[rec_v1_path],
        &ImportOptions {
            parse: ParseOptions {
                scheme_key: Some("rec".into()),
                domains: vec!["domain-a".into(), "domain-b".into()],
                language: "en".into(),
                ..ParseOptions::default()
            },
            target: Some(target.clone()),
            database: Some(db.into()),
            strict: false,
            imported_at: Some("2026-11-01T10:00:00".into()),
            ..ImportOptions::default()
        },
    )
    .await
    .expect("import rec v1");
    assert_eq!(v1_report.crosswalk_count, 3);
    assert_eq!(v1_report.unresolved_crosswalk_count, 0);

    // 3. Re-import reconcile v2.0 with extensive drops/changes
    let v2_report = import_vocabulary(
        &[rec_v2_path],
        &ImportOptions {
            parse: ParseOptions {
                scheme_key: Some("rec".into()),
                domains: vec!["domain-b".into()],
                language: "en".into(),
                ..ParseOptions::default()
            },
            target: Some(target.clone()),
            database: Some(db.into()),
            strict: true,
            imported_at: Some("2026-12-01T10:00:00".into()),
            ..ImportOptions::default()
        },
    )
    .await
    .expect("import rec v2");
    assert_eq!(v2_report.status, "ok");
    assert_eq!(v2_report.crosswalk_count, 1);
    assert_eq!(v2_report.diff.changed_count(), 2); // Item (definition dropped) + Peer (definition changed)
    assert_eq!(v2_report.diff.deprecated_count(), 1); // Doomed

    // Scheme description dropped, governing body switched, domain-a removed
    let scheme_desc = run_read_query(
        &target,
        db,
        r#"match $s isa ConceptScheme, has schemeKey "rec", has description $d; select $d;"#,
    )
    .await;
    assert!(scheme_desc.is_empty(), "dropped scheme description must be removed");

    let scheme_gb = run_read_query(
        &target,
        db,
        r#"match $s isa ConceptScheme, has schemeKey "rec"; isGovernedBy (governedThing: $s, governingAuthority: $g); $g has name $n; select $n;"#,
    )
    .await;
    assert_eq!(scheme_gb.len(), 1);
    assert_eq!(scheme_gb[0].get("n").map(String::as_str), Some("Org Two"));

    let scheme_doms: BTreeSet<String> = run_read_query(
        &target,
        db,
        r#"match $s isa ConceptScheme, has schemeKey "rec"; schemeDomain (categorizedScheme: $s, vocabularyDomain: $d); $d has name $n; select $n;"#,
    )
    .await
    .into_iter()
    .filter_map(|r| r.get("n").cloned())
    .collect();
    assert_eq!(scheme_doms, BTreeSet::from(["domain-b".to_string()]));

    // rec:Item dropped its definition -> must NOT still have old definition, MUST archive to historyNote
    let item_def = run_read_query(
        &target,
        db,
        r#"match $c isa VocabularyConcept, has conceptKey "rec:Item", has definition $d; select $d;"#,
    )
    .await;
    assert!(item_def.is_empty(), "dropped definition must be removed from rec:Item");

    // Multi-valued labels/notations/notes on rec:Item: ONLY kept values + archived historyNote!
    for (attr, exact_type, expected) in [
        ("altLabel", false, vec!["KeepAlt"]),
        ("hiddenLabel", false, vec!["keep-hid"]),
        ("notation", false, vec!["N-KEEP"]),
        ("scopeNote", false, vec!["Keep scope"]),
        ("example", false, vec!["Keep ex"]),
        ("vocabularyNote", true, vec!["Keep note"]),
        ("editorialNote", false, vec!["Keep ed"]),
        ("changeNote", false, vec!["Keep chg"]),
        (
            "historyNote",
            false,
            vec![
                "1.0 definition: Item v1 definition to be dropped.",
                "Keep hist",
            ],
        ),
    ] {
        let guard = if exact_type {
            format!(" $v isa! {attr};")
        } else {
            String::new()
        };
        let q = format!(
            r#"match $c isa VocabularyConcept, has conceptKey "rec:Item", has {attr} $v;{guard} select $v;"#
        );
        let actual: BTreeSet<String> = run_read_query(&target, db, &q)
            .await
            .into_iter()
            .filter_map(|r| r.get("v").cloned())
            .collect();
        let expected_set: BTreeSet<String> = expected.into_iter().map(ToOwned::to_owned).collect();
        assert_eq!(
            actual, expected_set,
            "mismatch on rec:Item {attr}: got {actual:?}, expected {expected_set:?}"
        );
    }

    // topConceptOf: ONLY rec:Root (rec:Item and rec:Doomed dropped!)
    let top_keys: BTreeSet<String> = run_read_query(
        &target,
        db,
        r#"match $s isa ConceptScheme, has schemeKey "rec"; topConceptOf (topConcept: $c, topConceptScheme: $s); $c has conceptKey $k; select $k;"#,
    )
    .await
    .into_iter()
    .filter_map(|r| r.get("k").cloned())
    .collect();
    assert_eq!(top_keys, BTreeSet::from(["rec:Root".to_string()]));

    // hasDirectBroader: ONLY (rec:Item -> rec:Peer) and (rec:Peer -> rec:Root)
    let broader_edges: BTreeSet<(String, String)> = run_read_query(
        &target,
        db,
        r#"match $s isa ConceptScheme, has schemeKey "rec"; conceptInScheme (concept: $n, scheme: $s); hasDirectBroader (narrowerThing: $n, directBroaderThing: $b); $n has conceptKey $nk; $b has conceptKey $bk; select $nk, $bk;"#,
    )
    .await
    .into_iter()
    .filter_map(|r| Some((r.get("nk")?.clone(), r.get("bk")?.clone())))
    .collect();
    assert_eq!(
        broader_edges,
        BTreeSet::from([
            ("rec:Item".to_string(), "rec:Peer".to_string()),
            ("rec:Peer".to_string(), "rec:Root".to_string()),
        ])
    );

    // conceptRelatedTo: ALL dropped -> EMPTY!
    let related_edges = run_read_query(
        &target,
        db,
        r#"match $s isa ConceptScheme, has schemeKey "rec"; conceptInScheme (concept: $a, scheme: $s); conceptRelatedTo (relatedConcept: $a, relatedConcept: $b); not { $a is $b; }; $a has conceptKey $ak; $b has conceptKey $bk; select $ak, $bk;"#,
    )
    .await;
    assert!(
        related_edges.is_empty(),
        "dropped conceptRelatedTo edges must be removed, got {related_edges:?}"
    );

    // Collections: SubColDrop completely gone; MainCol renamed + description dropped + members pruned
    let cols: BTreeSet<(String, String)> = run_read_query(
        &target,
        db,
        r#"match $s isa ConceptScheme, has schemeKey "rec"; collectionInScheme (schemeCollection: $col, owningScheme: $s); $col has collectionKey $k, has name $n; select $k, $n;"#,
    )
    .await
    .into_iter()
    .filter_map(|r| Some((r.get("k")?.clone(), r.get("n")?.clone())))
    .collect();
    assert_eq!(
        cols,
        BTreeSet::from([
            ("rec:MainCol".to_string(), "Main Collection v2".to_string()),
            ("rec:SubColKeep".to_string(), "Sub Collection Keep".to_string()),
        ])
    );
    let main_col_desc = run_read_query(
        &target,
        db,
        r#"match $col isa VocabularyCollection, has collectionKey "rec:MainCol", has description $d; select $d;"#,
    )
    .await;
    assert!(main_col_desc.is_empty(), "dropped collection description must be removed");

    let col_members: BTreeSet<(String, String)> = run_read_query(
        &target,
        db,
        r#"match $s isa ConceptScheme, has schemeKey "rec"; collectionInScheme (schemeCollection: $col, owningScheme: $s); conceptInCollection (collectedConcept: $c, memberCollection: $col); $col has collectionKey $ck; $c has conceptKey $mk; select $ck, $mk;"#,
    )
    .await
    .into_iter()
    .filter_map(|r| Some((r.get("ck")?.clone(), r.get("mk")?.clone())))
    .collect();
    assert_eq!(
        col_members,
        BTreeSet::from([
            ("rec:MainCol".to_string(), "rec:Item".to_string()),
            ("rec:SubColKeep".to_string(), "rec:Peer".to_string()),
        ])
    );

    let sub_cols: BTreeSet<(String, String)> = run_read_query(
        &target,
        db,
        r#"match $s isa ConceptScheme, has schemeKey "rec"; collectionInScheme (schemeCollection: $par, owningScheme: $s); collectionInCollection (subCollection: $sub, parentCollection: $par); $par has collectionKey $pk; $sub has collectionKey $sk; select $pk, $sk;"#,
    )
    .await
    .into_iter()
    .filter_map(|r| Some((r.get("pk")?.clone(), r.get("sk")?.clone())))
    .collect();
    assert_eq!(
        sub_cols,
        BTreeSet::from([("rec:MainCol".to_string(), "rec:SubColKeep".to_string())])
    );

    // Outgoing crosswalks: ONLY (rec:Item --exactMatch--> ext:Beta)
    let xws: BTreeSet<(String, String, String)> = run_read_query(
        &target,
        db,
        r#"match $s isa ConceptScheme, has schemeKey "rec"; conceptInScheme (concept: $src, scheme: $s); conceptCrosswalk (sourceConcept: $src, targetConcept: $dst, strength: $str); $src has conceptKey $sk; $dst has conceptKey $dk; $str has name $sn; select $sk, $sn, $dk;"#,
    )
    .await
    .into_iter()
    .filter_map(|r| Some((r.get("sk")?.clone(), r.get("sn")?.clone(), r.get("dk")?.clone())))
    .collect();
    assert_eq!(
        xws,
        BTreeSet::from([(
            "rec:Item".to_string(),
            "exactMatch".to_string(),
            "ext:Beta".to_string(),
        )])
    );

    // Doomed concept stays in scheme as deprecated true (never hard-deleted)
    let doomed_dep = run_read_query(
        &target,
        db,
        r#"match $c isa VocabularyConcept, has conceptKey "rec:Doomed", has deprecated $d; select $d;"#,
    )
    .await;
    assert_eq!(doomed_dep.len(), 1);
    assert_eq!(doomed_dep[0].get("d").map(String::as_str), Some("true"));

    // 4. Re-import v3.0 and verify importer-archived historyNotes are preserved!
    let v3_report = import_vocabulary(
        &[rec_v3_path],
        &ImportOptions {
            parse: ParseOptions {
                scheme_key: Some("rec".into()),
                domains: vec!["domain-b".into()],
                language: "en".into(),
                ..ParseOptions::default()
            },
            target: Some(target.clone()),
            database: Some(db.into()),
            strict: true,
            imported_at: Some("2026-12-08T10:00:00".into()),
            ..ImportOptions::default()
        },
    )
    .await
    .expect("import rec v3");
    assert_eq!(v3_report.status, "ok");

    let peer_hist: BTreeSet<String> = run_read_query(
        &target,
        db,
        r#"match $c isa VocabularyConcept, has conceptKey "rec:Peer", has historyNote $h; select $h;"#,
    )
    .await
    .into_iter()
    .filter_map(|r| r.get("h").cloned())
    .collect();
    assert_eq!(
        peer_hist,
        BTreeSet::from(["1.0 definition: Peer v1 definition.".to_string()])
    );

    server.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crosswalks_survive_reverse_import_order_and_warn_when_unresolved() {
    let mut server = TypeDbServer::start();
    let target = TypeDbTarget::local(server.address.clone());
    let db = "vocab_crosswalk_order";

    setup_lingo_vocabularies_db(&target, db).await;

    let tmp = tempfile::tempdir().expect("tempdir");
    let oslc_path = tmp.path().join("oslc-cm-3.0.ttl");
    let seon_path = tmp.path().join("seon-spo.owl");
    let pending_v1_path = tmp.path().join("pending-v1.ttl");
    let pending_v2_path = tmp.path().join("pending-v2.ttl");

    std::fs::write(&oslc_path, OSLC_CM_V30_TTL).unwrap();
    std::fs::write(&seon_path, SEON_SPO_OWL).unwrap();
    std::fs::write(
        &pending_v1_path,
        r#"
@prefix skos: <http://www.w3.org/2004/02/skos/core#> .
@prefix p:    <http://example.org/pending#> .

<http://example.org/pending#> a skos:ConceptScheme ; skos:prefLabel "Pending"@en .
p:Source a skos:Concept ;
    skos:prefLabel "Source"@en ;
    skos:topConceptOf <http://example.org/pending#> ;
    skos:exactMatch <http://example.org/never-imported#Target> .
"#,
    )
    .unwrap();
    std::fs::write(
        &pending_v2_path,
        r#"
@prefix skos: <http://www.w3.org/2004/02/skos/core#> .
@prefix p:    <http://example.org/pending#> .

<http://example.org/pending#> a skos:ConceptScheme ; skos:prefLabel "Pending"@en .
p:Source a skos:Concept ;
    skos:prefLabel "Source"@en ;
    skos:topConceptOf <http://example.org/pending#> .
"#,
    )
    .unwrap();

    // 0. Offline mode (no live DB) warns on external crosswalk, does not over-report crosswalkCount,
    // and emits valid TypeQL batches that execute cleanly against TypeDB 3.14.
    let offline_out = tmp.path().join("offline-out");
    let offline_report = import_vocabulary(
        std::slice::from_ref(&oslc_path),
        &ImportOptions {
            parse: ParseOptions {
                scheme_key: Some("oslc-cm".into()),
                language: "en".into(),
                ..ParseOptions::default()
            },
            output_dir: Some(offline_out.clone()),
            ..ImportOptions::default()
        },
    )
    .await
    .expect("offline OSLC import");
    assert_eq!(offline_report.status, "warn");
    assert_eq!(offline_report.crosswalk_count, 0);
    assert_eq!(offline_report.unresolved_crosswalk_count, 1);
    assert!(offline_report
        .validation
        .findings
        .iter()
        .any(|f| f.code == "UNRESOLVED_CROSSWALK"));

    let offline_db = "vocab_offline_batch_smoke";
    setup_lingo_vocabularies_db(&target, offline_db).await;
    let addresses = Addresses::try_from_address_str(&target.address).expect("address");
    let credentials = Credentials::new(&target.username, &target.password);
    let driver = TypeDBDriver::new(
        addresses,
        credentials,
        DriverOptions::new(DriverTlsConfig::disabled()),
    )
    .await
    .expect("connect");
    for batch_path in &offline_report.output_files {
        let content = read_file(batch_path);
        let tx = driver
            .transaction(offline_db, TransactionType::Write)
            .await
            .expect("open offline batch write tx");
        for raw_stmt in content.split("\n\n") {
            let stmt: String = raw_stmt
                .lines()
                .filter(|line| !line.trim_start().starts_with('#'))
                .collect::<Vec<_>>()
                .join("\n");
            let trimmed = stmt.trim();
            if !trimmed.is_empty() {
                tx.query(trimmed).await.unwrap_or_else(|e| {
                    panic!(
                        "offline batch {} failed on:\n{trimmed}\nerror: {e}",
                        batch_path.display()
                    )
                });
            }
        }
        tx.commit().await.unwrap_or_else(|e| {
            panic!("offline batch {} commit failed: {e}", batch_path.display())
        });
    }

    // 1. Import OSLC BEFORE SEON (reverse order!) -> warns, reports unresolved=1 / resolved=0, defers via placeholder
    let oslc_report = import_vocabulary(
        &[oslc_path],
        &ImportOptions {
            parse: ParseOptions {
                scheme_key: Some("oslc-cm".into()),
                domains: vec!["software-engineering".into()],
                language: "en".into(),
                ..ParseOptions::default()
            },
            target: Some(target.clone()),
            database: Some(db.into()),
            strict: true,
            ..ImportOptions::default()
        },
    )
    .await
    .expect("import OSLC before SEON");
    assert!(oslc_report.applied);
    assert_eq!(oslc_report.status, "warn");
    assert_eq!(oslc_report.crosswalk_count, 0);
    assert_eq!(oslc_report.unresolved_crosswalk_count, 1);
    assert!(oslc_report
        .validation
        .findings
        .iter()
        .any(|f| f.code == "UNRESOLVED_CROSSWALK"));

    let lingo_queries = sibling_repo("ontology-lingo").join("queries");

    // Placeholder must NOT leak into V02 or V07 before SEON arrives
    let v02_before = run_read_query(
        &target,
        db,
        &read_file(&lingo_queries.join("v02-scheme-concepts-and-top-concepts.tql")),
    )
    .await;
    assert_eq!(v02_before.len(), 6);
    let v07_before = run_read_query(
        &target,
        db,
        &read_file(&lingo_queries.join("v07-crosswalks-and-inverses.tql")),
    )
    .await;
    assert!(v07_before.is_empty());

    // 2. Import SEON SECOND -> automatically adopts OSLC's deferred crosswalk and removes the placeholder!
    let seon_report = import_vocabulary(
        &[seon_path],
        &ImportOptions {
            parse: ParseOptions {
                scheme_key: Some("seon-spo".into()),
                domains: vec!["software-engineering".into()],
                language: "en".into(),
                ..ParseOptions::default()
            },
            target: Some(target.clone()),
            database: Some(db.into()),
            strict: true,
            ..ImportOptions::default()
        },
    )
    .await
    .expect("import SEON after OSLC");
    assert!(seon_report.applied);
    assert_eq!(seon_report.status, "ok");
    assert_eq!(seon_report.adopted_crosswalk_count, 1);
    assert_eq!(seon_report.unresolved_crosswalk_count, 0);

    // V07 MUST now return both forward narrowMatch and inverted broadMatch!
    let v07_after = run_read_query(
        &target,
        db,
        &read_file(&lingo_queries.join("v07-crosswalks-and-inverses.tql")),
    )
    .await;
    assert!(v07_after.iter().any(|r| {
        r.get("sourceKey").map(String::as_str) == Some("oslc-cm:Defect")
            && r.get("matchKind").map(String::as_str) == Some("narrowMatch")
            && r.get("targetKey").map(String::as_str) == Some("seon-spo:SoftwareIssue")
    }));
    assert!(v07_after.iter().any(|r| {
        r.get("sourceKey").map(String::as_str) == Some("seon-spo:SoftwareIssue")
            && r.get("matchKind").map(String::as_str) == Some("broadMatch")
            && r.get("targetKey").map(String::as_str) == Some("oslc-cm:Defect")
    }));

    // Zero _unresolved: placeholders left in Knowledge!
    let remaining_stubs = run_read_query(
        &target,
        db,
        r#"match $c isa VocabularyConcept, has conceptKey $k; $k like "^_unresolved:"; select $k;"#,
    )
    .await;
    assert!(
        remaining_stubs.is_empty(),
        "placeholder should have been removed after SEON adoption, found {remaining_stubs:?}"
    );

    // 3. Dropping an unresolved crosswalk before target ever arrives must clean up the orphaned placeholder!
    let pend_v1 = import_vocabulary(
        &[pending_v1_path],
        &ImportOptions {
            parse: ParseOptions {
                scheme_key: Some("pending".into()),
                scheme_version: Some("1.0".into()),
                language: "en".into(),
                ..ParseOptions::default()
            },
            target: Some(target.clone()),
            database: Some(db.into()),
            ..ImportOptions::default()
        },
    )
    .await
    .expect("import pending v1");
    assert_eq!(pend_v1.unresolved_crosswalk_count, 1);

    let stubs_after_v1 = run_read_query(
        &target,
        db,
        r#"match $c isa VocabularyConcept, has conceptKey $k; $k like "^_unresolved:"; select $k;"#,
    )
    .await;
    assert_eq!(stubs_after_v1.len(), 1);

    let pend_v2 = import_vocabulary(
        &[pending_v2_path],
        &ImportOptions {
            parse: ParseOptions {
                scheme_key: Some("pending".into()),
                scheme_version: Some("2.0".into()),
                language: "en".into(),
                ..ParseOptions::default()
            },
            target: Some(target.clone()),
            database: Some(db.into()),
            ..ImportOptions::default()
        },
    )
    .await
    .expect("import pending v2");
    assert_eq!(pend_v2.status, "ok");
    assert_eq!(pend_v2.unresolved_crosswalk_count, 0);

    let stubs_after_v2 = run_read_query(
        &target,
        db,
        r#"match $c isa VocabularyConcept, has conceptKey $k; $k like "^_unresolved:"; select $k;"#,
    )
    .await;
    assert!(
        stubs_after_v2.is_empty(),
        "orphaned placeholder must be deleted when its last crosswalk is dropped, found {stubs_after_v2:?}"
    );

    server.stop();
}

// ── Test helpers ────────────────────────────────────────────────────────────

async fn setup_lingo_vocabularies_db(target: &TypeDbTarget, database: &str) {
    create_database(target, database)
        .await
        .expect("create database");

    let gist = sibling_repo("ontology-gist");
    let lingo = sibling_repo("ontology-lingo");

    let schema_files = [
        gist.join("schema/self-describing-schema.tql"),
        gist.join("schema/gistCore.tql"),
        gist.join("schema/package-provenance.tql"),
        gist.join("schema/administrative-operations.tql"),
        lingo.join("schema/vocabularies.tql"),
    ];
    let blobs: Vec<String> = schema_files.iter().map(|p| read_file(p)).collect();
    apply_schema(target, database, &blobs)
        .await
        .expect("apply gist + lingo vocabularies schema");

    let seeds = read_file(&lingo.join("data/vocabularies-categories.tql"));
    apply_write(target, database, &seeds)
        .await
        .expect("apply vocabularies-categories seed data");
}

async fn run_read_query(
    target: &TypeDbTarget,
    database: &str,
    query: &str,
) -> Vec<std::collections::BTreeMap<String, String>> {
    let addresses = Addresses::try_from_address_str(&target.address).expect("address");
    let credentials = Credentials::new(&target.username, &target.password);
    let driver = TypeDBDriver::new(
        addresses,
        credentials,
        DriverOptions::new(DriverTlsConfig::disabled()),
    )
    .await
    .expect("connect");

    let tx = driver
        .transaction(database, TransactionType::Read)
        .await
        .expect("open read tx");
    let answer = tx.query(query).await.expect("run read query");
    let mut rows = Vec::new();
    if let QueryAnswer::ConceptRowStream(header, mut stream) = answer {
        let cols: Vec<String> = header.column_names.clone();
        while let Some(row) = stream.next().await {
            let row = row.expect("row");
            let mut map = std::collections::BTreeMap::new();
            for col in &cols {
                if let Some(concept) = row.get(col.as_str()).expect("col") {
                    let text = if let Some(s) = concept.try_get_string() {
                        s.to_string()
                    } else if let Some(b) = concept.try_get_boolean() {
                        b.to_string()
                    } else if let Some(i) = concept.try_get_integer() {
                        i.to_string()
                    } else if let Some(dt) = concept.try_get_datetime() {
                        dt.format("%Y-%m-%dT%H:%M:%S").to_string()
                    } else {
                        format!("{concept:?}")
                    };
                    map.insert(col.clone(), text);
                }
            }
            rows.push(map);
        }
    }
    rows
}

fn sibling_repo(name: &str) -> PathBuf {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for ancestor in manifest.ancestors() {
        let candidate = ancestor.join(name);
        if candidate.join("package.json").is_file() {
            return candidate;
        }
    }
    panic!("sibling repo '{name}' not found in ancestors of {}", manifest.display());
}

fn read_file(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}
