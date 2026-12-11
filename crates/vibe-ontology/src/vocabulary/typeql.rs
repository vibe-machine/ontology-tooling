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
    CrosswalkIr, CrosswalkStrengthKind, ExistingCollectionState, ExistingConceptState,
    ExistingCrosswalkState, ExistingSchemeState, FindingSeverity, ImportDiff,
    PendingPlaceholderAdoption, ResolvedExternalTarget, SourceConstructKind, TypeQlBatch,
    ValidationFinding, ValidationReport, VocabularySchemeIr,
};

/// Default maximum TypeQL statements per write transaction batch (safely below
/// TypeDB's 50-block / 1000-stage limits).
pub const DEFAULT_MAX_BATCH_BLOCKS: usize = 40;
/// Maximum character budget per batch.
pub const MAX_BATCH_CHARS: usize = 45_000;
/// Prefix used for unschemed placeholder `VocabularyConcept`s that preserve
/// deferred cross-scheme crosswalks until the target vocabulary is imported.
pub const UNRESOLVED_CONCEPT_PREFIX: &str = "_unresolved:";

/// Deterministic `conceptKey` for an unschemed placeholder concept standing in
/// for a not-yet-imported external `sourceUri`.
pub fn unresolved_placeholder_key(target_uri: &str) -> String {
    format!("{UNRESOLVED_CONCEPT_PREFIX}{target_uri}")
}

/// Returns true if a `historyNote` matches the importer's archived-definition
/// format (`"<version> definition: <old definition>"`), which must be preserved
/// across re-imports for V10 history even when not present in the source file.
pub fn is_archived_definition_history_note(note: &str) -> bool {
    let Some((ver, _)) = note.split_once(" definition: ") else {
        return false;
    };
    !ver.is_empty()
        && !ver.chars().any(char::is_whitespace)
        && (ver == "previous"
            || ver
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit() || c == 'v'))
}

/// Plan containing the V10 diff, effective import timestamp, crosswalk resolution
/// counts/warnings, and ordered transaction-safe TypeQL batches.
#[derive(Debug, Clone)]
pub struct ImportPlan {
    pub imported_at: String,
    pub diff: ImportDiff,
    pub is_noop_reimport: bool,
    pub resolved_crosswalk_count: usize,
    pub unresolved_crosswalk_count: usize,
    pub adopted_crosswalk_count: usize,
    pub plan_findings: Vec<ValidationFinding>,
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
                let def_changed =
                    prev.definition.is_some() && prev.definition != concept.definition;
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
    let mut used_strengths: BTreeSet<CrosswalkStrengthKind> =
        scheme.crosswalks.iter().map(|x| x.strength).collect();
    for adoption in &existing.placeholder_adoptions {
        for inc in &adoption.incoming_crosswalks {
            used_strengths.insert(inc.strength);
        }
    }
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
        if existing.governing_body_exists {
            batcher.push(format!(
                "match $gb isa GoverningBody, has organizationId {};\nupdate $gb has name {};",
                tql_str(&gb.organization_id),
                tql_str(&gb.name)
            ));
        } else {
            batcher.push(format!(
                "put $gb isa GoverningBody, has organizationId {}, has name {};",
                tql_str(&gb.organization_id),
                tql_str(&gb.name)
            ));
        }
        if let Some(ref uri) = gb.source_uri {
            batcher.push(format!(
                "match $gb isa GoverningBody, has organizationId {};\nupdate $gb has sourceUri {};",
                tql_str(&gb.organization_id),
                tql_str(uri)
            ));
        } else if existing.governing_body_source_uri.is_some() || !existing.live_db_checked {
            batcher.push(format!(
                "match $gb isa GoverningBody, has organizationId {}, has sourceUri $old;\ndelete has $old of $gb;",
                tql_str(&gb.organization_id)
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
        if scheme.description.is_none() && existing.description.is_some() {
            batcher.push(format!(
                "match $s isa ConceptScheme, has schemeKey {}, has description $old;\ndelete has $old of $s;",
                tql_str(&scheme.scheme_key)
            ));
        }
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
        if scheme.description.is_none() && !existing.live_db_checked {
            batcher.push(format!(
                "match $s isa ConceptScheme, has schemeKey {}, has description $old;\ndelete has $old of $s;",
                tql_str(&scheme.scheme_key)
            ));
        }
    }

    if existing.exists {
        let new_gb_id = scheme
            .governing_body
            .as_ref()
            .map(|gb| gb.organization_id.as_str());
        if let Some(ref old_gb_id) = existing.governing_body_id {
            if new_gb_id != Some(old_gb_id.as_str()) {
                batcher.push(format!(
                    "match $s isa ConceptScheme, has schemeKey {}; $g isa GoverningBody, has organizationId {}; $rel isa isGovernedBy, links (governedThing: $s, governingAuthority: $g);\ndelete $rel;",
                    tql_str(&scheme.scheme_key),
                    tql_str(old_gb_id)
                ));
            }
        }
    }
    if let Some(ref gb) = scheme.governing_body {
        batcher.push(format!(
            "match $s isa ConceptScheme, has schemeKey {}; $g isa GoverningBody, has organizationId {};\nput isGovernedBy (governedThing: $s, governingAuthority: $g);",
            tql_str(&scheme.scheme_key),
            tql_str(&gb.organization_id)
        ));
    }
    if existing.exists && !scheme.domains.is_empty() {
        for old_domain in existing.domains.difference(&scheme.domains) {
            batcher.push(format!(
                "match $s isa ConceptScheme, has schemeKey {}; $d isa VocabularyDomain, has name {}; $rel isa schemeDomain, links (categorizedScheme: $s, vocabularyDomain: $d);\ndelete $rel;",
                tql_str(&scheme.scheme_key),
                tql_str(old_domain)
            ));
        }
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
            .map(|p| p.definition.is_some() && p.definition != concept.definition)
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

        // Remove stale single-valued optional attributes dropped in this version
        if concept.pref_label.is_none()
            && (prev.is_some_and(|p| p.pref_label.is_some()) || !existing.live_db_checked)
        {
            concept_stmts.push(format!(
                "match $c isa VocabularyConcept, has conceptKey {}, has prefLabel $old;\ndelete has $old of $c;",
                tql_str(key)
            ));
        }
        if concept.definition.is_none()
            && (prev.is_some_and(|p| p.definition.is_some()) || !existing.live_db_checked)
        {
            concept_stmts.push(format!(
                "match $c isa VocabularyConcept, has conceptKey {}, has definition $old;\ndelete has $old of $c;",
                tql_str(key)
            ));
        }

        // Append previous definition to historyNote when definition changed or was removed (V10)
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

        // Multi-valued labels & notes: delete dropped values, then idempotently put current values
        push_reconcile_multi_attr(
            &mut concept_stmts,
            key,
            "altLabel",
            false,
            false,
            &concept.alt_labels,
            prev.map(|p| &p.alt_labels),
            existing.live_db_checked,
        );
        push_reconcile_multi_attr(
            &mut concept_stmts,
            key,
            "hiddenLabel",
            false,
            false,
            &concept.hidden_labels,
            prev.map(|p| &p.hidden_labels),
            existing.live_db_checked,
        );
        push_reconcile_multi_attr(
            &mut concept_stmts,
            key,
            "notation",
            false,
            false,
            &concept.notations,
            prev.map(|p| &p.notations),
            existing.live_db_checked,
        );
        push_reconcile_multi_attr(
            &mut concept_stmts,
            key,
            "scopeNote",
            false,
            false,
            &concept.scope_notes,
            prev.map(|p| &p.scope_notes),
            existing.live_db_checked,
        );
        push_reconcile_multi_attr(
            &mut concept_stmts,
            key,
            "example",
            false,
            false,
            &concept.examples,
            prev.map(|p| &p.examples),
            existing.live_db_checked,
        );
        // `changeNote sub vocabularyNote`, so use exact type `isa! vocabularyNote`
        // when matching/deleting vocabularyNote to avoid touching changeNote!
        push_reconcile_multi_attr(
            &mut concept_stmts,
            key,
            "vocabularyNote",
            true,
            false,
            &concept.vocabulary_notes,
            prev.map(|p| &p.vocabulary_notes),
            existing.live_db_checked,
        );
        push_reconcile_multi_attr(
            &mut concept_stmts,
            key,
            "editorialNote",
            false,
            false,
            &concept.editorial_notes,
            prev.map(|p| &p.editorial_notes),
            existing.live_db_checked,
        );
        push_reconcile_multi_attr(
            &mut concept_stmts,
            key,
            "historyNote",
            false,
            true,
            &concept.history_notes,
            prev.map(|p| &p.history_notes),
            existing.live_db_checked,
        );
        push_reconcile_multi_attr(
            &mut concept_stmts,
            key,
            "changeNote",
            false,
            false,
            &concept.change_notes,
            prev.map(|p| &p.change_notes),
            existing.live_db_checked,
        );

        // Scheme membership & topConceptOf
        if prev.is_none() || !existing.live_db_checked {
            concept_stmts.push(format!(
                "match $c isa VocabularyConcept, has conceptKey {}; $s isa ConceptScheme, has schemeKey {};\nput conceptInScheme (concept: $c, scheme: $s);",
                tql_str(key),
                tql_str(&scheme.scheme_key)
            ));
        }
        if concept.is_top_concept {
            if !prev.is_some_and(|p| p.is_top_concept) || !existing.live_db_checked {
                concept_stmts.push(format!(
                    "match $c isa VocabularyConcept, has conceptKey {}; $s isa ConceptScheme, has schemeKey {};\nput topConceptOf (topConcept: $c, topConceptScheme: $s);",
                    tql_str(key),
                    tql_str(&scheme.scheme_key)
                ));
            }
        } else if prev.is_some_and(|p| p.is_top_concept) || !existing.live_db_checked {
            concept_stmts.push(format!(
                "match $c isa VocabularyConcept, has conceptKey {}; $s isa ConceptScheme, has schemeKey {}; $rel isa topConceptOf, links (topConcept: $c, topConceptScheme: $s);\ndelete $rel;",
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
        if prev.and_then(|p| p.source_construct.as_deref()) != Some(target_sc)
            || !existing.live_db_checked
        {
            concept_stmts.push(format!(
                "match $c isa VocabularyConcept, has conceptKey {}; $sc isa SourceConstruct, has name {};\nput conceptSourceConstruct (classifiedConcept: $c, constructKind: $sc);",
                tql_str(key),
                tql_str(target_sc)
            ));
        }

        batcher.push_group(concept_stmts);
    }

    // Deprecate concepts removed since previous version (never hard-deleted!),
    // and clear their stale topConceptOf links so they no longer appear as active entry points.
    for (key, prev) in &existing.concepts {
        if !scheme.concepts.contains_key(key) {
            let mut dep_stmts = Vec::new();
            if !prev.deprecated {
                dep_stmts.push(format!(
                    "match $c isa VocabularyConcept, has conceptKey {};\nupdate $c has deprecated true, has lastImportedAt {imported_at};",
                    tql_str(key)
                ));
            }
            if prev.is_top_concept {
                dep_stmts.push(format!(
                    "match $c isa VocabularyConcept, has conceptKey {}; $s isa ConceptScheme, has schemeKey {}; $rel isa topConceptOf, links (topConcept: $c, topConceptScheme: $s);\ndelete $rel;",
                    tql_str(key),
                    tql_str(&scheme.scheme_key)
                ));
            }
            batcher.push_group(dep_stmts);
        }
    }
    batcher.flush();

    // ── Phase 4: Hierarchy (hasDirectBroader) & Symmetric Related ───────────
    batcher.begin_section("relations");

    // 4a. Delete dropped hasDirectBroader edges (including from removed/deprecated concepts)
    if existing.live_db_checked {
        for (key, prev) in &existing.concepts {
            let desired = scheme.concepts.get(key).map(|c| &c.broader_keys);
            for old_parent in &prev.broader_keys {
                if !desired.is_some_and(|set| set.contains(old_parent)) {
                    batcher.push(format!(
                        "match $n isa VocabularyConcept, has conceptKey {}; $b isa VocabularyConcept, has conceptKey {}; $rel isa hasDirectBroader, links (narrowerThing: $n, directBroaderThing: $b);\ndelete $rel;",
                        tql_str(key),
                        tql_str(old_parent)
                    ));
                }
            }
        }
    } else {
        for (key, concept) in &scheme.concepts {
            let mut clauses = vec![
                format!("$n isa VocabularyConcept, has conceptKey {};", tql_str(key)),
                "$rel isa hasDirectBroader, links (narrowerThing: $n, directBroaderThing: $b);"
                    .to_string(),
                "$b has conceptKey $bk;".to_string(),
            ];
            for parent_key in &concept.broader_keys {
                clauses.push(format!("$bk != {};", tql_str(parent_key)));
            }
            batcher.push(format!("match {}\ndelete $rel;", clauses.join(" ")));
        }
    }

    // 4b. Delete dropped intra-scheme conceptRelatedTo edges
    let mut desired_related: BTreeSet<(String, String)> = BTreeSet::new();
    for (key, concept) in &scheme.concepts {
        for rel_key in &concept.related_keys {
            desired_related.insert(canonical_pair(key, rel_key));
        }
    }
    if existing.live_db_checked {
        for (a, b) in &existing.related_pairs {
            if !desired_related.contains(&(a.clone(), b.clone())) {
                batcher.push(format!(
                    "match $a isa VocabularyConcept, has conceptKey {}; $b isa VocabularyConcept, has conceptKey {}; $rel isa conceptRelatedTo, links (relatedConcept: $a, relatedConcept: $b);\ndelete $rel;",
                    tql_str(a),
                    tql_str(b)
                ));
            }
        }
    } else {
        for (key, concept) in &scheme.concepts {
            let mut clauses = vec![
                format!("$a isa VocabularyConcept, has conceptKey {};", tql_str(key)),
                format!("$s isa ConceptScheme, has schemeKey {};", tql_str(&scheme.scheme_key)),
                "conceptInScheme (concept: $b, scheme: $s);".to_string(),
                "$rel isa conceptRelatedTo, links (relatedConcept: $a, relatedConcept: $b);"
                    .to_string(),
                "not { $a is $b; };".to_string(),
                "$b has conceptKey $bk;".to_string(),
            ];
            for rel_key in &concept.related_keys {
                clauses.push(format!("$bk != {};", tql_str(rel_key)));
            }
            batcher.push(format!("match {}\ndelete $rel;", clauses.join(" ")));
        }
    }

    // 4c. Put desired hasDirectBroader & conceptRelatedTo edges
    for (key, concept) in &scheme.concepts {
        let prev_broader = existing.concepts.get(key).map(|p| &p.broader_keys);
        for parent_key in &concept.broader_keys {
            if !existing.live_db_checked
                || !prev_broader.is_some_and(|set| set.contains(parent_key))
            {
                batcher.push(format!(
                    "match $n isa VocabularyConcept, has conceptKey {}; $b isa VocabularyConcept, has conceptKey {};\nput hasDirectBroader (narrowerThing: $n, directBroaderThing: $b);",
                    tql_str(key),
                    tql_str(parent_key)
                ));
            }
        }
    }
    for pair in &desired_related {
        if !existing.live_db_checked || !existing.related_pairs.contains(pair) {
            batcher.push(format!(
                "match $a isa VocabularyConcept, has conceptKey {}; $b isa VocabularyConcept, has conceptKey {};\nput conceptRelatedTo (relatedConcept: $a, relatedConcept: $b);",
                tql_str(&pair.0),
                tql_str(&pair.1)
            ));
        }
    }
    batcher.flush();

    // ── Phase 5: Collections & nested sub-collections ───────────────────────
    if !scheme.collections.is_empty() || !existing.collections.is_empty() {
        batcher.begin_section("collections");

        // 5a. Remove collections dropped completely in the new version
        for old_col_key in existing.collections.keys() {
            if !scheme.collections.contains_key(old_col_key) {
                batcher.push_group(vec![
                    format!(
                        "match $col isa VocabularyCollection, has collectionKey {}; $rel isa conceptInCollection, links (memberCollection: $col);\ndelete $rel;",
                        tql_str(old_col_key)
                    ),
                    format!(
                        "match $col isa VocabularyCollection, has collectionKey {}; $rel isa collectionInCollection, links (parentCollection: $col);\ndelete $rel;",
                        tql_str(old_col_key)
                    ),
                    format!(
                        "match $col isa VocabularyCollection, has collectionKey {}; $rel isa collectionInCollection, links (subCollection: $col);\ndelete $rel;",
                        tql_str(old_col_key)
                    ),
                    format!(
                        "match $col isa VocabularyCollection, has collectionKey {}; $rel isa collectionInScheme, links (schemeCollection: $col);\ndelete $rel;",
                        tql_str(old_col_key)
                    ),
                    format!(
                        "match $col isa VocabularyCollection, has collectionKey {};\ndelete $col;",
                        tql_str(old_col_key)
                    ),
                ]);
            }
        }

        // 5b. Upsert / update collection entities & optional attributes
        for (col_key, col) in &scheme.collections {
            let prev_col = existing.collections.get(col_key);
            let mut stmts = Vec::new();
            if let Some(prev) = prev_col {
                let mut updates = vec![format!("has name {}", tql_str(&col.name))];
                if let Some(ref desc) = col.description {
                    updates.push(format!("has description {}", tql_str(desc)));
                }
                if let Some(ref uri) = col.source_uri {
                    updates.push(format!("has sourceUri {}", tql_str(uri)));
                }
                stmts.push(format!(
                    "match $col isa VocabularyCollection, has collectionKey {};\nupdate $col {};",
                    tql_str(col_key),
                    updates.join(", ")
                ));
                if col.description.is_none() && prev.description.is_some() {
                    stmts.push(format!(
                        "match $col isa VocabularyCollection, has collectionKey {}, has description $old;\ndelete has $old of $col;",
                        tql_str(col_key)
                    ));
                }
                if col.source_uri.is_none() && prev.source_uri.is_some() {
                    stmts.push(format!(
                        "match $col isa VocabularyCollection, has collectionKey {}, has sourceUri $old;\ndelete has $old of $col;",
                        tql_str(col_key)
                    ));
                }
            } else {
                stmts.push(format!(
                    "put $col isa VocabularyCollection, has collectionKey {}, has name {};",
                    tql_str(col_key),
                    tql_str(&col.name)
                ));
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
                if !existing.live_db_checked {
                    if col.description.is_none() {
                        stmts.push(format!(
                            "match $col isa VocabularyCollection, has collectionKey {}, has description $old;\ndelete has $old of $col;",
                            tql_str(col_key)
                        ));
                    }
                    if col.source_uri.is_none() {
                        stmts.push(format!(
                            "match $col isa VocabularyCollection, has collectionKey {}, has sourceUri $old;\ndelete has $old of $col;",
                            tql_str(col_key)
                        ));
                    }
                }
                stmts.push(format!(
                    "match $col isa VocabularyCollection, has collectionKey {}; $s isa ConceptScheme, has schemeKey {};\nput collectionInScheme (schemeCollection: $col, owningScheme: $s);",
                    tql_str(col_key),
                    tql_str(&scheme.scheme_key)
                ));
            }
            batcher.push_group(stmts);
        }

        // 5c. Reconcile conceptInCollection & collectionInCollection memberships
        for (col_key, col) in &scheme.collections {
            let prev_col = existing.collections.get(col_key);
            if existing.live_db_checked {
                if let Some(prev) = prev_col {
                    for old_member in prev
                        .member_concept_keys
                        .difference(&col.member_concept_keys)
                    {
                        batcher.push(format!(
                            "match $c isa VocabularyConcept, has conceptKey {}; $col isa VocabularyCollection, has collectionKey {}; $rel isa conceptInCollection, links (collectedConcept: $c, memberCollection: $col);\ndelete $rel;",
                            tql_str(old_member),
                            tql_str(col_key)
                        ));
                    }
                    for old_sub in prev.sub_collection_keys.difference(&col.sub_collection_keys) {
                        batcher.push(format!(
                            "match $sub isa VocabularyCollection, has collectionKey {}; $par isa VocabularyCollection, has collectionKey {}; $rel isa collectionInCollection, links (subCollection: $sub, parentCollection: $par);\ndelete $rel;",
                            tql_str(old_sub),
                            tql_str(col_key)
                        ));
                    }
                }
            } else {
                let mut member_clauses = vec![
                    format!(
                        "$col isa VocabularyCollection, has collectionKey {};",
                        tql_str(col_key)
                    ),
                    "$rel isa conceptInCollection, links (collectedConcept: $c, memberCollection: $col);"
                        .to_string(),
                    "$c has conceptKey $ck;".to_string(),
                ];
                for m in &col.member_concept_keys {
                    member_clauses.push(format!("$ck != {};", tql_str(m)));
                }
                batcher.push(format!("match {}\ndelete $rel;", member_clauses.join(" ")));

                let mut sub_clauses = vec![
                    format!(
                        "$par isa VocabularyCollection, has collectionKey {};",
                        tql_str(col_key)
                    ),
                    "$rel isa collectionInCollection, links (subCollection: $sub, parentCollection: $par);"
                        .to_string(),
                    "$sub has collectionKey $sk;".to_string(),
                ];
                for s in &col.sub_collection_keys {
                    sub_clauses.push(format!("$sk != {};", tql_str(s)));
                }
                batcher.push(format!("match {}\ndelete $rel;", sub_clauses.join(" ")));
            }

            for member_key in &col.member_concept_keys {
                if !existing.live_db_checked
                    || !prev_col.is_some_and(|p| p.member_concept_keys.contains(member_key))
                {
                    batcher.push(format!(
                        "match $c isa VocabularyConcept, has conceptKey {}; $col isa VocabularyCollection, has collectionKey {};\nput conceptInCollection (collectedConcept: $c, memberCollection: $col);",
                        tql_str(member_key),
                        tql_str(col_key)
                    ));
                }
            }
            for sub_key in &col.sub_collection_keys {
                if !existing.live_db_checked
                    || !prev_col.is_some_and(|p| p.sub_collection_keys.contains(sub_key))
                {
                    batcher.push(format!(
                        "match $sub isa VocabularyCollection, has collectionKey {}; $par isa VocabularyCollection, has collectionKey {};\nput collectionInCollection (subCollection: $sub, parentCollection: $par);",
                        tql_str(sub_key),
                        tql_str(col_key)
                    ));
                }
            }
        }
        batcher.flush();
    }

    // ── Phase 6: Crosswalks (order-independent resolution, diffing & placeholder adoption) ─
    let mut resolved_crosswalk_count: usize = 0;
    let mut unresolved_crosswalk_count: usize = 0;
    let mut adopted_crosswalk_count: usize = 0;
    let mut plan_findings: Vec<ValidationFinding> = Vec::new();

    // Keyed by (source_concept_key, target_concept_key, strength) -> rationale
    let mut desired_keyed_crosswalks: BTreeMap<
        (String, String, CrosswalkStrengthKind),
        Option<String>,
    > = BTreeMap::new();
    let mut placeholders_to_put: BTreeMap<String, String> = BTreeMap::new();
    let mut offline_external_crosswalks: Vec<&CrosswalkIr> = Vec::new();

    for xw in &scheme.crosswalks {
        if let Some(ref tkey) = xw.target_concept_key {
            resolved_crosswalk_count += 1;
            desired_keyed_crosswalks.insert(
                (xw.source_concept_key.clone(), tkey.clone(), xw.strength),
                xw.rationale.clone(),
            );
        } else if existing.live_db_checked {
            match existing.known_external_targets.get(&xw.target_uri) {
                Some(target) if !target.is_placeholder => {
                    resolved_crosswalk_count += 1;
                    desired_keyed_crosswalks.insert(
                        (
                            xw.source_concept_key.clone(),
                            target.concept_key.clone(),
                            xw.strength,
                        ),
                        xw.rationale.clone(),
                    );
                }
                Some(target) => {
                    unresolved_crosswalk_count += 1;
                    desired_keyed_crosswalks.insert(
                        (
                            xw.source_concept_key.clone(),
                            target.concept_key.clone(),
                            xw.strength,
                        ),
                        xw.rationale.clone(),
                    );
                    plan_findings.push(ValidationFinding {
                        code: "UNRESOLVED_CROSSWALK".to_string(),
                        severity: FindingSeverity::Warning,
                        message: format!(
                            "crosswalk '{}' --{}--> '{}' deferred via placeholder: target vocabulary is not yet imported (will link automatically once imported)",
                            xw.source_concept_key,
                            xw.strength.as_str(),
                            xw.target_uri
                        ),
                        concept_key: Some(xw.source_concept_key.clone()),
                        related_concept_key: Some(xw.target_uri.clone()),
                    });
                }
                None => {
                    unresolved_crosswalk_count += 1;
                    let stub_key = unresolved_placeholder_key(&xw.target_uri);
                    placeholders_to_put.insert(stub_key.clone(), xw.target_uri.clone());
                    desired_keyed_crosswalks.insert(
                        (xw.source_concept_key.clone(), stub_key, xw.strength),
                        xw.rationale.clone(),
                    );
                    plan_findings.push(ValidationFinding {
                        code: "UNRESOLVED_CROSSWALK".to_string(),
                        severity: FindingSeverity::Warning,
                        message: format!(
                            "crosswalk '{}' --{}--> '{}' deferred via placeholder: target vocabulary is not yet imported (will link automatically once imported)",
                            xw.source_concept_key,
                            xw.strength.as_str(),
                            xw.target_uri
                        ),
                        concept_key: Some(xw.source_concept_key.clone()),
                        related_concept_key: Some(xw.target_uri.clone()),
                    });
                }
            }
        } else {
            unresolved_crosswalk_count += 1;
            offline_external_crosswalks.push(xw);
            plan_findings.push(ValidationFinding {
                code: "UNRESOLVED_CROSSWALK".to_string(),
                severity: FindingSeverity::Warning,
                message: format!(
                    "crosswalk '{}' --{}--> '{}' references an external target URI not present in this file (offline mode cannot verify it exists in Knowledge; import the target vocabulary first before applying generated batches)",
                    xw.source_concept_key,
                    xw.strength.as_str(),
                    xw.target_uri
                ),
                concept_key: Some(xw.source_concept_key.clone()),
                related_concept_key: Some(xw.target_uri.clone()),
            });
        }
    }

    let incoming_uri_to_key: BTreeMap<&str, &str> = scheme
        .concepts
        .iter()
        .map(|(k, c)| (c.source_uri.as_str(), k.as_str()))
        .collect();
    let has_adoptions = existing
        .placeholder_adoptions
        .iter()
        .any(|a| incoming_uri_to_key.contains_key(a.source_uri.as_str()));

    if !desired_keyed_crosswalks.is_empty()
        || !offline_external_crosswalks.is_empty()
        || !existing.outgoing_crosswalks.is_empty()
        || has_adoptions
    {
        batcher.begin_section("crosswalks");

        // 6a. Create unschemed placeholder concepts for not-yet-imported external targets
        for (stub_key, target_uri) in &placeholders_to_put {
            batcher.push(format!(
                "put $dst isa VocabularyConcept, has conceptKey {}, has sourceUri {};",
                tql_str(stub_key),
                tql_str(target_uri)
            ));
        }

        // 6b. Delete dropped outgoing crosswalks and stale crosswalkRationales
        let mut candidate_orphan_stubs: BTreeSet<String> = BTreeSet::new();
        if existing.live_db_checked {
            for old_xw in &existing.outgoing_crosswalks {
                let key = (
                    old_xw.source_concept_key.clone(),
                    old_xw.target_concept_key.clone(),
                    old_xw.strength,
                );
                match desired_keyed_crosswalks.get(&key) {
                    None => {
                        batcher.push(format!(
                            "match $src isa VocabularyConcept, has conceptKey {}; $dst isa VocabularyConcept, has conceptKey {}; $str isa CrosswalkStrength, has name {}; $xw isa conceptCrosswalk, links (sourceConcept: $src, targetConcept: $dst, strength: $str);\ndelete $xw;",
                            tql_str(&old_xw.source_concept_key),
                            tql_str(&old_xw.target_concept_key),
                            tql_str(old_xw.strength.as_str())
                        ));
                        if old_xw.target_is_placeholder {
                            candidate_orphan_stubs.insert(old_xw.target_concept_key.clone());
                        }
                    }
                    Some(new_rationale) => {
                        if old_xw.rationale.is_some() && new_rationale.is_none() {
                            batcher.push(format!(
                                "match $src isa VocabularyConcept, has conceptKey {}; $dst isa VocabularyConcept, has conceptKey {}; $str isa CrosswalkStrength, has name {}; $xw isa conceptCrosswalk, links (sourceConcept: $src, targetConcept: $dst, strength: $str), has crosswalkRationale $old;\ndelete has $old of $xw;",
                                tql_str(&old_xw.source_concept_key),
                                tql_str(&old_xw.target_concept_key),
                                tql_str(old_xw.strength.as_str())
                            ));
                        }
                    }
                }
            }
        } else {
            // Offline mode: declaratively prune outgoing crosswalks not in the incoming set
            let mut by_source: BTreeMap<&str, Vec<(&str, CrosswalkStrengthKind)>> = BTreeMap::new();
            for xw in &scheme.crosswalks {
                by_source
                    .entry(xw.source_concept_key.as_str())
                    .or_default()
                    .push((xw.target_uri.as_str(), xw.strength));
            }
            for key in scheme.concepts.keys() {
                let mut clauses = vec![
                    format!("$src isa VocabularyConcept, has conceptKey {};", tql_str(key)),
                    "$xw isa conceptCrosswalk, links (sourceConcept: $src, targetConcept: $dst, strength: $str);".to_string(),
                    "$dst has sourceUri $dstUri;".to_string(),
                    "$str has name $strName;".to_string(),
                ];
                if let Some(kept) = by_source.get(key.as_str()) {
                    for (uri, strength) in kept {
                        clauses.push(format!(
                            "not {{ $dstUri == {}; $strName == {}; }};",
                            tql_str(uri),
                            tql_str(strength.as_str())
                        ));
                    }
                }
                batcher.push(format!("match {}\ndelete $xw;", clauses.join(" ")));
            }
        }

        // 6c. Put desired crosswalks (keyed targets: in-scheme, resolved live targets, or live placeholders)
        let existing_xw_map: BTreeMap<(&str, &str, CrosswalkStrengthKind), Option<&str>> = existing
            .outgoing_crosswalks
            .iter()
            .map(|x| {
                (
                    (
                        x.source_concept_key.as_str(),
                        x.target_concept_key.as_str(),
                        x.strength,
                    ),
                    x.rationale.as_deref(),
                )
            })
            .collect();

        for ((src_key, dst_key, strength), rationale) in &desired_keyed_crosswalks {
            let already_identical = existing.live_db_checked
                && existing_xw_map
                    .get(&(src_key.as_str(), dst_key.as_str(), *strength))
                    .is_some_and(|old_rat| *old_rat == rationale.as_deref());
            if already_identical {
                continue;
            }
            let mut stmt = format!(
                "match $src isa VocabularyConcept, has conceptKey {}; $dst isa VocabularyConcept, has conceptKey {}; $str isa CrosswalkStrength, has name {};\nput $xw isa conceptCrosswalk, links (sourceConcept: $src, targetConcept: $dst, strength: $str);",
                tql_str(src_key),
                tql_str(dst_key),
                tql_str(strength.as_str())
            );
            if let Some(ref rat) = rationale {
                stmt.push_str(&format!("\nupdate $xw has crosswalkRationale {};", tql_str(rat)));
            }
            batcher.push(stmt);
        }

        // Offline external crosswalks (matched by sourceUri)
        for xw in offline_external_crosswalks {
            let mut stmt = format!(
                "match $src isa VocabularyConcept, has conceptKey {}; $dst isa VocabularyConcept, has sourceUri {}; $str isa CrosswalkStrength, has name {};\nput $xw isa conceptCrosswalk, links (sourceConcept: $src, targetConcept: $dst, strength: $str);",
                tql_str(&xw.source_concept_key),
                tql_str(&xw.target_uri),
                tql_str(xw.strength.as_str())
            );
            if let Some(ref rat) = xw.rationale {
                stmt.push_str(&format!("\nupdate $xw has crosswalkRationale {};", tql_str(rat)));
            }
            batcher.push(stmt);
        }

        // 6d. Adopt any pending placeholders whose sourceUri is now provided by this scheme
        for adoption in &existing.placeholder_adoptions {
            let Some(&real_key) = incoming_uri_to_key.get(adoption.source_uri.as_str()) else {
                continue;
            };
            let mut stmts = Vec::new();
            for inc in &adoption.incoming_crosswalks {
                let mut relink = format!(
                    "match $src isa VocabularyConcept, has conceptKey {}; $dst isa VocabularyConcept, has conceptKey {}; $str isa CrosswalkStrength, has name {};\nput $xw isa conceptCrosswalk, links (sourceConcept: $src, targetConcept: $dst, strength: $str);",
                    tql_str(&inc.source_concept_key),
                    tql_str(real_key),
                    tql_str(inc.strength.as_str())
                );
                if let Some(ref rat) = inc.rationale {
                    relink.push_str(&format!(
                        "\nupdate $xw has crosswalkRationale {};",
                        tql_str(rat)
                    ));
                }
                stmts.push(relink);
                stmts.push(format!(
                    "match $src isa VocabularyConcept, has conceptKey {}; $stub isa VocabularyConcept, has conceptKey {}; $str isa CrosswalkStrength, has name {}; $xw isa conceptCrosswalk, links (sourceConcept: $src, targetConcept: $stub, strength: $str);\ndelete $xw;",
                    tql_str(&inc.source_concept_key),
                    tql_str(&adoption.stub_concept_key),
                    tql_str(inc.strength.as_str())
                ));
                adopted_crosswalk_count += 1;
            }
            stmts.push(format!(
                "match $stub isa VocabularyConcept, has conceptKey {}; not {{ conceptInScheme (concept: $stub, scheme: $anyScheme); }}; not {{ conceptCrosswalk (targetConcept: $stub); }}; not {{ conceptCrosswalk (sourceConcept: $stub); }};\ndelete $stub;",
                tql_str(&adoption.stub_concept_key)
            ));
            batcher.push_group(stmts);
        }
        if adopted_crosswalk_count > 0 {
            plan_findings.push(ValidationFinding {
                code: "RESOLVED_CROSSWALK".to_string(),
                severity: FindingSeverity::Info,
                message: format!(
                    "resolved {adopted_crosswalk_count} deferred incoming crosswalk(s) from previously imported vocabularies"
                ),
                concept_key: None,
                related_concept_key: None,
            });
        }

        // 6e. Clean up any orphaned unschemed placeholders after crosswalk removals
        let still_targeted_stubs: BTreeSet<&str> = desired_keyed_crosswalks
            .keys()
            .map(|(_, dst, _)| dst.as_str())
            .collect();
        for stub_key in candidate_orphan_stubs {
            if !still_targeted_stubs.contains(stub_key.as_str()) {
                batcher.push(format!(
                    "match $stub isa VocabularyConcept, has conceptKey {}; not {{ conceptInScheme (concept: $stub, scheme: $anyScheme); }}; not {{ conceptCrosswalk (targetConcept: $stub); }}; not {{ conceptCrosswalk (sourceConcept: $stub); }};\ndelete $stub;",
                    tql_str(&stub_key)
                ));
            }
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
        resolved_crosswalk_count,
        unresolved_crosswalk_count,
        adopted_crosswalk_count,
        plan_findings,
        batches,
        batch_statements,
    }
}

#[allow(clippy::too_many_arguments)]
fn push_reconcile_multi_attr(
    stmts: &mut Vec<String>,
    concept_key: &str,
    attr_name: &str,
    exact_type: bool,
    preserve_archived_history: bool,
    incoming: &BTreeSet<String>,
    existing_vals: Option<&BTreeSet<String>>,
    live_db_checked: bool,
) {
    if live_db_checked {
        if let Some(prev_vals) = existing_vals {
            let type_guard = if exact_type {
                format!(" $v isa! {attr_name};")
            } else {
                String::new()
            };
            for old_val in prev_vals {
                if incoming.contains(old_val)
                    || (preserve_archived_history && is_archived_definition_history_note(old_val))
                {
                    continue;
                }
                stmts.push(format!(
                    "match $c isa VocabularyConcept, has conceptKey {}, has {attr_name} $v;{type_guard} $v == {};\ndelete has $v of $c;",
                    tql_str(concept_key),
                    tql_str(old_val)
                ));
            }
        }
    } else {
        let mut clauses = vec![format!(
            "$c isa VocabularyConcept, has conceptKey {}, has {attr_name} $v;",
            tql_str(concept_key)
        )];
        if exact_type {
            clauses.push(format!("$v isa! {attr_name};"));
        }
        if preserve_archived_history {
            clauses.push(
                "not { $v like \"^(previous|v?[0-9][^ ]*) definition: \"; };".to_string(),
            );
        }
        for keep in incoming {
            clauses.push(format!("$v != {};", tql_str(keep)));
        }
        stmts.push(format!("match {}\ndelete has $v of $c;", clauses.join(" ")));
    }

    for val in incoming {
        if !live_db_checked || !existing_vals.is_some_and(|p| p.contains(val)) {
            stmts.push(format!(
                "match $c isa VocabularyConcept, has conceptKey {};\nput $c has {attr_name} {};",
                tql_str(concept_key),
                tql_str(val)
            ));
        }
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

/// Inspect Knowledge for an existing `ConceptScheme` and all of its stored
/// concepts, labels, notes, hierarchy, related links, collections, and crosswalks.
pub async fn fetch_existing_scheme_state(
    target: &TypeDbTarget,
    database: &str,
    scheme_key: &str,
) -> Result<ExistingSchemeState> {
    let driver = connect(target).await?;
    fetch_existing_state_with_driver(&driver, database, scheme_key, None).await
}

/// Inspect Knowledge for both an existing `ConceptScheme` (if already loaded)
/// and cross-scheme context needed for `scheme` (existing external crosswalk
/// targets by `sourceUri`, pending `_unresolved:` placeholders matching incoming
/// concepts, and existing `GoverningBody` state).
pub async fn fetch_existing_import_state(
    target: &TypeDbTarget,
    database: &str,
    scheme: &VocabularySchemeIr,
) -> Result<ExistingSchemeState> {
    let driver = connect(target).await?;
    fetch_existing_state_with_driver(&driver, database, &scheme.scheme_key, Some(scheme)).await
}

async fn fetch_existing_state_with_driver(
    driver: &TypeDBDriver,
    database: &str,
    scheme_key: &str,
    incoming_scheme: Option<&VocabularySchemeIr>,
) -> Result<ExistingSchemeState> {
    let mut state = ExistingSchemeState {
        live_db_checked: true,
        ..ExistingSchemeState::default()
    };

    // 0a. Check whether incoming GoverningBody already exists (to avoid @key put collisions on rename)
    if let Some(gb) = incoming_scheme.and_then(|s| s.governing_body.as_ref()) {
        let tx = driver
            .transaction(database, TransactionType::Read)
            .await
            .map_err(|e| Error::TypeDb(e.to_string()))?;
        let q = format!(
            "match $gb isa GoverningBody, has organizationId {};\ntry {{ $gb has sourceUri $uri; }};\nselect $gb, $uri;",
            tql_str(&gb.organization_id)
        );
        let answer = tx.query(q).await.map_err(|e| Error::TypeDb(e.to_string()))?;
        if let QueryAnswer::ConceptRowStream(_, mut stream) = answer {
            while let Some(row) = stream.next().await {
                let row = row.map_err(|e| Error::TypeDb(e.to_string()))?;
                state.governing_body_exists = true;
                if let Some(uri) = row
                    .get("uri")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                {
                    state.governing_body_source_uri = Some(uri.to_string());
                }
            }
        }
    }

    // 0b. Resolve external crosswalk target URIs already present in Knowledge
    if let Some(scheme) = incoming_scheme {
        let ext_uris: Vec<&str> = scheme
            .crosswalks
            .iter()
            .filter(|xw| xw.target_concept_key.is_none())
            .map(|xw| xw.target_uri.as_str())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        for chunk in ext_uris.chunks(25) {
            let tx = driver
                .transaction(database, TransactionType::Read)
                .await
                .map_err(|e| Error::TypeDb(e.to_string()))?;
            let uri_disj = chunk
                .iter()
                .map(|u| format!("{{ $uri == {}; }}", tql_str(u)))
                .collect::<Vec<_>>()
                .join(" or ");
            let q = format!(
                "match $c isa VocabularyConcept, has conceptKey $key, has sourceUri $uri;\n{uri_disj};\ntry {{ conceptInScheme (concept: $c, scheme: $s); $s has schemeKey $sk; }};\nselect $key, $uri, $sk;"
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
                    let Some(uri) = row
                        .get("uri")
                        .map_err(|e| Error::TypeDb(e.to_string()))?
                        .and_then(|c| c.try_get_string())
                        .map(ToOwned::to_owned)
                    else {
                        continue;
                    };
                    let in_scheme = row
                        .get("sk")
                        .map_err(|e| Error::TypeDb(e.to_string()))?
                        .and_then(|c| c.try_get_string())
                        .is_some();
                    let is_placeholder = !in_scheme && key.starts_with(UNRESOLVED_CONCEPT_PREFIX);
                    if in_scheme {
                        // Prefer a real schemed concept over any placeholder
                        state.known_external_targets.insert(
                            uri,
                            ResolvedExternalTarget {
                                concept_key: key,
                                is_placeholder: false,
                            },
                        );
                    } else if is_placeholder {
                        state
                            .known_external_targets
                            .entry(uri)
                            .or_insert(ResolvedExternalTarget {
                                concept_key: key,
                                is_placeholder: true,
                            });
                    }
                }
            }
        }

        // 0c. Discover any pending `_unresolved:` placeholders whose sourceUri matches an incoming concept
        let incoming_uris: BTreeSet<&str> = scheme
            .concepts
            .values()
            .map(|c| c.source_uri.as_str())
            .collect();
        if !incoming_uris.is_empty() {
            let mut matching_stubs: Vec<(String, String)> = Vec::new();
            {
                let tx = driver
                    .transaction(database, TransactionType::Read)
                    .await
                    .map_err(|e| Error::TypeDb(e.to_string()))?;
                let q = format!(
                    "match $stub isa VocabularyConcept, has conceptKey $stubKey, has sourceUri $uri;\n$stubKey like \"^{UNRESOLVED_CONCEPT_PREFIX}\";\nnot {{ conceptInScheme (concept: $stub, scheme: $anyScheme); }};\nselect $stubKey, $uri;"
                );
                let answer = tx.query(q).await.map_err(|e| Error::TypeDb(e.to_string()))?;
                if let QueryAnswer::ConceptRowStream(_, mut stream) = answer {
                    while let Some(row) = stream.next().await {
                        let row = row.map_err(|e| Error::TypeDb(e.to_string()))?;
                        let Some(stub_key) = row
                            .get("stubKey")
                            .map_err(|e| Error::TypeDb(e.to_string()))?
                            .and_then(|c| c.try_get_string())
                            .map(ToOwned::to_owned)
                        else {
                            continue;
                        };
                        let Some(uri) = row
                            .get("uri")
                            .map_err(|e| Error::TypeDb(e.to_string()))?
                            .and_then(|c| c.try_get_string())
                            .map(ToOwned::to_owned)
                        else {
                            continue;
                        };
                        if incoming_uris.contains(uri.as_str()) {
                            matching_stubs.push((stub_key, uri));
                        }
                    }
                }
            }

            for (stub_key, uri) in matching_stubs {
                let mut incoming_crosswalks = Vec::new();
                let tx = driver
                    .transaction(database, TransactionType::Read)
                    .await
                    .map_err(|e| Error::TypeDb(e.to_string()))?;
                let q = format!(
                    "match $stub isa VocabularyConcept, has conceptKey {};\n$xw isa conceptCrosswalk, links (sourceConcept: $src, targetConcept: $stub, strength: $str);\n$src has conceptKey $srcKey;\n$str has name $strName;\ntry {{ $xw has crosswalkRationale $rat; }};\nselect $srcKey, $strName, $rat;",
                    tql_str(&stub_key)
                );
                let answer = tx.query(q).await.map_err(|e| Error::TypeDb(e.to_string()))?;
                if let QueryAnswer::ConceptRowStream(_, mut stream) = answer {
                    while let Some(row) = stream.next().await {
                        let row = row.map_err(|e| Error::TypeDb(e.to_string()))?;
                        let Some(src_key) = row
                            .get("srcKey")
                            .map_err(|e| Error::TypeDb(e.to_string()))?
                            .and_then(|c| c.try_get_string())
                            .map(ToOwned::to_owned)
                        else {
                            continue;
                        };
                        let Some(strength) = row
                            .get("strName")
                            .map_err(|e| Error::TypeDb(e.to_string()))?
                            .and_then(|c| c.try_get_string())
                            .and_then(CrosswalkStrengthKind::parse)
                        else {
                            continue;
                        };
                        let rationale = row
                            .get("rat")
                            .map_err(|e| Error::TypeDb(e.to_string()))?
                            .and_then(|c| c.try_get_string())
                            .map(ToOwned::to_owned);
                        incoming_crosswalks.push(ExistingCrosswalkState {
                            source_concept_key: src_key,
                            target_concept_key: stub_key.clone(),
                            target_source_uri: uri.clone(),
                            strength,
                            rationale,
                            target_is_placeholder: true,
                        });
                    }
                }
                state.placeholder_adoptions.push(PendingPlaceholderAdoption {
                    stub_concept_key: stub_key,
                    source_uri: uri,
                    incoming_crosswalks,
                });
            }
        }
    }

    // 1. Check ConceptScheme metadata
    {
        let tx = driver
            .transaction(database, TransactionType::Read)
            .await
            .map_err(|e| Error::TypeDb(e.to_string()))?;
        let q = format!(
            "match $s isa ConceptScheme, has schemeKey {}, has schemeVersion $ver, has importedAt $ts;\ntry {{ $s has description $desc; }};\ntry {{ isGovernedBy (governedThing: $s, governingAuthority: $g); $g has organizationId $gbId; }};\nselect $ver, $ts, $desc, $gbId;",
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
                if let Some(desc) = row
                    .get("desc")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                {
                    state.description = Some(desc.to_string());
                }
                if let Some(gb_id) = row
                    .get("gbId")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                {
                    state.governing_body_id = Some(gb_id.to_string());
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

    // 2b. Read existing VocabularyDomain links for this scheme
    {
        let tx = driver
            .transaction(database, TransactionType::Read)
            .await
            .map_err(|e| Error::TypeDb(e.to_string()))?;
        let q = format!(
            "match $s isa ConceptScheme, has schemeKey {}; schemeDomain (categorizedScheme: $s, vocabularyDomain: $d); $d has name $dom;\nselect $dom;",
            tql_str(scheme_key)
        );
        let answer = tx.query(q).await.map_err(|e| Error::TypeDb(e.to_string()))?;
        if let QueryAnswer::ConceptRowStream(_, mut stream) = answer {
            while let Some(row) = stream.next().await {
                let row = row.map_err(|e| Error::TypeDb(e.to_string()))?;
                if let Some(dom) = row
                    .get("dom")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                {
                    state.domains.insert(dom.to_string());
                }
            }
        }
    }

    // 3. Read all concepts currently in this scheme (scalar attributes + sourceConstruct)
    {
        let tx = driver
            .transaction(database, TransactionType::Read)
            .await
            .map_err(|e| Error::TypeDb(e.to_string()))?;
        let q = format!(
            "match $s isa ConceptScheme, has schemeKey {};\nconceptInScheme (concept: $c, scheme: $s);\n$c has conceptKey $key, has sourceUri $uri;\ntry {{ $c has prefLabel $pref; }};\ntry {{ $c has definition $def; }};\ntry {{ $c has conceptVersion $cv; }};\ntry {{ $c has deprecated $dep; }};\ntry {{ conceptSourceConstruct (classifiedConcept: $c, constructKind: $sc); $sc has name $scName; }};\nselect $key, $uri, $pref, $def, $cv, $dep, $scName;",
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
                let pref = row
                    .get("pref")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .map(ToOwned::to_owned);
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
                        pref_label: pref,
                        definition: def,
                        concept_version: cv,
                        deprecated: dep,
                        source_construct: sc,
                        ..ExistingConceptState::default()
                    },
                );
            }
        }
    }

    // 4. Read multi-valued labels, notations, and notes for concepts in this scheme
    {
        let tx = driver
            .transaction(database, TransactionType::Read)
            .await
            .map_err(|e| Error::TypeDb(e.to_string()))?;
        let q = format!(
            "match $s isa ConceptScheme, has schemeKey {};\nconceptInScheme (concept: $c, scheme: $s);\n$c has conceptKey $key;\n{{\n  $c has altLabel $val; let $field = \"altLabel\";\n}} or {{\n  $c has hiddenLabel $val; let $field = \"hiddenLabel\";\n}} or {{\n  $c has notation $val; let $field = \"notation\";\n}} or {{\n  $c has scopeNote $val; let $field = \"scopeNote\";\n}} or {{\n  $c has example $val; let $field = \"example\";\n}} or {{\n  $c has vocabularyNote $val; $val isa! vocabularyNote; let $field = \"vocabularyNote\";\n}} or {{\n  $c has editorialNote $val; let $field = \"editorialNote\";\n}} or {{\n  $c has historyNote $val; let $field = \"historyNote\";\n}} or {{\n  $c has changeNote $val; let $field = \"changeNote\";\n}};\nselect $key, $field, $val;",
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
                else {
                    continue;
                };
                let Some(field) = row
                    .get("field")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                else {
                    continue;
                };
                let Some(val) = row
                    .get("val")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .map(ToOwned::to_owned)
                else {
                    continue;
                };
                if let Some(concept) = state.concepts.get_mut(key) {
                    match field {
                        "altLabel" => {
                            concept.alt_labels.insert(val);
                        }
                        "hiddenLabel" => {
                            concept.hidden_labels.insert(val);
                        }
                        "notation" => {
                            concept.notations.insert(val);
                        }
                        "scopeNote" => {
                            concept.scope_notes.insert(val);
                        }
                        "example" => {
                            concept.examples.insert(val);
                        }
                        "vocabularyNote" => {
                            concept.vocabulary_notes.insert(val);
                        }
                        "editorialNote" => {
                            concept.editorial_notes.insert(val);
                        }
                        "historyNote" => {
                            concept.history_notes.insert(val);
                        }
                        "changeNote" => {
                            concept.change_notes.insert(val);
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    // 5. Read topConceptOf links
    {
        let tx = driver
            .transaction(database, TransactionType::Read)
            .await
            .map_err(|e| Error::TypeDb(e.to_string()))?;
        let q = format!(
            "match $s isa ConceptScheme, has schemeKey {}; topConceptOf (topConcept: $c, topConceptScheme: $s); $c has conceptKey $key;\nselect $key;",
            tql_str(scheme_key)
        );
        let answer = tx.query(q).await.map_err(|e| Error::TypeDb(e.to_string()))?;
        if let QueryAnswer::ConceptRowStream(_, mut stream) = answer {
            while let Some(row) = stream.next().await {
                let row = row.map_err(|e| Error::TypeDb(e.to_string()))?;
                if let Some(key) = row
                    .get("key")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                {
                    if let Some(concept) = state.concepts.get_mut(key) {
                        concept.is_top_concept = true;
                    }
                }
            }
        }
    }

    // 6. Read hasDirectBroader edges for concepts in this scheme
    {
        let tx = driver
            .transaction(database, TransactionType::Read)
            .await
            .map_err(|e| Error::TypeDb(e.to_string()))?;
        let q = format!(
            "match $s isa ConceptScheme, has schemeKey {}; conceptInScheme (concept: $n, scheme: $s); hasDirectBroader (narrowerThing: $n, directBroaderThing: $b); $n has conceptKey $nKey; $b has conceptKey $bKey;\nselect $nKey, $bKey;",
            tql_str(scheme_key)
        );
        let answer = tx.query(q).await.map_err(|e| Error::TypeDb(e.to_string()))?;
        if let QueryAnswer::ConceptRowStream(_, mut stream) = answer {
            while let Some(row) = stream.next().await {
                let row = row.map_err(|e| Error::TypeDb(e.to_string()))?;
                let Some(n_key) = row
                    .get("nKey")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                else {
                    continue;
                };
                let Some(b_key) = row
                    .get("bKey")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .map(ToOwned::to_owned)
                else {
                    continue;
                };
                if let Some(concept) = state.concepts.get_mut(n_key) {
                    concept.broader_keys.insert(b_key);
                }
            }
        }
    }

    // 7. Read intra-scheme conceptRelatedTo edges
    {
        let tx = driver
            .transaction(database, TransactionType::Read)
            .await
            .map_err(|e| Error::TypeDb(e.to_string()))?;
        let q = format!(
            "match $s isa ConceptScheme, has schemeKey {}; conceptInScheme (concept: $a, scheme: $s); conceptInScheme (concept: $b, scheme: $s); conceptRelatedTo (relatedConcept: $a, relatedConcept: $b); not {{ $a is $b; }}; $a has conceptKey $aKey; $b has conceptKey $bKey;\nselect $aKey, $bKey;",
            tql_str(scheme_key)
        );
        let answer = tx.query(q).await.map_err(|e| Error::TypeDb(e.to_string()))?;
        if let QueryAnswer::ConceptRowStream(_, mut stream) = answer {
            while let Some(row) = stream.next().await {
                let row = row.map_err(|e| Error::TypeDb(e.to_string()))?;
                let Some(a_key) = row
                    .get("aKey")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                else {
                    continue;
                };
                let Some(b_key) = row
                    .get("bKey")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                else {
                    continue;
                };
                state.related_pairs.insert(canonical_pair(a_key, b_key));
            }
        }
    }

    // 8. Read collections, conceptInCollection, and collectionInCollection
    {
        let tx = driver
            .transaction(database, TransactionType::Read)
            .await
            .map_err(|e| Error::TypeDb(e.to_string()))?;
        let q = format!(
            "match $s isa ConceptScheme, has schemeKey {}; collectionInScheme (schemeCollection: $col, owningScheme: $s); $col has collectionKey $colKey, has name $colName;\ntry {{ $col has description $desc; }};\ntry {{ $col has sourceUri $uri; }};\nselect $colKey, $colName, $desc, $uri;",
            tql_str(scheme_key)
        );
        let answer = tx.query(q).await.map_err(|e| Error::TypeDb(e.to_string()))?;
        if let QueryAnswer::ConceptRowStream(_, mut stream) = answer {
            while let Some(row) = stream.next().await {
                let row = row.map_err(|e| Error::TypeDb(e.to_string()))?;
                let Some(col_key) = row
                    .get("colKey")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .map(ToOwned::to_owned)
                else {
                    continue;
                };
                let name = row
                    .get("colName")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .unwrap_or_default()
                    .to_string();
                let desc = row
                    .get("desc")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .map(ToOwned::to_owned);
                let uri = row
                    .get("uri")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .map(ToOwned::to_owned);
                state.collections.insert(
                    col_key.clone(),
                    ExistingCollectionState {
                        collection_key: col_key,
                        name,
                        description: desc,
                        source_uri: uri,
                        ..ExistingCollectionState::default()
                    },
                );
            }
        }
    }

    if !state.collections.is_empty() {
        let tx = driver
            .transaction(database, TransactionType::Read)
            .await
            .map_err(|e| Error::TypeDb(e.to_string()))?;
        let q = format!(
            "match $s isa ConceptScheme, has schemeKey {}; collectionInScheme (schemeCollection: $col, owningScheme: $s); $col has collectionKey $colKey;\n{{\n  conceptInCollection (collectedConcept: $c, memberCollection: $col); $c has conceptKey $memberKey; let $kind = \"concept\";\n}} or {{\n  collectionInCollection (subCollection: $sub, parentCollection: $col); $sub has collectionKey $memberKey; let $kind = \"subCollection\";\n}};\nselect $colKey, $kind, $memberKey;",
            tql_str(scheme_key)
        );
        let answer = tx.query(q).await.map_err(|e| Error::TypeDb(e.to_string()))?;
        if let QueryAnswer::ConceptRowStream(_, mut stream) = answer {
            while let Some(row) = stream.next().await {
                let row = row.map_err(|e| Error::TypeDb(e.to_string()))?;
                let Some(col_key) = row
                    .get("colKey")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                else {
                    continue;
                };
                let Some(kind) = row
                    .get("kind")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                else {
                    continue;
                };
                let Some(member_key) = row
                    .get("memberKey")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .map(ToOwned::to_owned)
                else {
                    continue;
                };
                if let Some(col) = state.collections.get_mut(col_key) {
                    match kind {
                        "concept" => {
                            col.member_concept_keys.insert(member_key);
                        }
                        "subCollection" => {
                            col.sub_collection_keys.insert(member_key);
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    // 9. Read outgoing conceptCrosswalk links owned by concepts in this scheme
    {
        let tx = driver
            .transaction(database, TransactionType::Read)
            .await
            .map_err(|e| Error::TypeDb(e.to_string()))?;
        let q = format!(
            "match $s isa ConceptScheme, has schemeKey {}; conceptInScheme (concept: $src, scheme: $s);\n$xw isa conceptCrosswalk, links (sourceConcept: $src, targetConcept: $dst, strength: $str);\n$src has conceptKey $srcKey;\n$dst has conceptKey $dstKey, has sourceUri $dstUri;\n$str has name $strName;\ntry {{ $xw has crosswalkRationale $rat; }};\ntry {{ conceptInScheme (concept: $dst, scheme: $dstScheme); $dstScheme has schemeKey $dstSchemeKey; }};\nselect $srcKey, $dstKey, $dstUri, $strName, $rat, $dstSchemeKey;",
            tql_str(scheme_key)
        );
        let answer = tx.query(q).await.map_err(|e| Error::TypeDb(e.to_string()))?;
        if let QueryAnswer::ConceptRowStream(_, mut stream) = answer {
            while let Some(row) = stream.next().await {
                let row = row.map_err(|e| Error::TypeDb(e.to_string()))?;
                let Some(src_key) = row
                    .get("srcKey")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .map(ToOwned::to_owned)
                else {
                    continue;
                };
                let Some(dst_key) = row
                    .get("dstKey")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .map(ToOwned::to_owned)
                else {
                    continue;
                };
                let Some(dst_uri) = row
                    .get("dstUri")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .map(ToOwned::to_owned)
                else {
                    continue;
                };
                let Some(strength) = row
                    .get("strName")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .and_then(CrosswalkStrengthKind::parse)
                else {
                    continue;
                };
                let rationale = row
                    .get("rat")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .map(ToOwned::to_owned);
                let dst_in_scheme = row
                    .get("dstSchemeKey")
                    .map_err(|e| Error::TypeDb(e.to_string()))?
                    .and_then(|c| c.try_get_string())
                    .is_some();
                let target_is_placeholder =
                    !dst_in_scheme && dst_key.starts_with(UNRESOLVED_CONCEPT_PREFIX);

                state.outgoing_crosswalks.insert(ExistingCrosswalkState {
                    source_concept_key: src_key,
                    target_concept_key: dst_key,
                    target_source_uri: dst_uri,
                    strength,
                    rationale,
                    target_is_placeholder,
                });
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

    #[test]
    fn detects_importer_archived_definition_history_notes() {
        assert!(is_archived_definition_history_note(
            "3.0 definition: A flaw in software."
        ));
        assert!(is_archived_definition_history_note(
            "v1.2.3 definition: Old meaning."
        ));
        assert!(is_archived_definition_history_note(
            "previous definition: Old meaning."
        ));
        assert!(!is_archived_definition_history_note(
            "Initial draft created in 2024."
        ));
        assert!(!is_archived_definition_history_note(
            "Changed definition: clarified wording."
        ));
    }
}
