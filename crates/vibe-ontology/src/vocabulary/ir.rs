//! Normalized intermediate representation (IR) for external vocabularies
//! targeting `ontology-lingo`'s SKOS-on-gist schema (`schema/vocabularies.tql`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Supported vocabulary input formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InputFormat {
    Turtle,
    RdfXml,
    JsonLd,
    JsonSchema,
}

impl InputFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Turtle => "turtle",
            Self::RdfXml => "rdf-xml",
            Self::JsonLd => "json-ld",
            Self::JsonSchema => "json-schema",
        }
    }
}

/// How the vocabulary was harvested into SKOS (`ConceptScheme.importMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImportMode {
    NativeSkos,
    OntologyGlossaryProjection,
}

impl ImportMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NativeSkos => "native-skos",
            Self::OntologyGlossaryProjection => "ontology-glossary-projection",
        }
    }
}

/// Origin construct for each harvested `VocabularyConcept` (`SourceConstruct.name`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SourceConstructKind {
    SkosConcept,
    OwlClass,
    RdfProperty,
    JsonSchema,
}

impl SourceConstructKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SkosConcept => "skos-concept",
            Self::OwlClass => "owl-class",
            Self::RdfProperty => "rdf-property",
            Self::JsonSchema => "json-schema",
        }
    }
}

/// Mapping strength for `conceptCrosswalk` (`CrosswalkStrength.name`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CrosswalkStrengthKind {
    ExactMatch,
    CloseMatch,
    BroadMatch,
    NarrowMatch,
    RelatedMatch,
}

impl CrosswalkStrengthKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ExactMatch => "exactMatch",
            Self::CloseMatch => "closeMatch",
            Self::BroadMatch => "broadMatch",
            Self::NarrowMatch => "narrowMatch",
            Self::RelatedMatch => "relatedMatch",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "exactMatch" => Some(Self::ExactMatch),
            "closeMatch" => Some(Self::CloseMatch),
            "broadMatch" => Some(Self::BroadMatch),
            "narrowMatch" => Some(Self::NarrowMatch),
            "relatedMatch" => Some(Self::RelatedMatch),
            _ => None,
        }
    }
}

/// Governing standards body (`GoverningBody` sub `Organization`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoverningBodySpec {
    pub organization_id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_uri: Option<String>,
}

/// Normalized `VocabularyConcept` record in the IR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VocabularyConceptIr {
    pub concept_key: String,
    pub source_uri: String,
    pub source_construct: SourceConstructKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pref_label: Option<String>,
    pub alt_labels: BTreeSet<String>,
    pub hidden_labels: BTreeSet<String>,
    pub notations: BTreeSet<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub definition: Option<String>,
    pub scope_notes: BTreeSet<String>,
    pub examples: BTreeSet<String>,
    pub vocabulary_notes: BTreeSet<String>,
    pub editorial_notes: BTreeSet<String>,
    pub history_notes: BTreeSet<String>,
    pub change_notes: BTreeSet<String>,
    pub deprecated: bool,
    pub is_top_concept: bool,
    /// `concept_key`s of direct broader parents within the same scheme.
    pub broader_keys: BTreeSet<String>,
    /// `concept_key`s of symmetric related concepts within the same scheme.
    pub related_keys: BTreeSet<String>,
}

/// Normalized `VocabularyCollection` record in the IR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VocabularyCollectionIr {
    pub collection_key: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_uri: Option<String>,
    /// `concept_key`s of member concepts (`conceptInCollection`).
    pub member_concept_keys: BTreeSet<String>,
    /// `collection_key`s of nested sub-collections (`collectionInCollection`).
    pub sub_collection_keys: BTreeSet<String>,
}

/// Normalized cross-vocabulary mapping (`conceptCrosswalk`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrosswalkIr {
    pub source_concept_key: String,
    /// Target concept canonical URI (resolved to an existing concept by `sourceUri` or in-batch `conceptKey`).
    pub target_uri: String,
    /// Resolved `concept_key` when the target is in the same scheme/import batch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_concept_key: Option<String>,
    pub strength: CrosswalkStrengthKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
}

/// Complete normalized vocabulary ready for validation, diffing, and TypeQL emission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VocabularySchemeIr {
    pub scheme_key: String,
    pub name: String,
    pub scheme_version: String,
    pub source_uri: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub default_language: String,
    pub import_mode: ImportMode,
    pub domains: BTreeSet<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub governing_body: Option<GoverningBodySpec>,
    pub concepts: BTreeMap<String, VocabularyConceptIr>,
    pub collections: BTreeMap<String, VocabularyCollectionIr>,
    pub crosswalks: BTreeSet<CrosswalkIr>,
    /// Warnings gathered during parsing/normalization (e.g. S9/S37 overlap, S14 multiple prefLabels).
    pub parse_warnings: Vec<ValidationFinding>,
}

/// Options controlling vocabulary parsing and metadata overrides.
#[derive(Debug, Clone, Default)]
pub struct ParseOptions {
    pub input_format: Option<InputFormat>,
    pub scheme_key: Option<String>,
    pub name: Option<String>,
    pub scheme_version: Option<String>,
    pub source_uri: Option<String>,
    pub domains: Vec<String>,
    pub governing_body: Option<String>,
    pub governing_body_id: Option<String>,
    pub governing_body_uri: Option<String>,
    pub language: String,
    pub import_mode: Option<ImportMode>,
}

impl ParseOptions {
    pub fn with_default_language() -> Self {
        Self {
            language: "en".to_string(),
            ..Self::default()
        }
    }
}

/// Integrity finding severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FindingSeverity {
    Info,
    Warning,
    Error,
}

/// SKOS integrity condition or parser hygiene finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidationFinding {
    /// Integrity condition code, e.g. `S9`, `S13`, `S14`, `S27`, `S46`, `CYCLE`.
    pub code: String,
    pub severity: FindingSeverity,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub concept_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub related_concept_key: Option<String>,
}

/// Summary of SKOS integrity checks (S13 deduplication + S27/S46 conflict audit).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidationReport {
    pub s13_deduplicated_count: usize,
    pub s27_conflict_count: usize,
    pub s46_conflict_count: usize,
    pub findings: Vec<ValidationFinding>,
}

impl ValidationReport {
    pub fn has_strict_failures(&self) -> bool {
        self.s27_conflict_count > 0
            || self.s46_conflict_count > 0
            || self
                .findings
                .iter()
                .any(|f| matches!(f.severity, FindingSeverity::Error))
    }
}

/// Existing state of a concept in Knowledge prior to re-import (for V10 diffing
/// and reconciling dropped attributes/edges).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExistingConceptState {
    pub concept_key: String,
    pub source_uri: String,
    pub pref_label: Option<String>,
    pub definition: Option<String>,
    pub concept_version: Option<String>,
    pub deprecated: bool,
    pub source_construct: Option<String>,
    pub alt_labels: BTreeSet<String>,
    pub hidden_labels: BTreeSet<String>,
    pub notations: BTreeSet<String>,
    pub scope_notes: BTreeSet<String>,
    pub examples: BTreeSet<String>,
    pub vocabulary_notes: BTreeSet<String>,
    pub editorial_notes: BTreeSet<String>,
    pub history_notes: BTreeSet<String>,
    pub change_notes: BTreeSet<String>,
    pub is_top_concept: bool,
    pub broader_keys: BTreeSet<String>,
}

/// Existing state of a `VocabularyCollection` in Knowledge prior to re-import.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExistingCollectionState {
    pub collection_key: String,
    pub name: String,
    pub description: Option<String>,
    pub source_uri: Option<String>,
    pub member_concept_keys: BTreeSet<String>,
    pub sub_collection_keys: BTreeSet<String>,
}

/// Existing outgoing `conceptCrosswalk` link stored in Knowledge.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ExistingCrosswalkState {
    pub source_concept_key: String,
    pub target_concept_key: String,
    pub target_source_uri: String,
    pub strength: CrosswalkStrengthKind,
    pub rationale: Option<String>,
    pub target_is_placeholder: bool,
}

/// An existing target `VocabularyConcept` resolved in Knowledge by `sourceUri`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedExternalTarget {
    pub concept_key: String,
    pub is_placeholder: bool,
}

/// An unschemed placeholder `VocabularyConcept` in Knowledge whose `sourceUri`
/// matches an incoming concept of the scheme being imported, along with all
/// incoming crosswalks waiting to be re-linked to the real concept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingPlaceholderAdoption {
    pub stub_concept_key: String,
    pub source_uri: String,
    pub incoming_crosswalks: Vec<ExistingCrosswalkState>,
}

/// Existing state of a `ConceptScheme` (and relevant cross-scheme targets/placeholders)
/// in Knowledge prior to import or re-import.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExistingSchemeState {
    /// True when this state was populated by querying a live TypeDB database.
    pub live_db_checked: bool,
    pub exists: bool,
    pub scheme_version: Option<String>,
    pub latest_imported_at: Option<String>,
    pub description: Option<String>,
    pub governing_body_id: Option<String>,
    pub governing_body_exists: bool,
    pub governing_body_source_uri: Option<String>,
    pub domains: BTreeSet<String>,
    pub concepts: BTreeMap<String, ExistingConceptState>,
    /// Canonical `(a, b)` intra-scheme `conceptRelatedTo` pairs.
    pub related_pairs: BTreeSet<(String, String)>,
    pub collections: BTreeMap<String, ExistingCollectionState>,
    pub outgoing_crosswalks: BTreeSet<ExistingCrosswalkState>,
    /// External crosswalk target `sourceUri` -> resolved `VocabularyConcept` in Knowledge.
    pub known_external_targets: BTreeMap<String, ResolvedExternalTarget>,
    /// Unschemed placeholders matching incoming concepts of this scheme.
    pub placeholder_adoptions: Vec<PendingPlaceholderAdoption>,
}

/// Version diff computed between existing Knowledge state and an incoming import (V10).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportDiff {
    pub is_reimport: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_version: Option<String>,
    pub added_keys: Vec<String>,
    pub definition_changed_keys: Vec<String>,
    pub deprecated_keys: Vec<String>,
    pub unchanged_keys: Vec<String>,
}

impl ImportDiff {
    pub fn added_count(&self) -> usize {
        self.added_keys.len()
    }
    pub fn changed_count(&self) -> usize {
        self.definition_changed_keys.len()
    }
    pub fn deprecated_count(&self) -> usize {
        self.deprecated_keys.len()
    }
}

/// One transaction-safe TypeQL write batch ready for TypeDB application or file output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TypeQlBatch {
    pub index: usize,
    pub label: String,
    pub statement_count: usize,
    pub query: String,
}

/// Complete report returned by `import_vocabulary`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportReport {
    pub status: String,
    pub scheme_key: String,
    pub name: String,
    pub scheme_version: String,
    pub source_uri: String,
    pub import_mode: ImportMode,
    pub default_language: String,
    pub domains: Vec<String>,
    pub imported_at: String,
    pub concept_count: usize,
    pub top_concept_count: usize,
    pub collection_count: usize,
    pub crosswalk_count: usize,
    pub unresolved_crosswalk_count: usize,
    pub adopted_crosswalk_count: usize,
    pub source_construct_counts: BTreeMap<String, usize>,
    pub batch_count: usize,
    pub applied: bool,
    pub dry_run: bool,
    pub diff: ImportDiff,
    pub validation: ValidationReport,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub output_files: Vec<PathBuf>,
}

/// Convert a string into a deterministic lowercase slug suitable for keys/IDs.
pub fn slugify(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_dash = true;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "vocabulary".to_string()
    } else {
        out
    }
}

/// Extract a clean local identifier from a URI/IRI (after `#`, or last `/` segment).
pub fn iri_local_name(iri: &str) -> String {
    let trimmed = iri.trim_end_matches(['/', '#']);
    if let Some((_, frag)) = trimmed.rsplit_once('#') {
        if !frag.is_empty() {
            return frag.to_string();
        }
    }
    if let Some((_, seg)) = trimmed.rsplit_once('/') {
        if !seg.is_empty() {
            return seg.to_string();
        }
    }
    if let Some((_, seg)) = trimmed.rsplit_once(':') {
        if !seg.is_empty() {
            return seg.to_string();
        }
    }
    trimmed.to_string()
}

/// Turn a CamelCase / snake_case / kebab-case identifier into a readable label fallback.
pub fn humanize_identifier(id: &str) -> String {
    let mut out = String::with_capacity(id.len() + 4);
    let chars: Vec<char> = id.chars().collect();
    for (idx, &ch) in chars.iter().enumerate() {
        if ch == '_' || ch == '-' {
            if !out.ends_with(' ') && !out.is_empty() {
                out.push(' ');
            }
            continue;
        }
        if idx > 0
            && ch.is_uppercase()
            && !out.ends_with(' ')
            && (chars[idx - 1].is_lowercase()
                || (chars[idx - 1].is_uppercase()
                    && chars.get(idx + 1).is_some_and(|next| next.is_lowercase())))
        {
            out.push(' ');
        }
        out.push(ch);
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        id.to_string()
    } else {
        trimmed.to_string()
    }
}
