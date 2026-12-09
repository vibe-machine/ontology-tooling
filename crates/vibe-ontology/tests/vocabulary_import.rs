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
