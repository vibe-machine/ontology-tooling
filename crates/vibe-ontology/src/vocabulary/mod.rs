//! SKOS reference vocabulary importer targeting `ontology-lingo`'s SKOS-on-gist
//! schema (`schema/vocabularies.tql`).
//!
//! Normalizes external standards — Turtle / N-Triples (`.ttl`, `.nt`), RDF/XML & OWL
//! (`.owl`, `.rdf`, `.xml`), JSON-LD (`.jsonld`), and JSON Schema (`.json` files or
//! directories such as `cdevents-spec/schemas/`) — into one canonical IR, enforces
//! W3C SKOS integrity conditions (S9/S37, S13, S14, S27, S46), and emits idempotent
//! transaction-safe TypeQL write batches with full V10 version diffing.

pub mod ir;
pub mod json_ld;
pub mod json_schema;
pub mod rdf;
pub mod rdf_xml;
pub mod turtle;
pub mod typeql;
pub mod validate;

use std::path::{Path, PathBuf};

use crate::apply::TypeDbTarget;
use crate::error::{Error, Result};

pub use ir::{
    CrosswalkIr, CrosswalkStrengthKind, ExistingCollectionState, ExistingConceptState,
    ExistingCrosswalkState, ExistingSchemeState, FindingSeverity, GoverningBodySpec, ImportDiff,
    ImportMode, ImportReport, InputFormat, ParseOptions, PendingPlaceholderAdoption,
    ResolvedExternalTarget, SourceConstructKind, TypeQlBatch, ValidationFinding, ValidationReport,
    VocabularyCollectionIr, VocabularyConceptIr, VocabularySchemeIr,
};
pub use typeql::{
    apply_import_plan, audit_live_integrity, build_import_plan, fetch_existing_import_state,
    fetch_existing_scheme_state, ImportPlan, DEFAULT_MAX_BATCH_BLOCKS, UNRESOLVED_CONCEPT_PREFIX,
};
pub use validate::validate_and_remediate;

/// Full options for executing a vocabulary import pipeline.
#[derive(Debug, Clone)]
pub struct ImportOptions {
    pub parse: ParseOptions,
    pub strict: bool,
    pub dry_run: bool,
    pub output_dir: Option<PathBuf>,
    pub target: Option<TypeDbTarget>,
    pub database: Option<String>,
    pub max_batch_blocks: usize,
    /// Optional deterministic timestamp override (`YYYY-MM-DDTHH:MM:SS`), mainly for tests.
    pub imported_at: Option<String>,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            parse: ParseOptions::with_default_language(),
            strict: false,
            dry_run: false,
            output_dir: None,
            target: None,
            database: None,
            max_batch_blocks: DEFAULT_MAX_BATCH_BLOCKS,
            imported_at: None,
        }
    }
}

/// Detect the input format from explicit override or file/directory inspection.
pub fn detect_input_format(inputs: &[PathBuf], explicit: Option<InputFormat>) -> Result<InputFormat> {
    if let Some(fmt) = explicit {
        return Ok(fmt);
    }
    let first = inputs
        .first()
        .ok_or_else(|| Error::Invalid("at least one --input path is required".to_string()))?;
    if first.is_dir() {
        // Directory of JSON schemas (e.g. cdevents-spec/schemas/)
        return Ok(InputFormat::JsonSchema);
    }
    let ext = first
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("ttl" | "turtle" | "nt" | "ntriples") => Ok(InputFormat::Turtle),
        Some("owl" | "rdf" | "xml") => Ok(InputFormat::RdfXml),
        Some("jsonld") => Ok(InputFormat::JsonLd),
        Some("json") => {
            // Inspect top-level JSON keys to distinguish JSON-LD from JSON Schema
            let text = std::fs::read_to_string(first).map_err(|source| Error::Io {
                path: first.clone(),
                source,
            })?;
            let val: serde_json::Value =
                serde_json::from_str(&text).map_err(|source| Error::Json {
                    path: first.clone(),
                    source,
                })?;
            if is_json_ld_document(&val) {
                Ok(InputFormat::JsonLd)
            } else {
                Ok(InputFormat::JsonSchema)
            }
        }
        other => Err(Error::Invalid(format!(
            "could not infer vocabulary format for '{}' (extension: {:?}); pass --input-format explicitly",
            first.display(),
            other
        ))),
    }
}

fn is_json_ld_document(val: &serde_json::Value) -> bool {
    match val {
        serde_json::Value::Object(map) => {
            map.contains_key("@context") || map.contains_key("@graph")
        }
        serde_json::Value::Array(items) => items.iter().any(is_json_ld_document),
        _ => false,
    }
}

/// Parse one or more input paths into a normalized [`VocabularySchemeIr`].
pub fn parse_vocabulary_paths(
    inputs: &[PathBuf],
    options: &ParseOptions,
) -> Result<VocabularySchemeIr> {
    let format = detect_input_format(inputs, options.input_format)?;
    match format {
        InputFormat::JsonSchema => json_schema::parse_json_schema_paths(inputs, options),
        InputFormat::Turtle | InputFormat::RdfXml | InputFormat::JsonLd => {
            let mut merged = rdf::RdfGraph::default();
            for path in inputs {
                let text = std::fs::read_to_string(path).map_err(|source| Error::Io {
                    path: path.clone(),
                    source,
                })?;
                let file_fmt = detect_input_format(std::slice::from_ref(path), options.input_format)?;
                let g = match file_fmt {
                    InputFormat::Turtle => turtle::parse_turtle(&text, options.source_uri.as_deref())?,
                    InputFormat::RdfXml => rdf_xml::parse_rdf_xml(&text, options.source_uri.as_deref())?,
                    InputFormat::JsonLd => json_ld::parse_json_ld(&text, options.source_uri.as_deref())?,
                    InputFormat::JsonSchema => {
                        return Err(Error::Invalid(format!(
                            "cannot mix JSON Schema input '{}' with RDF inputs in one scheme",
                            path.display()
                        )));
                    }
                };
                merged.merge(g);
            }
            let default_stem = inputs
                .first()
                .and_then(|p| p.file_stem())
                .and_then(|s| s.to_str())
                .unwrap_or("vocabulary");
            rdf::rdf_graph_to_vocabulary_ir(&merged, default_stem, options)
        }
    }
}

/// End-to-end vocabulary import pipeline:
/// 1. Parse RDF/Turtle/OWL/JSON-LD or JSON Schema inputs into normalized IR.
/// 2. Run S13 label deduplication and S27/S46 integrity checks.
/// 3. If a live TypeDB target + database are configured, inspect existing scheme state for V10 diff.
/// 4. Build idempotent, transaction-safe TypeQL write batches.
/// 5. Optionally write `.tql` batches to `output_dir`.
/// 6. Unless `dry_run` (or strict pre-apply failure), apply batches to TypeDB and run live S27/S46 audits.
pub async fn import_vocabulary(
    inputs: &[PathBuf],
    options: &ImportOptions,
) -> Result<ImportReport> {
    let mut scheme = parse_vocabulary_paths(inputs, &options.parse)?;
    let mut validation = validate_and_remediate(&mut scheme);

    if options.strict && validation.has_strict_failures() {
        return Err(Error::Invalid(format_strict_failure(&validation)));
    }

    let has_live_db = options.target.is_some() && options.database.is_some();
    if options.target.is_some() != options.database.is_some() {
        return Err(Error::Invalid(
            "both --address and --database must be provided together to target a live TypeDB database"
                .to_string(),
        ));
    }

    let existing = if has_live_db {
        fetch_existing_import_state(
            options.target.as_ref().unwrap(),
            options.database.as_deref().unwrap(),
            &scheme,
        )
        .await?
    } else {
        ExistingSchemeState::default()
    };

    let plan = build_import_plan(
        &scheme,
        &existing,
        options.imported_at.as_deref(),
        options.max_batch_blocks,
    );
    validation.findings.extend(plan.plan_findings.clone());

    let mut output_files = Vec::new();
    if let Some(ref out_dir) = options.output_dir {
        output_files = write_batches_to_dir(out_dir, &scheme, &plan)?;
    }

    let mut applied = false;
    if has_live_db && !options.dry_run {
        let target = options.target.as_ref().unwrap();
        let db = options.database.as_deref().unwrap();
        apply_import_plan(target, db, &plan).await?;
        applied = true;
        audit_live_integrity(target, db, &scheme.scheme_key, &mut validation).await?;
        if options.strict && validation.has_strict_failures() {
            return Err(Error::Invalid(format_strict_failure(&validation)));
        }
    }

    let status = if validation.has_strict_failures() || plan.unresolved_crosswalk_count > 0 {
        "warn".to_string()
    } else {
        "ok".to_string()
    };

    Ok(ImportReport {
        status,
        scheme_key: scheme.scheme_key.clone(),
        name: scheme.name.clone(),
        scheme_version: scheme.scheme_version.clone(),
        source_uri: scheme.source_uri.clone(),
        import_mode: scheme.import_mode,
        default_language: scheme.default_language.clone(),
        domains: scheme.domains.iter().cloned().collect(),
        imported_at: plan.imported_at,
        concept_count: scheme.concepts.len(),
        top_concept_count: scheme.concepts.values().filter(|c| c.is_top_concept).count(),
        collection_count: scheme.collections.len(),
        crosswalk_count: plan.resolved_crosswalk_count,
        unresolved_crosswalk_count: plan.unresolved_crosswalk_count,
        adopted_crosswalk_count: plan.adopted_crosswalk_count,
        source_construct_counts: typeql::source_construct_counts(&scheme),
        batch_count: plan.batches.len(),
        applied,
        dry_run: options.dry_run,
        diff: plan.diff,
        validation,
        output_files,
    })
}

fn write_batches_to_dir(
    out_dir: &Path,
    scheme: &VocabularySchemeIr,
    plan: &ImportPlan,
) -> Result<Vec<PathBuf>> {
    std::fs::create_dir_all(out_dir).map_err(|source| Error::Io {
        path: out_dir.to_path_buf(),
        source,
    })?;
    let mut paths = Vec::with_capacity(plan.batches.len());
    for batch in &plan.batches {
        let filename = format!("{:04}-{}.tql", batch.index, batch.label);
        let path = out_dir.join(filename);
        let header = format!(
            "# Generated by `ont import-vocabulary` for scheme {} v{} (batch {:04}: {}, {} statements)\n\n",
            scheme.scheme_key, scheme.scheme_version, batch.index, batch.label, batch.statement_count
        );
        std::fs::write(&path, format!("{header}{}", batch.query)).map_err(|source| Error::Io {
            path: path.clone(),
            source,
        })?;
        paths.push(path);
    }
    Ok(paths)
}

fn format_strict_failure(report: &ValidationReport) -> String {
    let details: Vec<String> = report
        .findings
        .iter()
        .filter(|f| f.code == "S27" || f.code == "S46" || matches!(f.severity, FindingSeverity::Error))
        .map(|f| format!("[{}] {}", f.code, f.message))
        .collect();
    format!(
        "strict SKOS validation failed ({} S27 conflict(s), {} S46 conflict(s)): {}",
        report.s27_conflict_count,
        report.s46_conflict_count,
        details.join("; ")
    )
}
