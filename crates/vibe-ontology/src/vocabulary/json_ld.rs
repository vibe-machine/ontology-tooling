//! JSON-LD parser (`.jsonld`) producing an [`RdfGraph`].
//!
//! Supports `@context` (object, array, and well-known offline Schema.org / SKOS
//! defaults), `@vocab`, `@base`, `@language`, `@graph`, `@id`, `@type`, `@value`,
//! `@list`, `@set`, language maps (`@container: "@language"`), term `@type: "@id"`,
//! nested node objects (including SKOS-XL labels), and compact IRIs.

use std::collections::HashMap;

use serde_json::Value;

use crate::error::{Error, Result};

use super::rdf::{ns, resolve_iri, NodeKey, RdfGraph, RdfTerm};

/// Parse a JSON-LD document into an [`RdfGraph`].
pub fn parse_json_ld(input: &str, initial_base: Option<&str>) -> Result<RdfGraph> {
    let value: Value = serde_json::from_str(input)
        .map_err(|e| Error::Invalid(format!("JSON-LD parse error: {e}")))?;

    let mut emitter = JsonLdEmitter {
        graph: RdfGraph {
            triples: Vec::new(),
            base: initial_base.map(ToOwned::to_owned),
            prefixes: Default::default(),
        },
        bnode_counter: 0,
    };

    let mut ctx = Context::default();
    if let Some(base) = initial_base {
        ctx.base = Some(base.to_string());
    }
    emitter.process_value(&value, &ctx)?;
    Ok(emitter.graph)
}

#[derive(Debug, Clone, Default)]
struct TermDef {
    id: String,
    coerced_type: Option<String>,
    language: Option<String>,
    container: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct Context {
    vocab: Option<String>,
    base: Option<String>,
    language: Option<String>,
    terms: HashMap<String, TermDef>,
}

impl Context {
    fn apply(&mut self, ctx_val: &Value, prefixes_out: &mut std::collections::BTreeMap<String, String>) {
        match ctx_val {
            Value::Array(items) => {
                for item in items {
                    self.apply(item, prefixes_out);
                }
            }
            Value::String(url) => {
                // Offline defaults for well-known remote JSON-LD contexts
                if url.contains("schema.org") {
                    self.vocab = Some(ns::SCHEMA_HTTPS.to_string());
                    self.terms.insert(
                        "schema".into(),
                        TermDef {
                            id: ns::SCHEMA_HTTPS.to_string(),
                            ..Default::default()
                        },
                    );
                    self.terms.insert(
                        "rdfs".into(),
                        TermDef {
                            id: ns::RDFS.to_string(),
                            ..Default::default()
                        },
                    );
                    self.terms.insert(
                        "rdf".into(),
                        TermDef {
                            id: ns::RDF.to_string(),
                            ..Default::default()
                        },
                    );
                    self.terms.insert(
                        "owl".into(),
                        TermDef {
                            id: ns::OWL.to_string(),
                            ..Default::default()
                        },
                    );
                    self.terms.insert(
                        "skos".into(),
                        TermDef {
                            id: ns::SKOS.to_string(),
                            ..Default::default()
                        },
                    );
                }
            }
            Value::Object(map) => {
                // First pass: capture @vocab, @base, @language, and simple prefix strings
                if let Some(v) = map.get("@vocab") {
                    self.vocab = v.as_str().map(ToOwned::to_owned);
                }
                if let Some(b) = map.get("@base") {
                    self.base = b.as_str().map(ToOwned::to_owned);
                }
                if let Some(l) = map.get("@language") {
                    self.language = l.as_str().map(|s| s.to_ascii_lowercase());
                }
                for (k, v) in map {
                    if k.starts_with('@') {
                        continue;
                    }
                    if let Some(s) = v.as_str() {
                        self.terms.insert(
                            k.clone(),
                            TermDef {
                                id: s.to_string(),
                                ..Default::default()
                            },
                        );
                        if s.ends_with('#') || s.ends_with('/') {
                            prefixes_out.entry(k.clone()).or_insert_with(|| s.to_string());
                        }
                    }
                }
                // Second pass: expanded term definitions (may reference prefixes from pass 1)
                for (k, v) in map {
                    if k.starts_with('@') {
                        continue;
                    }
                    if let Some(obj) = v.as_object() {
                        let raw_id = obj
                            .get("@id")
                            .and_then(Value::as_str)
                            .unwrap_or(k.as_str());
                        let expanded_id = self.expand_iri(raw_id, true);
                        let coerced_type = obj.get("@type").and_then(Value::as_str).map(|t| {
                            if t.starts_with('@') {
                                t.to_string()
                            } else {
                                self.expand_iri(t, true)
                            }
                        });
                        let language = obj
                            .get("@language")
                            .and_then(Value::as_str)
                            .map(|s| s.to_ascii_lowercase());
                        let container = obj
                            .get("@container")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned);
                        self.terms.insert(
                            k.clone(),
                            TermDef {
                                id: expanded_id,
                                coerced_type,
                                language,
                                container,
                            },
                        );
                    }
                }
            }
            _ => {}
        }
    }

    fn expand_iri(&self, raw: &str, use_vocab: bool) -> String {
        if raw.starts_with("_:") {
            return raw.to_string();
        }
        // Direct term lookup
        if let Some(term) = self.terms.get(raw) {
            if term.id != raw && !term.id.contains("://") && term.id.contains(':') {
                return self.expand_compact(&term.id);
            }
            return term.id.clone();
        }
        // Compact IRI (`prefix:suffix`)
        if let Some((prefix, suffix)) = raw.split_once(':') {
            if !suffix.starts_with("//") {
                if let Some(term) = self.terms.get(prefix) {
                    return format!("{}{suffix}", term.id);
                }
                if let Some(builtin) = builtin_prefix(prefix) {
                    return format!("{builtin}{suffix}");
                }
            }
            return raw.to_string();
        }
        if use_vocab {
            if let Some(ref vocab) = self.vocab {
                return format!("{vocab}{raw}");
            }
        }
        resolve_iri(raw, self.base.as_deref())
    }

    fn expand_compact(&self, raw: &str) -> String {
        if let Some((prefix, suffix)) = raw.split_once(':') {
            if !suffix.starts_with("//") {
                if let Some(term) = self.terms.get(prefix) {
                    return format!("{}{suffix}", term.id);
                }
                if let Some(builtin) = builtin_prefix(prefix) {
                    return format!("{builtin}{suffix}");
                }
            }
        }
        raw.to_string()
    }
}

fn builtin_prefix(prefix: &str) -> Option<&'static str> {
    match prefix {
        "rdf" => Some(ns::RDF),
        "rdfs" => Some(ns::RDFS),
        "owl" => Some(ns::OWL),
        "skos" => Some(ns::SKOS),
        "skosxl" => Some(ns::SKOSXL),
        "dct" | "dcterms" => Some(ns::DCT),
        "dc" => Some(ns::DC),
        "foaf" => Some(ns::FOAF),
        "xsd" => Some(ns::XSD),
        "schema" => Some(ns::SCHEMA_HTTPS),
        _ => None,
    }
}

struct JsonLdEmitter {
    graph: RdfGraph,
    bnode_counter: u64,
}

impl JsonLdEmitter {
    fn next_blank(&mut self) -> NodeKey {
        self.bnode_counter += 1;
        NodeKey::Blank(format!("jld_b{}", self.bnode_counter))
    }

    fn process_value(&mut self, value: &Value, parent_ctx: &Context) -> Result<()> {
        match value {
            Value::Array(items) => {
                for item in items {
                    self.process_value(item, parent_ctx)?;
                }
            }
            Value::Object(obj) => {
                let mut ctx = parent_ctx.clone();
                if let Some(local_ctx) = obj.get("@context") {
                    ctx.apply(local_ctx, &mut self.graph.prefixes);
                    if self.graph.base.is_none() {
                        self.graph.base = ctx.base.clone();
                    }
                }
                if let Some(graph_val) = obj.get("@graph") {
                    self.process_value(graph_val, &ctx)?;
                } else {
                    self.process_node_object(obj, &ctx)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn process_node_object(
        &mut self,
        obj: &serde_json::Map<String, Value>,
        parent_ctx: &Context,
    ) -> Result<NodeKey> {
        let mut ctx = parent_ctx.clone();
        if let Some(local_ctx) = obj.get("@context") {
            ctx.apply(local_ctx, &mut self.graph.prefixes);
        }

        let subject = match obj.get("@id").and_then(Value::as_str) {
            Some(raw_id) if raw_id.starts_with("_:") => NodeKey::Blank(raw_id[2..].to_string()),
            Some(raw_id) => NodeKey::Iri(ctx.expand_iri(raw_id, false)),
            None => self.next_blank(),
        };

        if let Some(type_val) = obj.get("@type") {
            for t in iter_values(type_val) {
                if let Some(raw_type) = t.as_str() {
                    let type_iri = ctx.expand_iri(raw_type, true);
                    self.graph
                        .push(subject.clone(), ns::RDF_TYPE, RdfTerm::Iri(type_iri));
                }
            }
        }

        for (key, val) in obj {
            if key.starts_with('@') {
                continue;
            }
            let pred_iri = ctx.expand_iri(key, true);
            let term_def = ctx.terms.get(key);

            if term_def.and_then(|t| t.container.as_deref()) == Some("@language") {
                if let Some(lang_map) = val.as_object() {
                    for (lang_tag, lang_val) in lang_map {
                        for item in iter_values(lang_val) {
                            if let Some(text) = item.as_str() {
                                self.graph.push(
                                    subject.clone(),
                                    pred_iri.clone(),
                                    RdfTerm::literal(text, Some(lang_tag.to_string()), None),
                                );
                            }
                        }
                    }
                    continue;
                }
            }

            self.process_property_values(&subject, &pred_iri, val, term_def, &ctx)?;
        }

        Ok(subject)
    }

    fn process_property_values(
        &mut self,
        subject: &NodeKey,
        predicate: &str,
        val: &Value,
        term_def: Option<&TermDef>,
        ctx: &Context,
    ) -> Result<()> {
        match val {
            Value::Null => {}
            Value::Array(items) => {
                for item in items {
                    self.process_property_values(subject, predicate, item, term_def, ctx)?;
                }
            }
            Value::Object(map) => {
                if let Some(set_val) = map.get("@set") {
                    return self.process_property_values(subject, predicate, set_val, term_def, ctx);
                }
                if let Some(list_val) = map.get("@list") {
                    let mut list_terms = Vec::new();
                    for item in iter_values(list_val) {
                        if let Some(term) = self.value_to_term(item, term_def, ctx)? {
                            list_terms.push(term);
                        }
                    }
                    let head = self.emit_rdf_list(list_terms);
                    self.graph
                        .push(subject.clone(), predicate, node_to_term(head));
                    return Ok(());
                }
                if let Some(term) = self.value_to_term(val, term_def, ctx)? {
                    self.graph.push(subject.clone(), predicate, term);
                }
            }
            _ => {
                if let Some(term) = self.value_to_term(val, term_def, ctx)? {
                    self.graph.push(subject.clone(), predicate, term);
                }
            }
        }
        Ok(())
    }

    fn value_to_term(
        &mut self,
        val: &Value,
        term_def: Option<&TermDef>,
        ctx: &Context,
    ) -> Result<Option<RdfTerm>> {
        match val {
            Value::Null => Ok(None),
            Value::Bool(b) => Ok(Some(RdfTerm::literal(
                if *b { "true" } else { "false" },
                None,
                Some(ns::XSD_BOOLEAN.to_string()),
            ))),
            Value::Number(n) => {
                let dt = if n.is_i64() || n.is_u64() {
                    ns::XSD_INTEGER
                } else {
                    ns::XSD_DOUBLE
                };
                Ok(Some(RdfTerm::literal(
                    n.to_string(),
                    None,
                    Some(dt.to_string()),
                )))
            }
            Value::String(s) => {
                let coerced = term_def.and_then(|t| t.coerced_type.as_deref());
                match coerced {
                    Some("@id") => {
                        if let Some(stripped) = s.strip_prefix("_:") {
                            Ok(Some(RdfTerm::Blank(stripped.to_string())))
                        } else {
                            Ok(Some(RdfTerm::Iri(ctx.expand_iri(s, false))))
                        }
                    }
                    Some("@vocab") => Ok(Some(RdfTerm::Iri(ctx.expand_iri(s, true)))),
                    Some(dt) => Ok(Some(RdfTerm::literal(s.clone(), None, Some(dt.to_string())))),
                    None => {
                        let lang = term_def
                            .and_then(|t| t.language.clone())
                            .or_else(|| ctx.language.clone());
                        Ok(Some(RdfTerm::literal(s.clone(), lang, None)))
                    }
                }
            }
            Value::Object(map) => {
                if let Some(raw_val) = map.get("@value") {
                    let s = match raw_val {
                        Value::String(s) => s.clone(),
                        Value::Bool(b) => b.to_string(),
                        Value::Number(n) => n.to_string(),
                        other => other.to_string(),
                    };
                    let lang = map
                        .get("@language")
                        .and_then(Value::as_str)
                        .map(|l| l.to_ascii_lowercase());
                    let dt = map
                        .get("@type")
                        .and_then(Value::as_str)
                        .map(|t| ctx.expand_iri(t, true));
                    return Ok(Some(RdfTerm::literal(s, lang, dt)));
                }
                // Pure node reference (`{"@id": "..."}` with no other keys)
                if map.len() == 1 {
                    if let Some(raw_id) = map.get("@id").and_then(Value::as_str) {
                        return if let Some(stripped) = raw_id.strip_prefix("_:") {
                            Ok(Some(RdfTerm::Blank(stripped.to_string())))
                        } else {
                            Ok(Some(RdfTerm::Iri(ctx.expand_iri(raw_id, false))))
                        };
                    }
                }
                // Embedded node object (e.g. SKOS-XL label or inline concept)
                let child = self.process_node_object(map, ctx)?;
                Ok(Some(node_to_term(child)))
            }
            Value::Array(_) => Ok(None),
        }
    }

    fn emit_rdf_list(&mut self, items: Vec<RdfTerm>) -> NodeKey {
        if items.is_empty() {
            return NodeKey::Iri(ns::RDF_NIL.to_string());
        }
        let head = self.next_blank();
        let mut current = head.clone();
        for (idx, item) in items.into_iter().enumerate() {
            if idx > 0 {
                let next = self.next_blank();
                self.graph
                    .push(current, ns::RDF_REST, node_to_term(next.clone()));
                current = next;
            }
            self.graph.push(current.clone(), ns::RDF_FIRST, item);
        }
        self.graph
            .push(current, ns::RDF_REST, RdfTerm::Iri(ns::RDF_NIL.to_string()));
        head
    }
}

fn iter_values(val: &Value) -> Vec<&Value> {
    match val {
        Value::Array(items) => items.iter().collect(),
        other => vec![other],
    }
}

fn node_to_term(node: NodeKey) -> RdfTerm {
    match node {
        NodeKey::Iri(iri) => RdfTerm::Iri(iri),
        NodeKey::Blank(id) => RdfTerm::Blank(id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vocabulary::ir::{ParseOptions, SourceConstructKind};
    use crate::vocabulary::rdf::rdf_graph_to_vocabulary_ir;

    #[test]
    fn parses_schema_org_jsonld() {
        let jsonld = r#"{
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
      "rdfs:label": { "@language": "en", "@value": "CreativeWork" },
      "rdfs:comment": "The most generic kind of creative work."
    },
    {
      "@id": "https://schema.org/SoftwareSourceCode",
      "@type": "rdfs:Class",
      "rdfs:subClassOf": { "@id": "https://schema.org/CreativeWork" },
      "rdfs:label": "SoftwareSourceCode",
      "rdfs:comment": "Computer programming source code."
    },
    {
      "@id": "https://schema.org/codeRepository",
      "@type": "rdf:Property",
      "rdfs:label": "codeRepository",
      "rdfs:comment": "Link to the repository where the un-compiled source code is located."
    }
  ]
}"#;

        let graph = parse_json_ld(jsonld, None).expect("parse jsonld");
        let mut opts = ParseOptions::with_default_language();
        opts.scheme_key = Some("schema-org".into());
        opts.name = Some("Schema.org".into());
        opts.scheme_version = Some("28.0".into());
        opts.domains = vec!["general-web".into()];
        let ir = rdf_graph_to_vocabulary_ir(&graph, "schema-org", &opts).expect("normalize ir");

        assert_eq!(ir.concepts.len(), 3);
        assert_eq!(
            ir.concepts["schema-org:SoftwareSourceCode"].source_construct,
            SourceConstructKind::OwlClass
        );
        assert!(ir.concepts["schema-org:SoftwareSourceCode"]
            .broader_keys
            .contains("schema-org:CreativeWork"));
        assert_eq!(
            ir.concepts["schema-org:codeRepository"].source_construct,
            SourceConstructKind::RdfProperty
        );
    }
}
