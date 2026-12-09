//! Idempotent TypeQL batch generation, V10 version diffing, and live TypeDB
//! application + S27/S46 audit queries for SKOS vocabularies.

use std::collections::{BTreeMap, BTreeSet};

use futures::StreamExt;
use typedb_driver::answer::QueryAnswer;
use typedb_driver::{
    Addresses, Credentials, DriverOptions, DriverTlsConfig, TransactionType, TypeDBDriver,
};

use crate::apply::TypeDbTarget;
use crate::competency_questions::iso_now;
use crate::error::{Error, Result};

use super::ir::{
    CrosswalkStrengthKind, ExistingConceptState, ExistingSchemeState, FindingSeverity, ImportDiff,
    SourceConstructKind, TypeQlBatch, ValidationFinding, ValidationReport, VocabularySchemeIr,
};

/// Default maximum TypeQL statements per write transaction batch (safely below
/// TypeDB's 50-block / 1000-stage limits).
pub const DEFAULT_MAX_BATCH_BLOCKS: usize = 40;
/// Maximum character budget per batch.
pub const MAX_BATCH_CHARS: usize = 45_000;

/// Plan containing the V10 diff, effective import timestamp, and ordered
/// transaction-safe TypeQL batches.
#[derive(Debug, Clone)]
pub struct ImportPlan {
    pub imported_at: String,
    pub diff: ImportDiff,
    pub is_noop_reimport: bool,
    pub batches: Vec<TypeQlBatch>,
    /// Individual executable statements grouped per batch (for live TypeDB execution).
    pub batch_statements: Vec<(String, Vec<String>)>,
}

/// Escape a string for safe inclusion inside a TypeQL double-quoted string literal.
pub fn escape_typeql_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

fn tql_str(s: &str) -> String {
    format!("\"{}\"", escape_typeql_string(s))
}

/// Current UTC timestamp formatted for TypeDB `value datetime` (`YYYY-MM-DDTHH:MM:SS`).
pub fn typedb_datetime_now() -> String {
    let iso = iso_now();
    iso.strip_suffix('Z').unwrap_or(&iso).to_string()
}

/// Ensure `candidate` is strictly greater than `previous` (incrementing by 1 second
/// when needed) so consecutive re-imports within the same second still have
/// `$newerAt > $latestAt` for V10 queries.
pub fn ensure_strictly_after(candidate: &str, previous: Option<&str>) -> String {
    let Some(prev) = previous else {
        return candidate.to_string();
    };
    let prev_norm = prev.split('.').next().unwrap_or(prev).trim_end_matches('Z');
    let cand_norm = candidate
        .split('.')
        .next()
        .unwrap_or(candidate)
        .trim_end_matches('Z');
    if cand_norm > prev_norm {
        return cand_norm.to_string();
    }
    increment_datetime_one_second(prev_norm).unwrap_or_else(|| cand_norm.to_string())
}

fn increment_datetime_one_second(dt: &str) -> Option<String> {
    let (date, time) = dt.split_once('T')?;
    let mut dparts = date.split('-');
    let mut year: i64 = dparts.next()?.parse().ok()?;
    let mut month: u32 = dparts.next()?.parse().ok()?;
    let mut day: u32 = dparts.next()?.parse().ok()?;

    let mut tparts = time.split(':');
    let mut hour: u32 = tparts.next()?.parse().ok()?;
    let mut min: u32 = tparts.next()?.parse().ok()?;
    let mut sec: u32 = tparts.next()?.parse().ok()?;

    sec += 1;
    if sec >= 60 {
        sec = 0;
        min += 1;
        if min >= 60 {
            min = 0;
            hour += 1;
            if hour >= 24 {
                hour = 0;
                day += 1;
                let max_day = days_in_month(year, month);
                if day > max_day {
                    day = 1;
                    month += 1;
                    if month > 12 {
                        month = 1;
                        year += 1;
                    }
                }
            }
        }
    }
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}"
    ))
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Compute the V10 diff and generate transaction-safe, idempotent TypeQL write batches.
pub fn build_import_plan(
    scheme: &VocabularySchemeIr,
    existing: &ExistingSchemeState,
    imported_at_override: Option<&str>,
    max_batch_blocks: usize,
) -> ImportPlan {
    let max_blocks = max_batch_blocks.clamp(1, 50);

    // 1. Compute V10 diff against existing scheme state
    let mut diff = ImportDiff {
        is_reimport: existing.exists,
        previous_version: existing.scheme_version.clone(),
        ..ImportDiff::default()
    };

    for (key, concept) in &scheme.concepts {
        match existing.concepts.get(key) {
            None => {
                diff.added_keys.push(key.clone());
            }
            Some(prev) => {
                let def_changed = concept.definition.is_some()
                    && prev.definition.is_some()
                    && prev.definition != concept.definition;
                let newly_deprecated_in_source = concept.deprecated && !prev.deprecated;
                if newly_deprecated_in_source {
                    diff.deprecated_keys.push(key.clone());
                } else if def_changed {
                    diff.definition_changed_keys.push(key.clone());
                } else {
                    diff.unchanged_keys.push(key.clone());
                }
            }
        }
    }

    // Removed URIs: present in existing Knowledge scheme, absent from new import -> deprecate!
    for (key, prev) in &existing.concepts {
        if !scheme.concepts.contains_key(key) && !prev.deprecated {
            diff.deprecated_keys.push(key.clone());
        }
    }

    diff.added_keys.sort();
    diff.definition_changed_keys.sort();
    diff.deprecated_keys.sort();
    diff.unchanged_keys.sort();

    let same_version = existing.exists
        && existing.scheme_version.as_deref() == Some(scheme.scheme_version.as_str());
    let is_noop_reimport = same_version
        && diff.added_keys.is_empty()
        && diff.definition_changed_keys.is_empty()
        && diff.deprecated_keys.is_empty();

    let imported_at = if is_noop_reimport {
        existing
            .latest_imported_at
            .clone()
            .unwrap_or_else(|| {
                imported_at_override
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(typedb_datetime_now)
            })
    } else {
        let base_ts = imported_at_override
            .map(ToOwned::to_owned)
            .unwrap_or_else(typedb_datetime_now);
        ensure_strictly_after(&base_ts, existing.latest_imported_at.as_deref())
    };

    let mut batcher = BatchCollector::new(max_blocks, MAX_BATCH_CHARS);

    // ── Phase 1: Fixed-list categories (idempotent put) ─────────────────────
    batcher.begin_section("categories");
    let used_constructs: BTreeSet<SourceConstructKind> = scheme
        .concepts
        .values()
        .map(|c| c.source_construct)
        .collect();
    for kind in used_constructs {
        batcher.push(format!(
            "put $sc isa SourceConstruct, has name {};",
            tql_str(kind.as_str())
        ));
    }
    let used_strengths: BTreeSet<CrosswalkStrengthKind> =
        scheme.crosswalks.iter().map(|x| x.strength).collect();
    for strength in used_strengths {
        batcher.push(format!(
            "put $cs isa CrosswalkStrength, has name {};",
            tql_str(strength.as_str())
        ));
    }
    for domain in &scheme.domains {
        batcher.push(format!(
            "put $vd isa VocabularyDomain, has name {};",
            tql_str(domain)
        ));
    }
    batcher.flush();

    // ── Phase 2: GoverningBody + ConceptScheme + domains ────────────────────
    batcher.begin_section("scheme");
    if let Some(ref gb) = scheme.governing_body {
        // Put GoverningBody by key + required name; update optional sourceUri
        batcher.push(format!(
            "put $gb isa GoverningBody, has organizationId {}, has name {};",
            tql_str(&gb.organization_id),
            tql_str(&gb.name)
        ));
        if let Some(ref uri) = gb.source_uri {
            batcher.push(format!(
                "match $gb isa GoverningBody, has organizationId {};\nupdate $gb has sourceUri {};",
                tql_str(&gb.organization_id),
                tql_str(uri)
            ));
        }
    }

    if existing.exists {
        let mut updates = vec![
            format!("has name {}", tql_str(&scheme.name)),
            format!("has schemeVersion {}", tql_str(&scheme.scheme_version)),
            format!("has sourceUri {}", tql_str(&scheme.source_uri)),
            format!("has importedAt {imported_at}"),
            format!("has defaultLanguage {}", tql_str(&scheme.default_language)),
            format!("has importMode {}", tql_str(scheme.import_mode.as_str())),
        ];
        if let Some(ref desc) = scheme.description {
            updates.push(format!("has description {}", tql_str(desc)));
        }
        batcher.push(format!(
            "match $s isa ConceptScheme, has schemeKey {};\nupdate $s {};",
            tql_str(&scheme.scheme_key),
            updates.join(", ")
        ));
    } else {
        batcher.push(format!(
            "put $s isa ConceptScheme, has schemeKey {}, has name {}, has schemeVersion {}, has sourceUri {}, has importedAt {imported_at};",
            tql_str(&scheme.scheme_key),
            tql_str(&scheme.name),
            tql_str(&scheme.scheme_version),
            tql_str(&scheme.source_uri),
        ));
        let mut opt_updates = vec![
            format!("has defaultLanguage {}", tql_str(&scheme.default_language)),
            format!("has importMode {}", tql_str(scheme.import_mode.as_str())),
        ];
        if let Some(ref desc) = scheme.description {
            opt_updates.push(format!("has description {}", tql_str(desc)));
        }
        batcher.push(format!(
            "match $s isa ConceptScheme, has schemeKey {};\nupdate $s {};",
            tql_str(&scheme.scheme_key),
            opt_updates.join(", ")
        ));
    }

    if let Some(ref gb) = scheme.governing_body {
        batcher.push(format!(
            "match $s isa ConceptScheme, has schemeKey {}; $g isa GoverningBody, has organizationId {};\nput isGovernedBy (governedThing: $s, governingAuthority: $g);",
            tql_str(&scheme.scheme_key),
            tql_str(&gb.organization_id)
        ));
    }
    for domain in &scheme.domains {
        batcher.push(format!(
            "match $s isa ConceptScheme, has schemeKey {}; $d isa VocabularyDomain, has name {};\nput schemeDomain (categorizedScheme: $s, vocabularyDomain: $d);",
            tql_str(&scheme.scheme_key),
            tql_str(domain)
        ));
    }
    batcher.flush();

    // ── Phase 3: Concepts (entities, single-valued updates, notes/labels, scheme links) ──
    batcher.begin_section("concepts");
    for (key, concept) in &scheme.concepts {
        let prev = existing.concepts.get(key);
        let def_changed = prev
            .map(|p| {
                concept.definition.is_some()
                    && p.definition.is_some()
                    && p.definition != concept.definition
            })
            .unwrap_or(false);

        let effective_version = match prev {
            None => scheme.scheme_version.as_str(),
            Some(_) if def_changed => scheme.scheme_version.as_str(),
            Some(p) => p
                .concept_version
                .as_deref()
                .unwrap_or(scheme.scheme_version.as_str()),
        };

        let mut concept_stmts = Vec::new();
        match prev {
            None => {
                concept_stmts.push(format!(
                    "put $c isa VocabularyConcept, has conceptKey {}, has sourceUri {};",
                    tql_str(key),
                    tql_str(&concept.source_uri)
                ));
            }
            Some(p) => {
                if p.source_uri != concept.source_uri {
                    concept_stmts.push(format!(
                        "match $c isa VocabularyConcept, has conceptKey {};\nupdate $c has sourceUri {};",
                        tql_str(key),
                        tql_str(&concept.source_uri)
                    ));
                }
            }
        }

        // Single-valued @card(0..1) attributes
        let mut single_updates = Vec::new();
        if let Some(ref pref) = concept.pref_label {
            single_updates.push(format!("has prefLabel {}", tql_str(pref)));
        }
        if let Some(ref def) = concept.definition {
            single_updates.push(format!("has definition {}", tql_str(def)));
        }
        single_updates.push(format!("has conceptVersion {}", tql_str(effective_version)));
        if concept.deprecated {
            single_updates.push("has deprecated true".to_string());
        } else if prev.is_some_and(|p| p.deprecated) || def_changed {
            single_updates.push("has deprecated false".to_string());
        }
        single_updates.push(format!("has lastImportedAt {imported_at}"));

        concept_stmts.push(format!(
            "match $c isa VocabularyConcept, has conceptKey {};\nupdate $c {};",
            tql_str(key),
            single_updates.join(", ")
        ));

        // Append previous definition to historyNote when definition changed (V10)
        if def_changed {
            if let Some(prev_state) = prev {
                if let Some(ref old_def) = prev_state.definition {
                    let prev_ver = prev_state
                        .concept_version
                        .as_deref()
                        .or(existing.scheme_version.as_deref())
                        .unwrap_or("previous");
                    let hist = format!("{prev_ver} definition: {old_def}");
                    concept_stmts.push(format!(
                        "match $c isa VocabularyConcept, has conceptKey {};\nput $c has historyNote {};",
                        tql_str(key),
                        tql_str(&hist)
                    ));
                }
            }
        }

        // Multi-valued labels & notes (each put is idempotent)
        for val in &concept.alt_labels {
            concept_stmts.push(format!(
                "match $c isa VocabularyConcept, has conceptKey {};\nput $c has altLabel {};",
                tql_str(key),
                tql_str(val)
            ));
        }
        for val in &concept.hidden_labels {
            concept_stmts.push(format!(
                "match $c isa VocabularyConcept, has conceptKey {};\nput $c has hiddenLabel {};",
                tql_str(key),
                tql_str(val)
            ));
        }
        for val in &concept.notations {
            concept_stmts.push(format!(
                "match $c isa VocabularyConcept, has conceptKey {};\nput $c has notation {};",
                tql_str(key),
                tql_str(val)
            ));
        }
        for val in &concept.scope_notes {
            concept_stmts.push(format!(
                "match $c isa VocabularyConcept, has conceptKey {};\nput $c has scopeNote {};",
                tql_str(key),
                tql_str(val)
            ));
        }
        for val in &concept.examples {
            concept_stmts.push(format!(
                "match $c isa VocabularyConcept, has conceptKey {};\nput $c has example {};",
                tql_str(key),
                tql_str(val)
            ));
        }
        for val in &concept.vocabulary_notes {
            concept_stmts.push(format!(
                "match $c isa VocabularyConcept, has conceptKey {};\nput $c has vocabularyNote {};",
                tql_str(key),
                tql_str(val)
            ));
        }
        for val in &concept.editorial_notes {
            concept_stmts.push(format!(
                "match $c isa VocabularyConcept, has conceptKey {};\nput $c has editorialNote {};",
                tql_str(key),
                tql_str(val)
            ));
        }
        for val in &concept.history_notes {
            concept_stmts.push(format!(
                "match $c isa VocabularyConcept, has conceptKey {};\nput $c has historyNote {};",
                tql_str(key),
                tql_str(val)
            ));
        }
        for val in &concept.change_notes {
            concept_stmts.push(format!(
                "match $c isa VocabularyConcept, has conceptKey {};\nput $c has changeNote {};",
                tql_str(key),
                tql_str(val)
            ));
        }

        // Scheme membership & topConceptOf
        concept_stmts.push(format!(
            "match $c isa VocabularyConcept, has conceptKey {}; $s isa ConceptScheme, has schemeKey {};\nput conceptInScheme (concept: $c, scheme: $s);",
            tql_str(key),
            tql_str(&scheme.scheme_key)
        ));
        if concept.is_top_concept {
            concept_stmts.push(format!(
                "match $c isa VocabularyConcept, has conceptKey {}; $s isa ConceptScheme, has schemeKey {};\nput topConceptOf (topConcept: $c, topConceptScheme: $s);",
                tql_str(key),
                tql_str(&scheme.scheme_key)
            ));
        }

        // SourceConstruct (@card(0..1) on classifiedConcept: delete prior only if changed)
        let target_sc = concept.source_construct.as_str();
        if prev
            .and_then(|p| p.source_construct.as_deref())
            .is_some_and(|old_sc| old_sc != target_sc)
        {
            concept_stmts.push(format!(
                "match $c isa VocabularyConcept, has conceptKey {}; $rel isa conceptSourceConstruct, links (classifiedConcept: $c);\ndelete $rel;",
                tql_str(key)
            ));
        }
        concept_stmts.push(format!(
            "match $c isa VocabularyConcept, has conceptKey {}; $sc isa SourceConstruct, has name {};\nput conceptSourceConstruct (classifiedConcept: $c, constructKind: $sc);",
            tql_str(key),
            tql_str(target_sc)
        ));

        batcher.push_group(concept_stmts);
    }

    // Deprecate concepts removed since previous version (never hard-deleted!)
    for (key, prev) in &existing.concepts {
        if !scheme.concepts.contains_key(key) && !prev.deprecated {
            batcher.push(format!(
                "match $c isa VocabularyConcept, has conceptKey {};\nupdate $c has deprecated true, has lastImportedAt {imported_at};",
                tql_str(key)
            ));
        }
    }
    batcher.flush();

    // ── Phase 4: Hierarchy (hasDirectBroader) & Symmetric Related ───────────
    batcher.begin_section("relations");
    let mut emitted_related: BTreeSet<(String, String)> = BTreeSet::new();
    for (key, concept) in &scheme.concepts {
        for parent_key in &concept.broader_keys {
            batcher.push(format!(
                "match $n isa VocabularyConcept, has conceptKey {}; $b isa VocabularyConcept, has conceptKey {};\nput hasDirectBroader (narrowerThing: $n, directBroaderThing: $b);",
                tql_str(key),
                tql_str(parent_key)
            ));
        }
        for rel_key in &concept.related_keys {
            let pair = if key <= rel_key {
                (key.clone(), rel_key.clone())
            } else {
                (rel_key.clone(), key.clone())
            };
            if emitted_related.insert(pair.clone()) {
                batcher.push(format!(
                    "match $a isa VocabularyConcept, has conceptKey {}; $b isa VocabularyConcept, has conceptKey {};\nput conceptRelatedTo (relatedConcept: $a, relatedConcept: $b);",
                    tql_str(&pair.0),
                    tql_str(&pair.1)
                ));
            }
        }
    }
    batcher.flush();

    // ── Phase 5: Collections & nested sub-collections ───────────────────────
    if !scheme.collections.is_empty() {
        batcher.begin_section("collections");
        for (col_key, col) in &scheme.collections {
            let mut stmts = vec![format!(
                "put $col isa VocabularyCollection, has collectionKey {}, has name {};",
                tql_str(col_key),
                tql_str(&col.name)
            )];
            let mut opt_updates = Vec::new();
            if let Some(ref desc) = col.description {
                opt_updates.push(format!("has description {}", tql_str(desc)));
            }
            if let Some(ref uri) = col.source_uri {
                opt_updates.push(format!("has sourceUri {}", tql_str(uri)));
            }
            if !opt_updates.is_empty() {
                stmts.push(format!(
                    "match $col isa VocabularyCollection, has collectionKey {};\nupdate $col {};",
                    tql_str(col_key),
                    opt_updates.join(", ")
                ));
            }
            stmts.push(format!(
                "match $col isa VocabularyCollection, has collectionKey {}; $s isa ConceptScheme, has schemeKey {};\nput collectionInScheme (schemeCollection: $col, owningScheme: $s);",
                tql_str(col_key),
                tql_str(&scheme.scheme_key)
            ));
            batcher.push_group(stmts);
        }
        for (col_key, col) in &scheme.collections {
            for member_key in &col.member_concept_keys {
                batcher.push(format!(
                    "match $c isa VocabularyConcept, has conceptKey {}; $col isa VocabularyCollection, has collectionKey {};\nput conceptInCollection (collectedConcept: $c, memberCollection: $col);",
                    tql_str(member_key),
                    tql_str(col_key)
                ));
            }
            for sub_key in &col.sub_collection_keys {
                batcher.push(format!(
                    "match $sub isa VocabularyCollection, has collectionKey {}; $par isa VocabularyCollection, has collectionKey {};\nput collectionInCollection (subCollection: $sub, parentCollection: $par);",
                    tql_str(sub_key),
                    tql_str(col_key)
                ));
            }
        }
        batcher.flush();
    }

    // ── Phase 6: Crosswalks (preserve cross-scheme links by target sourceUri) ─
    if !scheme.crosswalks.is_empty() {
        batcher.begin_section("crosswalks");
        for xw in &scheme.crosswalks {
            let target_match = match &xw.target_concept_key {
                Some(tkey) => format!("$dst isa VocabularyConcept, has conceptKey {};", tql_str(tkey)),
                None => format!("$dst isa VocabularyConcept, has sourceUri {};", tql_str(&xw.target_uri)),
            };
            let mut stmt = format!(
                "match $src isa VocabularyConcept, has conceptKey {}; {target_match} $str isa CrosswalkStrength, has name {};\nput $xw isa conceptCrosswalk, links (sourceConcept: $src, targetConcept: $dst, strength: $str);",
                tql_str(&xw.source_concept_key),
                tql_str(xw.strength.as_str())
            );
            if let Some(ref rationale) = xw.rationale {
                stmt.push_str(&format!(
                    "\nupdate $xw has crosswalkRationale {};",
                    tql_str(rationale)
                ));
            }
            batcher.push(stmt);
        }
        batcher.flush();
    }

    // ── Phase 7: VocabularyImportEvent (V10 audit record) ───────────────────
    if !is_noop_reimport {
        batcher.begin_section("import-event");
        let event_id = if same_version {
            format!(
                "import-{}-{}-{}",
                scheme.scheme_key,
                scheme.scheme_version,
                imported_at.replace(':', "")
            )
        } else {
            format!("import-{}-{}", scheme.scheme_key, scheme.scheme_version)
        };
        let added = diff.added_count();
        let changed = diff.changed_count();
        let deprecated = diff.deprecated_count();
        batcher.push_group(vec![
            format!(
                "put $evt isa VocabularyImportEvent, has importEventId {}, has schemeVersion {}, has importedAt {imported_at};",
                tql_str(&event_id),
                tql_str(&scheme.scheme_version)
            ),
            format!(
                "match $evt isa VocabularyImportEvent, has importEventId {};\nupdate $evt has addedCount {added}, has changedCount {changed}, has deprecatedCount {deprecated};",
                tql_str(&event_id)
            ),
            format!(
                "match $evt isa VocabularyImportEvent, has importEventId {}; $s isa ConceptScheme, has schemeKey {};\nput schemeImport (importEvent: $evt, importedScheme: $s);",
                tql_str(&event_id),
                tql_str(&scheme.scheme_key)
            ),
        ]);
        batcher.flush();
    }

    let batch_statements = batcher.finish();
    let batches = batch_statements
        .iter()
        .enumerate()
        .map(|(idx, (label, stmts))| TypeQlBatch {
            index: idx + 1,
            label: label.clone(),
            statement_count: stmts.len(),
            query: stmts.join("\n\n") + "\n",
        })
        .collect();

    ImportPlan {
        imported_at,
        diff,
        is_noop_reimport,
        batches,
        batch_statements,
    }
}

struct BatchCollector {
    max_blocks: usize,
    max_chars: usize,
    section: String,
    current: Vec<String>,
    current_chars: usize,
    finished: Vec<(String, Vec<String>)>,
}

impl BatchCollector {
    fn new(max_blocks: usize, max_chars: usize) -> Self {
        Self {
            max_blocks,
            max_chars,
            section: "batch".to_string(),
            current: Vec::new(),
            current_chars: 0,
            finished: Vec::new(),
        }
    }

    fn begin_section(&mut self, name: &str) {
        self.flush();
        self.section = name.to_string();
    }

    fn push(&mut self, stmt: String) {
        let len = stmt.len() + 2;
        if !self.current.is_empty()
            && (self.current.len() >= self.max_blocks || self.current_chars + len > self.max_chars)
        {
            self.flush();
        }
        self.current_chars += len;
        self.current.push(stmt);
    }

    fn push_group(&mut self, stmts: Vec<String>) {
        if stmts.is_empty() {
            return;
        }
        let group_chars: usize = stmts.iter().map(|s| s.len() + 2).sum();
        if !self.current.is_empty()
            && (self.current.len() + stmts.len() > self.max_blocks
                || self.current_chars + group_chars > self.max_chars)
        {
            self.flush();
        }
        if stmts.len() > self.max_blocks || group_chars > self.max_chars {
            // Very large single concept (many labels/notes): keep entity creation + first update together,
            // then chunk the remaining independent label/note puts cleanly.
            for stmt in stmts {
                self.push(stmt);
            }
            return;
        }
        self.current_chars += group_chars;
        self.current.extend(stmts);
    }

    fn flush(&mut self) {
        if !self.current.is_empty() {
            let stmts = std::mem::take(&mut self.current);
            self.current_chars = 0;
            self.finished.push((self.section.clone(), stmts));
        }
    }

    fn finish(mut self) -> Vec<(String, Vec<String>)> {
        self.flush();
        self.finished
    }
}

// ── Live TypeDB query, apply & audit helpers ────────────────────────────────

async fn connect(target: &TypeDbTarget) -> Result<TypeDBDriver> {
    let addresses = Addresses::try_from_address_str(&target.address)
        .map_err(|e| Error::TypeDb(e.to_string()))?;
    let credentials = Credentials::new(&target.username, &target.password);
    let tls = if target.tls_enabled {
        DriverTlsConfig::enabled_with_native_root_ca()
    } else {
        DriverTlsConfig::disabled()
    };
    TypeDBDriver::new(addresses, credentials, DriverOptions::new(tls))
        .await
        .map_err(|e| Error::TypeDb(e.to_string()))
}

/// Inspect Knowledge for an existing `ConceptScheme` and its concepts so re-import
/// can compute the V10 diff (`added`, `definition-changed`, `deprecated`).
pub async fn fetch_existing_scheme_state(
    target: &TypeDbTarget,
    database: &str,
    scheme_key: &str,
) -> Result<ExistingSchemeState> {
    let driver = connect(target).await?;
    let mut state = ExistingSchemeState::default();

    // 1. Check ConceptScheme metadata
    {
        let tx = driver
            .transaction(database, TransactionType::Read)
            .await
            .map_err(|e| Error::TypeDb(e.to_string()))?;
        let q = format!(
            "match $s isa ConceptScheme, has schemeKey {}, has schemeVersion $ver, has importedAt $ts;\nselect $ver, $ts;",
            tql_str(scheme_key)
        );
        let answer = tx.query(q).await.map_err(|e| Error::TypeDb(e.to_string()))?;
        if let QueryAnswer::ConceptRowStream(_, mut stream) = answer {
            while let Some(row) = stream.next().await {
                let row = row.map_err(|e| Error::TypeDb(e.to_string()))?;
                state.exists = true;
                if let Some(ver) = row
                    .get("ver")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                {
                    state.scheme_version = Some(ver.to_string());
                }
                if let Some(ts) = row
                    .get("ts")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_datetime())
                {
                    state.latest_imported_at = Some(ts.format("%Y-%m-%dT%H:%M:%S").to_string());
                }
            }
        }
    }

    if !state.exists {
        return Ok(state);
    }

    // 2. Check latest VocabularyImportEvent timestamp (if any is newer than ConceptScheme.importedAt)
    {
        let tx = driver
            .transaction(database, TransactionType::Read)
            .await
            .map_err(|e| Error::TypeDb(e.to_string()))?;
        let q = format!(
            "match $s isa ConceptScheme, has schemeKey {}; schemeImport (importEvent: $evt, importedScheme: $s); $evt has importedAt $ts;\nselect $ts;",
            tql_str(scheme_key)
        );
        let answer = tx.query(q).await.map_err(|e| Error::TypeDb(e.to_string()))?;
        if let QueryAnswer::ConceptRowStream(_, mut stream) = answer {
            while let Some(row) = stream.next().await {
                let row = row.map_err(|e| Error::TypeDb(e.to_string()))?;
                if let Some(ts) = row
                    .get("ts")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_datetime())
                {
                    let formatted = ts.format("%Y-%m-%dT%H:%M:%S").to_string();
                    if state
                        .latest_imported_at
                        .as_deref()
                        .is_none_or(|cur| formatted.as_str() > cur)
                    {
                        state.latest_imported_at = Some(formatted);
                    }
                }
            }
        }
    }

    // 3. Read all concepts currently in this scheme
    {
        let tx = driver
            .transaction(database, TransactionType::Read)
            .await
            .map_err(|e| Error::TypeDb(e.to_string()))?;
        let q = format!(
            "match $s isa ConceptScheme, has schemeKey {};\nconceptInScheme (concept: $c, scheme: $s);\n$c has conceptKey $key, has sourceUri $uri;\ntry {{ $c has definition $def; }};\ntry {{ $c has conceptVersion $cv; }};\ntry {{ $c has deprecated $dep; }};\ntry {{ conceptSourceConstruct (classifiedConcept: $c, constructKind: $sc); $sc has name $scName; }};\nselect $key, $uri, $def, $cv, $dep, $scName;",
            tql_str(scheme_key)
        );
        let answer = tx.query(q).await.map_err(|e| Error::TypeDb(e.to_string()))?;
        if let QueryAnswer::ConceptRowStream(_, mut stream) = answer {
            while let Some(row) = stream.next().await {
                let row = row.map_err(|e| Error::TypeDb(e.to_string()))?;
                let Some(key) = row
                    .get("key")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .map(ToOwned::to_owned)
                else {
                    continue;
                };
                let uri = row
                    .get("uri")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .unwrap_or_default()
                    .to_string();
                let def = row
                    .get("def")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .map(ToOwned::to_owned);
                let cv = row
                    .get("cv")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .map(ToOwned::to_owned);
                let dep = row
                    .get("dep")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_boolean())
                    .unwrap_or(false);
                let sc = row
                    .get("scName")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .map(ToOwned::to_owned);

                state.concepts.insert(
                    key.clone(),
                    ExistingConceptState {
                        concept_key: key,
                        source_uri: uri,
                        definition: def,
                        concept_version: cv,
                        deprecated: dep,
                        source_construct: sc,
                    },
                );
            }
        }
    }

    Ok(state)
}

/// Apply all planned write batches to a live TypeDB database (one Write transaction per batch).
pub async fn apply_import_plan(
    target: &TypeDbTarget,
    database: &str,
    plan: &ImportPlan,
) -> Result<()> {
    let driver = connect(target).await?;
    for (idx, (label, stmts)) in plan.batch_statements.iter().enumerate() {
        let tx = driver
            .transaction(database, TransactionType::Write)
            .await
            .map_err(|e| Error::TypeDb(format!("batch {} ({label}) open tx: {e}", idx + 1)))?;
        for stmt in stmts {
            tx.query(stmt.as_str()).await.map_err(|e| {
                Error::TypeDb(format!(
                    "batch {} ({label}) failed on query:\n{stmt}\nerror: {e}",
                    idx + 1
                ))
            })?;
        }
        tx.commit()
            .await
            .map_err(|e| Error::TypeDb(format!("batch {} ({label}) commit: {e}", idx + 1)))?;
    }
    Ok(())
}

/// Run live TypeDB S27 and S46 integrity audit queries on `scheme_key`, appending
/// any newly discovered cross-scheme or stored graph conflicts to `report`.
pub async fn audit_live_integrity(
    target: &TypeDbTarget,
    database: &str,
    scheme_key: &str,
    report: &mut ValidationReport,
) -> Result<()> {
    let driver = connect(target).await?;
    let mut existing_s27: BTreeSet<(String, String)> = report
        .findings
        .iter()
        .filter(|f| f.code == "S27")
        .filter_map(|f| Some(canonical_pair(f.concept_key.as_deref()?, f.related_concept_key.as_deref()?)))
        .collect();
    let mut existing_s46: BTreeSet<(String, String, String)> = report
        .findings
        .iter()
        .filter(|f| f.code == "S46")
        .filter_map(|f| {
            let (a, b) = canonical_pair(f.concept_key.as_deref()?, f.related_concept_key.as_deref()?);
            Some((a, b, f.message.clone()))
        })
        .collect();

    // S27 live audit: related vs broader_transitive
    {
        let tx = driver
            .transaction(database, TransactionType::Read)
            .await
            .map_err(|e| Error::TypeDb(e.to_string()))?;
        let q = format!(
            "match\n  $s isa ConceptScheme, has schemeKey {};\n  conceptInScheme (concept: $a, scheme: $s);\n  conceptRelatedTo (relatedConcept: $a, relatedConcept: $b);\n  not {{ $a is $b; }};\n  let $anc in broader_transitive($a);\n  $anc is $b;\n  $a has conceptKey $aKey;\n  $b has conceptKey $bKey;\nselect $aKey, $bKey;",
            tql_str(scheme_key)
        );
        let answer = tx.query(q).await.map_err(|e| Error::TypeDb(e.to_string()))?;
        if let QueryAnswer::ConceptRowStream(_, mut stream) = answer {
            while let Some(row) = stream.next().await {
                let row = row.map_err(|e| Error::TypeDb(e.to_string()))?;
                let a = row
                    .get("aKey")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .map(ToOwned::to_owned);
                let b = row
                    .get("bKey")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .map(ToOwned::to_owned);
                if let (Some(a), Some(b)) = (a, b) {
                    let pair = canonical_pair(&a, &b);
                    if existing_s27.insert(pair.clone()) {
                        report.s27_conflict_count += 1;
                        report.findings.push(ValidationFinding {
                            code: "S27".to_string(),
                            severity: FindingSeverity::Warning,
                            message: format!(
                                "SKOS S27 conflict (live DB): '{}' and '{}' are linked by both conceptRelatedTo and broader_transitive",
                                pair.0, pair.1
                            ),
                            concept_key: Some(pair.0),
                            related_concept_key: Some(pair.1),
                        });
                    }
                }
            }
        }
    }

    // S46 live audit: exactMatch vs broadMatch / narrowMatch / relatedMatch via concept_matches($a)
    {
        let tx = driver
            .transaction(database, TransactionType::Read)
            .await
            .map_err(|e| Error::TypeDb(e.to_string()))?;
        let q = format!(
            "match\n  $s isa ConceptScheme, has schemeKey {};\n  conceptInScheme (concept: $a, scheme: $s);\n  let $b, $str1 in concept_matches($a);\n  $str1 has name \"exactMatch\";\n  let $b2, $str2 in concept_matches($a);\n  $b2 is $b;\n  $str2 has name $conflict;\n  {{ $conflict == \"broadMatch\"; }} or {{ $conflict == \"narrowMatch\"; }} or {{ $conflict == \"relatedMatch\"; }};\n  $a has conceptKey $aKey;\n  $b has conceptKey $bKey;\nselect $aKey, $bKey, $conflict;",
            tql_str(scheme_key)
        );
        let answer = tx.query(q).await.map_err(|e| Error::TypeDb(e.to_string()))?;
        if let QueryAnswer::ConceptRowStream(_, mut stream) = answer {
            while let Some(row) = stream.next().await {
                let row = row.map_err(|e| Error::TypeDb(e.to_string()))?;
                let a = row
                    .get("aKey")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .map(ToOwned::to_owned);
                let b = row
                    .get("bKey")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .map(ToOwned::to_owned);
                let conflict = row
                    .get("conflict")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .map(ToOwned::to_owned);
                if let (Some(a), Some(b), Some(conflict)) = (a, b, conflict) {
                    let (p0, p1) = canonical_pair(&a, &b);
                    let already_in_ir = report.findings.iter().any(|f| {
                        f.code == "S46"
                            && f.concept_key.as_deref().is_some()
                            && f.related_concept_key.as_deref().is_some()
                            && canonical_pair(
                                f.concept_key.as_deref().unwrap(),
                                f.related_concept_key.as_deref().unwrap(),
                            ) == (p0.clone(), p1.clone())
                    });
                    if !already_in_ir {
                        let key = (p0.clone(), p1.clone(), conflict.clone());
                        if existing_s46.insert(key) {
                            report.s46_conflict_count += 1;
                            report.findings.push(ValidationFinding {
                                code: "S46".to_string(),
                                severity: FindingSeverity::Warning,
                                message: format!(
                                    "SKOS S46 conflict (live DB): '{}' and '{}' have both exactMatch and {conflict}",
                                    p0, p1
                                ),
                                concept_key: Some(p0),
                                related_concept_key: Some(p1),
                            });
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

/// Count concepts per `SourceConstruct` kind for reporting.
pub fn source_construct_counts(scheme: &VocabularySchemeIr) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for concept in scheme.concepts.values() {
        *counts
            .entry(concept.source_construct.as_str().to_string())
            .or_insert(0) += 1;
    }
    counts
}

fn canonical_pair(a: &str, b: &str) -> (String, String) {
    if a <= b {
        (a.to_string(), b.to_string())
    } else {
        (b.to_string(), a.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ensure_strictly_after_increments_same_second() {
        assert_eq!(
            ensure_strictly_after("2026-12-08T12:00:00", Some("2026-12-08T12:00:00")),
            "2026-12-08T12:00:01"
        );
        assert_eq!(
            ensure_strictly_after("2026-12-08T12:00:59", Some("2026-12-08T12:00:59")),
            "2026-12-08T12:01:00"
        );
        assert_eq!(
            ensure_strictly_after("2026-12-08T12:05:00", Some("2026-12-08T12:00:00")),
            "2026-12-08T12:05:00"
        );
    }

    #[test]
    fn escapes_typeql_strings() {
        assert_eq!(
            escape_typeql_string("line1\n\"quoted\"\\path"),
            "line1\\n\\\"quoted\\\"\\\\path"
        );
    }
}
