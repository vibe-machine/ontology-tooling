//! JSON Schema vocabulary adapter (e.g. `cdevents-spec/schemas/` and `schemas/_defs/`).
//!
//! Accepts either a single JSON Schema `.json` file or a directory tree of JSON Schema
//! files, normalizing subjects, events, and `$defs`/`definitions` into a
//! [`VocabularySchemeIr`] with `importMode: "ontology-glossary-projection"` and every
//! harvested concept tagged `SourceConstruct: json-schema`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::error::{Error, Result};

use super::ir::{
    humanize_identifier, iri_local_name, slugify, CrosswalkIr, CrosswalkStrengthKind,
    GoverningBodySpec, ImportMode, ParseOptions, SourceConstructKind, VocabularyCollectionIr,
    VocabularyConceptIr, VocabularySchemeIr,
};

#[derive(Debug)]
struct LoadedSchemaFile {
    path: PathBuf,
    relative_group: Option<String>,
    stem: String,
    doc: Value,
}

/// Parse one or more JSON Schema files (or directories of JSON Schema files) into
/// a normalized [`VocabularySchemeIr`].
pub fn parse_json_schema_paths(
    inputs: &[PathBuf],
    options: &ParseOptions,
) -> Result<VocabularySchemeIr> {
    let mut files = Vec::new();
    for input in inputs {
        collect_json_files(input, input, &mut files)?;
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    if files.is_empty() {
        return Err(Error::Invalid(
            "no JSON Schema (.json) files found in input".to_string(),
        ));
    }

    let default_stem = inputs
        .first()
        .and_then(|p| p.file_stem())
        .and_then(|s| s.to_str())
        .unwrap_or("json-schema");

    parse_loaded_schemas(&files, default_stem, options)
}

/// Parse a single JSON Schema document from a string (useful for unit tests and embedding).
pub fn parse_json_schema_str(
    input: &str,
    default_stem: &str,
    options: &ParseOptions,
) -> Result<VocabularySchemeIr> {
    let doc: Value = serde_json::from_str(input)
        .map_err(|e| Error::Invalid(format!("JSON Schema parse error: {e}")))?;
    let loaded = vec![LoadedSchemaFile {
        path: PathBuf::from(format!("{default_stem}.json")),
        relative_group: None,
        stem: default_stem.to_string(),
        doc,
    }];
    parse_loaded_schemas(&loaded, default_stem, options)
}

fn collect_json_files(
    root: &Path,
    current: &Path,
    out: &mut Vec<LoadedSchemaFile>,
) -> Result<()> {
    if current.is_file() {
        if current
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        {
            let text = std::fs::read_to_string(current).map_err(|source| Error::Io {
                path: current.to_path_buf(),
                source,
            })?;
            let doc: Value = serde_json::from_str(&text).map_err(|source| Error::Json {
                path: current.to_path_buf(),
                source,
            })?;
            let relative_group = current
                .parent()
                .and_then(|p| p.strip_prefix(root).ok())
                .and_then(|rel| {
                    let s = rel.to_string_lossy().replace('\\', "/");
                    let trimmed = s.trim_matches('/');
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    }
                });
            let stem = current
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("schema")
                .to_string();
            out.push(LoadedSchemaFile {
                path: current.to_path_buf(),
                relative_group,
                stem,
                doc,
            });
        }
        return Ok(());
    }

    if current.is_dir() {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(current)
            .map_err(|source| Error::Io {
                path: current.to_path_buf(),
                source,
            })?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        entries.sort();
        for entry in entries {
            collect_json_files(root, &entry, out)?;
        }
        return Ok(());
    }

    Err(Error::Invalid(format!(
        "JSON Schema input path does not exist: {}",
        current.display()
    )))
}

fn parse_loaded_schemas(
    files: &[LoadedSchemaFile],
    default_stem: &str,
    options: &ParseOptions,
) -> Result<VocabularySchemeIr> {
    let preferred_lang = if options.language.trim().is_empty() {
        "en"
    } else {
        options.language.trim()
    };

    let all_ids: Vec<&str> = files
        .iter()
        .filter_map(|f| f.doc.get("$id").and_then(Value::as_str))
        .collect();

    let scheme_key = options.scheme_key.clone().unwrap_or_else(|| {
        if all_ids.iter().any(|id| id.contains("cdevents.dev")) {
            "cdevents".to_string()
        } else {
            slugify(default_stem)
        }
    });

    let scheme_version = options
        .scheme_version
        .clone()
        .or_else(|| {
            files
                .iter()
                .find_map(|f| f.doc.get("version").and_then(Value::as_str))
                .map(ToOwned::to_owned)
        })
        .or_else(|| infer_version_from_ids(&all_ids))
        .unwrap_or_else(|| "1.0.0".to_string());

    let scheme_source_uri = options
        .source_uri
        .clone()
        .or_else(|| infer_common_base_uri(&all_ids))
        .unwrap_or_else(|| format!("urn:vocabulary:{scheme_key}"));

    let scheme_name = options
        .name
        .clone()
        .or_else(|| {
            if files.len() == 1 {
                files[0]
                    .doc
                    .get("title")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            } else if scheme_key == "cdevents" {
                Some("CDEvents Specification".to_string())
            } else {
                None
            }
        })
        .unwrap_or_else(|| humanize_identifier(&scheme_key));

    let scheme_description = if files.len() == 1 {
        files[0]
            .doc
            .get("description")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    } else {
        Some(format!(
            "JSON Schema vocabulary harvested from {} schema files.",
            files.len()
        ))
    };

    let governing_body = options.governing_body.as_ref().and_then(|name| {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(GoverningBodySpec {
                organization_id: options
                    .governing_body_id
                    .clone()
                    .unwrap_or_else(|| format!("org-{}", slugify(trimmed))),
                name: trimmed.to_string(),
                source_uri: options.governing_body_uri.clone(),
            })
        }
    });

    let mut concepts: BTreeMap<String, VocabularyConceptIr> = BTreeMap::new();
    let mut collections: BTreeMap<String, VocabularyCollectionIr> = BTreeMap::new();
    let mut crosswalks: BTreeSet<CrosswalkIr> = BTreeSet::new();
    // Track `$id` / `#/$defs/Name` -> concept_key for `$ref` hierarchy links
    let mut uri_to_key: HashMap<String, String> = HashMap::new();
    let mut pending_broader_refs: Vec<(String, String)> = Vec::new();
    let mut pending_subject_parents: Vec<(String, String)> = Vec::new();

    for file in files {
        let Some(root_obj) = file.doc.as_object() else {
            continue;
        };

        let doc_id = root_obj
            .get("$id")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                let base = scheme_source_uri.trim_end_matches(['/', '#']);
                format!("{base}/{}", file.stem)
            });

        let has_root_concept_fields = root_obj.contains_key("$id")
            || root_obj.contains_key("title")
            || root_obj.contains_key("properties");

        let root_local_id = derive_schema_local_id(root_obj, &doc_id, &file.stem);
        let root_key = allocate_key(&scheme_key, &root_local_id, &concepts);

        if has_root_concept_fields {
            let mut concept = extract_concept_from_schema_obj(
                &root_key,
                &doc_id,
                root_obj,
                &root_local_id,
                &mut crosswalks,
            );

            // Detect CDEvents event type notation (`properties.context.properties.type.const` or 1-element `enum`)
            if let Some(event_type) = extract_cdevents_event_type(root_obj) {
                concept.notations.insert(event_type);
            }

            // Detect CDEvents subject type (`properties.subject.properties.type.const` or 1-element `enum`)
            if let Some(subject_type) = extract_cdevents_subject_type(root_obj) {
                pending_subject_parents.push((root_key.clone(), subject_type));
            }

            // Collect `allOf` `$ref` parents
            for ref_uri in extract_allof_refs(root_obj, &doc_id) {
                pending_broader_refs.push((root_key.clone(), ref_uri));
            }

            // Group by subdirectory (e.g. `_defs` or subject folders) or `x-collection`
            let group_name = root_obj
                .get("x-collection")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .or_else(|| file.relative_group.clone());
            if let Some(group) = group_name {
                add_to_collection(&scheme_key, &group, &root_key, &mut collections);
            }

            uri_to_key.insert(doc_id.clone(), root_key.clone());
            concepts.insert(root_key.clone(), concept);
        }

        // Harvest `$defs` and `definitions`
        for defs_field in ["$defs", "definitions"] {
            if let Some(defs_map) = root_obj.get(defs_field).and_then(Value::as_object) {
                let mut def_names: Vec<&String> = defs_map.keys().collect();
                def_names.sort();
                for def_name in def_names {
                    let Some(def_obj) = defs_map.get(def_name).and_then(Value::as_object) else {
                        continue;
                    };
                    let def_uri = def_obj
                        .get("$id")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| format!("{doc_id}#/{defs_field}/{def_name}"));
                    let def_key = allocate_key(&scheme_key, def_name, &concepts);
                    let concept = extract_concept_from_schema_obj(
                        &def_key,
                        &def_uri,
                        def_obj,
                        def_name,
                        &mut crosswalks,
                    );
                    for ref_uri in extract_allof_refs(def_obj, &doc_id) {
                        pending_broader_refs.push((def_key.clone(), ref_uri));
                    }
                    if let Some(group) = def_obj
                        .get("x-collection")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned)
                        .or_else(|| file.relative_group.clone())
                    {
                        add_to_collection(&scheme_key, &group, &def_key, &mut collections);
                    }
                    uri_to_key.insert(def_uri, def_key.clone());
                    uri_to_key.insert(format!("#/{defs_field}/{def_name}"), def_key.clone());
                    concepts.insert(def_key, concept);
                }
            }
        }
    }

    // Materialize CDEvents subject concepts and link event concepts -> subject concepts
    for (event_key, subject_type) in pending_subject_parents {
        let subject_local = capitalize_first(&subject_type);
        let subject_key = find_existing_subject_key(&scheme_key, &subject_type, &subject_local, &concepts)
            .unwrap_or_else(|| {
                let key = format!("{scheme_key}:{subject_local}");
                let base = scheme_source_uri.trim_end_matches(['/', '#']);
                let uri = format!("{base}/{subject_type}");
                concepts.entry(key.clone()).or_insert_with(|| VocabularyConceptIr {
                    concept_key: key.clone(),
                    source_uri: uri.clone(),
                    source_construct: SourceConstructKind::JsonSchema,
                    pref_label: Some(humanize_identifier(&subject_local)),
                    alt_labels: BTreeSet::new(),
                    hidden_labels: BTreeSet::new(),
                    notations: BTreeSet::new(),
                    definition: Some(format!(
                        "CDEvents subject '{subject_type}' grouping lifecycle events."
                    )),
                    scope_notes: BTreeSet::new(),
                    examples: BTreeSet::new(),
                    vocabulary_notes: BTreeSet::new(),
                    editorial_notes: BTreeSet::new(),
                    history_notes: BTreeSet::new(),
                    change_notes: BTreeSet::new(),
                    deprecated: false,
                    is_top_concept: false,
                    broader_keys: BTreeSet::new(),
                    related_keys: BTreeSet::new(),
                });
                uri_to_key.entry(uri).or_insert_with(|| key.clone());
                key
            });

        if subject_key != event_key {
            if let Some(ev) = concepts.get_mut(&event_key) {
                ev.broader_keys.insert(subject_key.clone());
            }
        }
    }

    // Resolve `allOf` `$ref` broader edges
    for (child_key, ref_uri) in pending_broader_refs {
        if let Some(parent_key) = uri_to_key.get(&ref_uri) {
            if parent_key != &child_key {
                if let Some(child) = concepts.get_mut(&child_key) {
                    child.broader_keys.insert(parent_key.clone());
                }
            }
        }
    }

    // Resolve in-scheme crosswalk target keys when available
    let resolved_crosswalks: BTreeSet<CrosswalkIr> = crosswalks
        .into_iter()
        .map(|mut xw| {
            if xw.target_concept_key.is_none() {
                xw.target_concept_key = uri_to_key.get(&xw.target_uri).cloned();
            }
            xw
        })
        .collect();

    // Mark root concepts (no broader parent) as top concepts
    for concept in concepts.values_mut() {
        if concept.broader_keys.is_empty() {
            concept.is_top_concept = true;
        }
    }

    if concepts.is_empty() {
        return Err(Error::Invalid(
            "no vocabulary concepts could be extracted from JSON Schema input".to_string(),
        ));
    }

    let domains: BTreeSet<String> = options
        .domains
        .iter()
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty())
        .collect();

    Ok(VocabularySchemeIr {
        scheme_key,
        name: scheme_name,
        scheme_version,
        source_uri: scheme_source_uri,
        description: scheme_description,
        default_language: preferred_lang.to_string(),
        import_mode: options
            .import_mode
            .unwrap_or(ImportMode::OntologyGlossaryProjection),
        domains,
        governing_body,
        concepts,
        collections,
        crosswalks: resolved_crosswalks,
        parse_warnings: Vec::new(),
    })
}

fn extract_concept_from_schema_obj(
    concept_key: &str,
    source_uri: &str,
    obj: &serde_json::Map<String, Value>,
    fallback_local_id: &str,
    crosswalks: &mut BTreeSet<CrosswalkIr>,
) -> VocabularyConceptIr {
    let pref_label = obj
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| Some(humanize_identifier(fallback_local_id)));

    let definition = obj
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let mut alt_labels = BTreeSet::new();
    for key in ["x-altLabel", "x-synonyms"] {
        collect_string_field(obj.get(key), &mut alt_labels);
    }

    let mut hidden_labels = BTreeSet::new();
    collect_string_field(obj.get("x-hiddenLabel"), &mut hidden_labels);

    let mut notations = BTreeSet::new();
    for key in ["x-notation", "notation"] {
        collect_string_field(obj.get(key), &mut notations);
    }

    let mut scope_notes = BTreeSet::new();
    for key in ["$comment", "x-scopeNote"] {
        collect_string_field(obj.get(key), &mut scope_notes);
    }

    let mut examples = BTreeSet::new();
    if let Some(Value::Array(items)) = obj.get("examples") {
        for item in items {
            if let Some(s) = item.as_str() {
                let t = s.trim();
                if !t.is_empty() {
                    examples.insert(t.to_string());
                }
            }
        }
    }

    let deprecated = obj
        .get("deprecated")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mapping_fields: &[(&str, CrosswalkStrengthKind)] = &[
        ("x-skos-exactMatch", CrosswalkStrengthKind::ExactMatch),
        ("x-skos-closeMatch", CrosswalkStrengthKind::CloseMatch),
        ("x-skos-broadMatch", CrosswalkStrengthKind::BroadMatch),
        ("x-skos-narrowMatch", CrosswalkStrengthKind::NarrowMatch),
        ("x-skos-relatedMatch", CrosswalkStrengthKind::RelatedMatch),
    ];
    for &(field, strength) in mapping_fields {
        let mut uris = BTreeSet::new();
        collect_string_field(obj.get(field), &mut uris);
        for target_uri in uris {
            if target_uri != source_uri {
                crosswalks.insert(CrosswalkIr {
                    source_concept_key: concept_key.to_string(),
                    target_uri,
                    target_concept_key: None,
                    strength,
                    rationale: None,
                });
            }
        }
    }

    VocabularyConceptIr {
        concept_key: concept_key.to_string(),
        source_uri: source_uri.to_string(),
        source_construct: SourceConstructKind::JsonSchema,
        pref_label,
        alt_labels,
        hidden_labels,
        notations,
        definition,
        scope_notes,
        examples,
        vocabulary_notes: BTreeSet::new(),
        editorial_notes: BTreeSet::new(),
        history_notes: BTreeSet::new(),
        change_notes: BTreeSet::new(),
        deprecated,
        is_top_concept: false,
        broader_keys: BTreeSet::new(),
        related_keys: BTreeSet::new(),
    }
}

fn collect_string_field(val: Option<&Value>, out: &mut BTreeSet<String>) {
    match val {
        Some(Value::String(s)) => {
            let t = s.trim();
            if !t.is_empty() {
                out.insert(t.to_string());
            }
        }
        Some(Value::Array(items)) => {
            for item in items {
                if let Some(s) = item.as_str() {
                    let t = s.trim();
                    if !t.is_empty() {
                        out.insert(t.to_string());
                    }
                }
            }
        }
        _ => {}
    }
}

fn extract_cdevents_event_type(obj: &serde_json::Map<String, Value>) -> Option<String> {
    let type_prop = obj
        .get("properties")?
        .get("context")?
        .get("properties")?
        .get("type")?;
    extract_const_or_single_enum(type_prop)
}

fn extract_cdevents_subject_type(obj: &serde_json::Map<String, Value>) -> Option<String> {
    let type_prop = obj
        .get("properties")?
        .get("subject")?
        .get("properties")?
        .get("type")?;
    extract_const_or_single_enum(type_prop)
}

fn extract_const_or_single_enum(node: &Value) -> Option<String> {
    if let Some(s) = node.get("const").and_then(Value::as_str) {
        let t = s.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    if let Some(arr) = node.get("enum").and_then(Value::as_array) {
        if arr.len() == 1 {
            if let Some(s) = arr[0].as_str() {
                let t = s.trim();
                if !t.is_empty() {
                    return Some(t.to_string());
                }
            }
        }
    }
    None
}

fn extract_allof_refs(obj: &serde_json::Map<String, Value>, doc_id: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(Value::Array(items)) = obj.get("allOf") {
        for item in items {
            if let Some(r) = item.get("$ref").and_then(Value::as_str) {
                if r.starts_with('#') {
                    out.push(format!("{doc_id}{r}"));
                    out.push(r.to_string());
                } else {
                    out.push(r.to_string());
                }
            }
        }
    }
    out
}

fn add_to_collection(
    scheme_key: &str,
    group_name: &str,
    concept_key: &str,
    collections: &mut BTreeMap<String, VocabularyCollectionIr>,
) {
    let slug = slugify(group_name);
    let col_key = format!("{scheme_key}:col-{slug}");
    let entry = collections
        .entry(col_key.clone())
        .or_insert_with(|| VocabularyCollectionIr {
            collection_key: col_key,
            name: humanize_identifier(group_name.trim_start_matches('_')),
            description: Some(format!("JSON Schema collection for '{group_name}'.")),
            source_uri: None,
            member_concept_keys: BTreeSet::new(),
            sub_collection_keys: BTreeSet::new(),
        });
    entry.member_concept_keys.insert(concept_key.to_string());
}

fn derive_schema_local_id(
    obj: &serde_json::Map<String, Value>,
    doc_id: &str,
    stem: &str,
) -> String {
    if obj.contains_key("$id") {
        let local = iri_local_name(doc_id);
        let stripped = local.strip_suffix(".json").unwrap_or(&local);
        if !stripped.is_empty() {
            return stripped.to_string();
        }
    }
    stem.to_string()
}

fn allocate_key(
    scheme_key: &str,
    local_id: &str,
    existing: &BTreeMap<String, VocabularyConceptIr>,
) -> String {
    let base = format!("{scheme_key}:{local_id}");
    if !existing.contains_key(&base) {
        return base;
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{base}-{n}");
        if !existing.contains_key(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

fn find_existing_subject_key(
    scheme_key: &str,
    raw_subject: &str,
    cap_subject: &str,
    concepts: &BTreeMap<String, VocabularyConceptIr>,
) -> Option<String> {
    [
        format!("{scheme_key}:{cap_subject}"),
        format!("{scheme_key}:{raw_subject}"),
    ]
    .into_iter()
    .find(|cand| concepts.contains_key(cand))
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn infer_version_from_ids(ids: &[&str]) -> Option<String> {
    // Match semver-like path segment such as `/0.4.1/` or `/0.4/`
    for id in ids {
        for seg in id.split('/') {
            let trimmed = seg.trim_start_matches('v');
            if !trimmed.is_empty()
                && trimmed.contains('.')
                && trimmed
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == '.')
            {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn infer_common_base_uri(ids: &[&str]) -> Option<String> {
    let first = *ids.first()?;
    if ids.len() == 1 {
        return Some(first.to_string());
    }
    let mut prefix = first.to_string();
    for id in &ids[1..] {
        let common_len = prefix
            .bytes()
            .zip(id.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        let mut cut = common_len;
        while cut > 0 && !prefix.is_char_boundary(cut) {
            cut -= 1;
        }
        prefix.truncate(cut);
    }
    if let Some((dir, _)) = prefix.rsplit_once('/') {
        if dir.contains("://") {
            return Some(format!("{dir}/"));
        }
    }
    Some(first.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cdevents_json_schema_directory_with_defs_and_subjects() {
        let dir = tempfile::tempdir().unwrap();
        let defs_dir = dir.path().join("_defs");
        std::fs::create_dir_all(&defs_dir).unwrap();

        std::fs::write(
            dir.path().join("incidentreported.json"),
            r#"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "$id": "https://cdevents.dev/0.4.1/schema/incident-reported-event",
  "title": "Incident Reported Event",
  "description": "Emitted when an unplanned service disruption or defect incident is reported.",
  "x-altLabel": ["Production Bug Event"],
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
            defs_dir.join("customdata.json"),
            r#"{
  "$id": "https://cdevents.dev/0.4.1/schema/_defs/customdata",
  "title": "Custom Data",
  "description": "Arbitrary payload attached to a CDEvent.",
  "$defs": {
    "ArtifactRef": {
      "title": "Artifact Reference",
      "description": "Reference to a build or release artifact."
    }
  }
}"#,
        )
        .unwrap();

        let mut opts = ParseOptions::with_default_language();
        opts.domains = vec!["software-engineering".into()];
        opts.governing_body = Some("Continuous Delivery Foundation".into());
        let ir = parse_json_schema_paths(&[dir.path().to_path_buf()], &opts).expect("parse");

        assert_eq!(ir.scheme_key, "cdevents");
        assert_eq!(ir.scheme_version, "0.4.1");
        assert_eq!(ir.import_mode, ImportMode::OntologyGlossaryProjection);
        assert!(ir.concepts.contains_key("cdevents:incident-reported-event"));
        assert!(ir.concepts.contains_key("cdevents:Incident"));
        assert!(ir.concepts.contains_key("cdevents:ArtifactRef"));

        let ev = &ir.concepts["cdevents:incident-reported-event"];
        assert_eq!(ev.source_construct, SourceConstructKind::JsonSchema);
        assert!(ev
            .notations
            .contains("dev.cdevents.incident.reported.0.2.0"));
        assert!(ev.broader_keys.contains("cdevents:Incident"));
        assert!(ir.concepts["cdevents:Incident"].is_top_concept);
        assert_eq!(ir.crosswalks.len(), 1);
        assert!(ir.collections.contains_key("cdevents:col-defs"));
    }
}
