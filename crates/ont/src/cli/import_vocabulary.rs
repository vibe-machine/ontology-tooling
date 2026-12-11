use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Args, ValueEnum};
use vibe_ontology::apply::TypeDbTarget;
use vibe_ontology::vocabulary::{
    import_vocabulary, ImportMode, ImportOptions, ImportReport, InputFormat, ParseOptions,
    DEFAULT_MAX_BATCH_BLOCKS,
};

use super::{emit_json, Cli, Format};

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputFormatArg {
    Turtle,
    RdfXml,
    JsonLd,
    JsonSchema,
}

impl From<InputFormatArg> for InputFormat {
    fn from(value: InputFormatArg) -> Self {
        match value {
            InputFormatArg::Turtle => InputFormat::Turtle,
            InputFormatArg::RdfXml => InputFormat::RdfXml,
            InputFormatArg::JsonLd => InputFormat::JsonLd,
            InputFormatArg::JsonSchema => InputFormat::JsonSchema,
        }
    }
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportModeArg {
    NativeSkos,
    OntologyGlossaryProjection,
}

impl From<ImportModeArg> for ImportMode {
    fn from(value: ImportModeArg) -> Self {
        match value {
            ImportModeArg::NativeSkos => ImportMode::NativeSkos,
            ImportModeArg::OntologyGlossaryProjection => ImportMode::OntologyGlossaryProjection,
        }
    }
}

/// Import an external SKOS/RDF/Turtle/OWL/JSON-LD or JSON Schema vocabulary
/// into `ontology-lingo`'s SKOS schema (or emit idempotent TypeQL batches).
#[derive(Args, Debug, Clone)]
pub struct ImportVocabularyArgs {
    /// Input vocabulary file or directory (.ttl, .nt, .owl, .rdf, .xml, .jsonld, or JSON Schema .json / dir).
    #[arg(long, short = 'i', required = true)]
    pub input: Vec<PathBuf>,

    /// Explicit input format override (auto-detected from extension or directory when omitted).
    #[arg(long = "input-format", value_enum)]
    pub input_format: Option<InputFormatArg>,

    /// Stable ConceptScheme key (e.g. oslc-cm, seon-spo, cdevents, schema-org).
    #[arg(long)]
    pub scheme_key: Option<String>,

    /// Human-readable ConceptScheme display name override.
    #[arg(long)]
    pub name: Option<String>,

    /// ConceptScheme version override (e.g. 3.1, 0.4).
    #[arg(long = "scheme-version", alias = "version")]
    pub scheme_version: Option<String>,

    /// Canonical external source URI override for the ConceptScheme.
    #[arg(long)]
    pub source_uri: Option<String>,

    /// One or more VocabularyDomain names to tag the scheme with (e.g. software-engineering).
    #[arg(long = "domain")]
    pub domains: Vec<String>,

    /// Governing body organization name (e.g. "OASIS Open").
    #[arg(long)]
    pub governing_body: Option<String>,

    /// Governing body organization ID override (defaults to org-<slug>).
    #[arg(long)]
    pub governing_body_id: Option<String>,

    /// Governing body canonical source URI.
    #[arg(long)]
    pub governing_body_uri: Option<String>,

    /// Preferred BCP 47 language tag for deterministic literal selection.
    #[arg(long, default_value = "en")]
    pub language: String,

    /// Import mode override ("native-skos" or "ontology-glossary-projection").
    #[arg(long, value_enum)]
    pub import_mode: Option<ImportModeArg>,

    /// Fail on SKOS integrity conflicts (S27 related/broaderTransitive, S46 exactMatch/broadMatch/relatedMatch).
    #[arg(long)]
    pub strict: bool,

    /// Parse, validate, and compute diff without writing to TypeDB.
    #[arg(long)]
    pub dry_run: bool,

    /// Write generated idempotent TypeQL batch files to this directory.
    #[arg(long, short = 'o')]
    pub output_dir: Option<PathBuf>,

    /// TypeDB server address (e.g. 127.0.0.1:1729). Used with --database to apply directly.
    #[arg(long, env = "TYPEDB_ADDRESS")]
    pub address: Option<String>,

    /// Target TypeDB database name (e.g. knowledge).
    #[arg(long, env = "TYPEDB_DATABASE")]
    pub database: Option<String>,

    /// TypeDB username.
    #[arg(long, default_value = "admin", env = "TYPEDB_USERNAME")]
    pub username: String,

    /// TypeDB password.
    #[arg(long, default_value = "password", env = "TYPEDB_PASSWORD")]
    pub password: String,

    /// Enable TLS when connecting to TypeDB.
    #[arg(long)]
    pub tls: bool,

    /// Maximum TypeQL write statements per batch (clamped to 1..=50).
    #[arg(long, default_value_t = DEFAULT_MAX_BATCH_BLOCKS)]
    pub max_batch_blocks: usize,
}

pub async fn run(cli: &Cli, args: &ImportVocabularyArgs) -> Result<()> {
    let target = args.address.as_ref().map(|addr| TypeDbTarget {
        address: addr.clone(),
        username: args.username.clone(),
        password: args.password.clone(),
        tls_enabled: args.tls,
    });

    let options = ImportOptions {
        parse: ParseOptions {
            input_format: args.input_format.map(Into::into),
            scheme_key: args.scheme_key.clone(),
            name: args.name.clone(),
            scheme_version: args.scheme_version.clone(),
            source_uri: args.source_uri.clone(),
            domains: args.domains.clone(),
            governing_body: args.governing_body.clone(),
            governing_body_id: args.governing_body_id.clone(),
            governing_body_uri: args.governing_body_uri.clone(),
            language: args.language.clone(),
            import_mode: args.import_mode.map(Into::into),
        },
        strict: args.strict,
        dry_run: args.dry_run,
        output_dir: args.output_dir.clone(),
        target,
        database: args.database.clone(),
        max_batch_blocks: args.max_batch_blocks,
        imported_at: None,
    };

    let report = import_vocabulary(&args.input, &options)
        .await
        .context("import vocabulary")?;

    if !cli.quiet && !report.validation.findings.is_empty() && Format::resolve(cli.format) == Format::Text {
        for f in &report.validation.findings {
            eprintln!("  [{:?}] {}: {}", f.severity, f.code, f.message);
        }
    }

    match Format::resolve(cli.format) {
        Format::Json => emit_json(&report)?,
        Format::Text => emit_text(&report),
    }
    Ok(())
}

fn emit_text(report: &ImportReport) {
    println!(
        "import-vocabulary: {} ({}) v{} [{}]",
        report.scheme_key, report.name, report.scheme_version, report.status
    );
    println!("  mode:        {}", report.import_mode.as_str());
    println!("  sourceUri:   {}", report.source_uri);
    if !report.domains.is_empty() {
        println!("  domains:     {}", report.domains.join(", "));
    }
    println!(
        "  harvested:   {} concepts ({} top), {} collections, {} crosswalks (unresolved={}, adopted={})",
        report.concept_count,
        report.top_concept_count,
        report.collection_count,
        report.crosswalk_count,
        report.unresolved_crosswalk_count,
        report.adopted_crosswalk_count
    );
    println!(
        "  diff (V10):  +{} added, ~{} changed, -{} deprecated, ={} unchanged",
        report.diff.added_count(),
        report.diff.changed_count(),
        report.diff.deprecated_count(),
        report.diff.unchanged_keys.len()
    );
    println!(
        "  integrity:   S13 deduplicated={}, S27 conflicts={}, S46 conflicts={}",
        report.validation.s13_deduplicated_count,
        report.validation.s27_conflict_count,
        report.validation.s46_conflict_count
    );
    println!(
        "  batches:     {} (applied={}, dryRun={})",
        report.batch_count, report.applied, report.dry_run
    );
    for path in &report.output_files {
        println!("  wrote:       {}", path.display());
    }
}
