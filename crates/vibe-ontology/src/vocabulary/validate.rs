//! SKOS integrity validation & remediation (S13, S27, S46, and cycle detection).
//!
//! Per `skos-vocabularies-design.md` (Amendments `one-avvo.6.6`):
//! - **S13 (label disjointness):** deduplicates any `altLabel` equal to `prefLabel`
//!   and any `hiddenLabel` equal to `prefLabel` or `altLabel` before emitting TypeQL.
//! - **S27 (`skos:related` vs `skos:broaderTransitive`):** flags pairs that are
//!   simultaneously associatively related and hierarchically related.
//! - **S46 (`skos:exactMatch` vs `broadMatch`/`narrowMatch`/`relatedMatch`):** flags
//!   concept pairs carrying both `exactMatch` and a conflicting mapping strength.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use super::ir::{
    CrosswalkStrengthKind, FindingSeverity, ValidationFinding, ValidationReport,
    VocabularySchemeIr,
};

/// Run S13 label deduplication (mutating the IR cleanly) and S27 / S46 / cycle
/// integrity checks on a [`VocabularySchemeIr`].
pub fn validate_and_remediate(scheme: &mut VocabularySchemeIr) -> ValidationReport {
    let mut report = ValidationReport::default();

    // Carry forward any parse-time warnings (e.g. S9, S37, S14).
    report.findings.extend(scheme.parse_warnings.clone());

    // ── S13: Label disjointness deduplication ──────────────────────────────
    for concept in scheme.concepts.values_mut() {
        let mut removed_for_concept = Vec::new();
        if let Some(ref pref) = concept.pref_label {
            if concept.alt_labels.remove(pref) {
                removed_for_concept.push(format!("altLabel '{pref}' (matched prefLabel)"));
            }
            if concept.hidden_labels.remove(pref) {
                removed_for_concept.push(format!("hiddenLabel '{pref}' (matched prefLabel)"));
            }
        }
        let overlapping_hidden: Vec<String> = concept
            .hidden_labels
            .intersection(&concept.alt_labels)
            .cloned()
            .collect();
        for lbl in overlapping_hidden {
            concept.hidden_labels.remove(&lbl);
            removed_for_concept.push(format!("hiddenLabel '{lbl}' (matched altLabel)"));
        }
        if !removed_for_concept.is_empty() {
            report.s13_deduplicated_count += removed_for_concept.len();
            report.findings.push(ValidationFinding {
                code: "S13".to_string(),
                severity: FindingSeverity::Info,
                message: format!(
                    "deduplicated {} overlapping label(s) on '{}': {}",
                    removed_for_concept.len(),
                    concept.concept_key,
                    removed_for_concept.join(", ")
                ),
                concept_key: Some(concept.concept_key.clone()),
                related_concept_key: None,
            });
        }
    }

    // ── Build broader_transitive closure & check hierarchy cycles ──────────
    let mut broader_closure: HashMap<&str, HashSet<&str>> = HashMap::new();
    for start_key in scheme.concepts.keys() {
        let mut ancestors: HashSet<&str> = HashSet::new();
        let mut queue: VecDeque<&str> = VecDeque::new();
        if let Some(c) = scheme.concepts.get(start_key) {
            for parent in &c.broader_keys {
                if scheme.concepts.contains_key(parent) {
                    queue.push_back(parent.as_str());
                }
            }
        }
        let mut has_cycle = false;
        while let Some(curr) = queue.pop_front() {
            if curr == start_key.as_str() {
                has_cycle = true;
                continue;
            }
            if ancestors.insert(curr) {
                if let Some(parent_concept) = scheme.concepts.get(curr) {
                    for next in &parent_concept.broader_keys {
                        if scheme.concepts.contains_key(next) {
                            queue.push_back(next.as_str());
                        }
                    }
                }
            }
        }
        if has_cycle {
            report.findings.push(ValidationFinding {
                code: "CYCLE".to_string(),
                severity: FindingSeverity::Warning,
                message: format!(
                    "concept '{}' participates in a broader/narrower cycle",
                    start_key
                ),
                concept_key: Some(start_key.clone()),
                related_concept_key: None,
            });
        }
        broader_closure.insert(start_key.as_str(), ancestors);
    }

    // ── S27: skos:related disjoint with skos:broaderTransitive ─────────────
    let mut reported_s27_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    for (key, concept) in &scheme.concepts {
        for related in &concept.related_keys {
            let pair = canonical_pair(key, related);
            if reported_s27_pairs.contains(&pair) {
                continue;
            }
            let related_is_ancestor = broader_closure
                .get(key.as_str())
                .is_some_and(|anc| anc.contains(related.as_str()));
            let key_is_ancestor = broader_closure
                .get(related.as_str())
                .is_some_and(|anc| anc.contains(key.as_str()));
            if related_is_ancestor || key_is_ancestor {
                reported_s27_pairs.insert(pair.clone());
                report.s27_conflict_count += 1;
                report.findings.push(ValidationFinding {
                    code: "S27".to_string(),
                    severity: FindingSeverity::Warning,
                    message: format!(
                        "SKOS S27 conflict: '{}' and '{}' are linked by both skos:related and broaderTransitive",
                        pair.0, pair.1
                    ),
                    concept_key: Some(pair.0),
                    related_concept_key: Some(pair.1),
                });
            }
        }
    }

    // ── S46: exactMatch disjoint with broadMatch / narrowMatch / relatedMatch
    // Group crosswalk strengths by unordered (source_uri, target_uri) pair.
    let key_to_uri: HashMap<&str, &str> = scheme
        .concepts
        .iter()
        .map(|(k, c)| (k.as_str(), c.source_uri.as_str()))
        .collect();
    let uri_to_key: HashMap<&str, &str> = scheme
        .concepts
        .iter()
        .map(|(k, c)| (c.source_uri.as_str(), k.as_str()))
        .collect();

    let mut pair_strengths: BTreeMap<(String, String), BTreeSet<CrosswalkStrengthKind>> =
        BTreeMap::new();
    for xw in &scheme.crosswalks {
        let src_id = key_to_uri
            .get(xw.source_concept_key.as_str())
            .copied()
            .unwrap_or(xw.source_concept_key.as_str());
        let pair = canonical_pair(src_id, &xw.target_uri);
        pair_strengths.entry(pair).or_default().insert(xw.strength);
    }

    for ((u1, u2), strengths) in pair_strengths {
        if strengths.contains(&CrosswalkStrengthKind::ExactMatch) {
            for conflict in [
                CrosswalkStrengthKind::BroadMatch,
                CrosswalkStrengthKind::NarrowMatch,
                CrosswalkStrengthKind::RelatedMatch,
            ] {
                if strengths.contains(&conflict) {
                    let k1 = uri_to_key
                        .get(u1.as_str())
                        .copied()
                        .unwrap_or(u1.as_str())
                        .to_string();
                    let k2 = uri_to_key
                        .get(u2.as_str())
                        .copied()
                        .unwrap_or(u2.as_str())
                        .to_string();
                    report.s46_conflict_count += 1;
                    report.findings.push(ValidationFinding {
                        code: "S46".to_string(),
                        severity: FindingSeverity::Warning,
                        message: format!(
                            "SKOS S46 conflict: '{}' and '{}' have both exactMatch and {}",
                            k1,
                            k2,
                            conflict.as_str()
                        ),
                        concept_key: Some(k1),
                        related_concept_key: Some(k2),
                    });
                }
            }
        }
    }

    report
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
    use crate::vocabulary::ir::ParseOptions;
    use crate::vocabulary::rdf::rdf_graph_to_vocabulary_ir;
    use crate::vocabulary::turtle::parse_turtle;

    #[test]
    fn deduplicates_s13_and_detects_s27_and_s46() {
        let ttl = r#"
@prefix skos: <http://www.w3.org/2004/02/skos/core#> .
@prefix ex:   <http://example.org/vocab#> .

ex:Scheme a skos:ConceptScheme ; skos:prefLabel "Test"@en .

ex:Parent a skos:Concept ;
    skos:prefLabel "Parent"@en ;
    skos:topConceptOf ex:Scheme .

ex:Child a skos:Concept ;
    skos:prefLabel "Defect"@en ;
    skos:altLabel "Defect"@en, "Bug"@en ;
    skos:hiddenLabel "Defect"@en, "Bug"@en, "glitch"@en ;
    skos:broader ex:Parent ;
    skos:related ex:Parent ;
    skos:exactMatch <http://other.org/Issue> ;
    skos:broadMatch <http://other.org/Issue> .
"#;

        let graph = parse_turtle(ttl, None).unwrap();
        let mut opts = ParseOptions::with_default_language();
        opts.scheme_key = Some("ex".into());
        let mut ir = rdf_graph_to_vocabulary_ir(&graph, "ex", &opts).unwrap();
        let report = validate_and_remediate(&mut ir);

        // S13: altLabel "Defect" removed, hiddenLabel "Defect" and "Bug" removed
        let child = &ir.concepts["ex:Child"];
        assert_eq!(child.pref_label.as_deref(), Some("Defect"));
        assert_eq!(child.alt_labels, BTreeSet::from(["Bug".to_string()]));
        assert_eq!(child.hidden_labels, BTreeSet::from(["glitch".to_string()]));
        assert_eq!(report.s13_deduplicated_count, 3);

        // S27: Child related to broader Parent
        assert_eq!(report.s27_conflict_count, 1);
        // S46: Child has both exactMatch and broadMatch to http://other.org/Issue
        assert_eq!(report.s46_conflict_count, 1);
        assert!(report.has_strict_failures());
    }
}
