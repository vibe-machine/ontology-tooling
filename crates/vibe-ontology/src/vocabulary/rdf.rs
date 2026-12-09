//! RDF triple representation, well-known vocabulary namespaces, and
//! normalization from an RDF graph into the SKOS-on-gist [`VocabularySchemeIr`].

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::error::{Error, Result};

use super::ir::{
    humanize_identifier, iri_local_name, slugify, CrosswalkIr, CrosswalkStrengthKind,
    FindingSeverity, GoverningBodySpec, ImportMode, ParseOptions, SourceConstructKind,
    ValidationFinding, VocabularyCollectionIr, VocabularyConceptIr, VocabularySchemeIr,
};

pub mod ns {
    pub const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
    pub const RDFS: &str = "http://www.w3.org/2000/01/rdf-schema#";
    pub const OWL: &str = "http://www.w3.org/2002/07/owl#";
    pub const SKOS: &str = "http://www.w3.org/2004/02/skos/core#";
    pub const SKOSXL: &str = "http://www.w3.org/2008/05/skos-xl#";
    pub const DCT: &str = "http://purl.org/dc/terms/";
    pub const DC: &str = "http://purl.org/dc/elements/1.1/";
    pub const FOAF: &str = "http://xmlns.com/foaf/0.1/";
    pub const VANN: &str = "http://purl.org/vocab/vann/";
    pub const XSD: &str = "http://www.w3.org/2001/XMLSchema#";
    pub const SCHEMA_HTTP: &str = "http://schema.org/";
    pub const SCHEMA_HTTPS: &str = "https://schema.org/";

    pub const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
    pub const RDF_PROPERTY: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#Property";
    pub const RDF_FIRST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#first";
    pub const RDF_REST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#rest";
    pub const RDF_NIL: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#nil";

    pub const RDFS_CLASS: &str = "http://www.w3.org/2000/01/rdf-schema#Class";
    pub const RDFS_LABEL: &str = "http://www.w3.org/2000/01/rdf-schema#label";
    pub const RDFS_COMMENT: &str = "http://www.w3.org/2000/01/rdf-schema#comment";
    pub const RDFS_SUBCLASS_OF: &str = "http://www.w3.org/2000/01/rdf-schema#subClassOf";
    pub const RDFS_SUBPROPERTY_OF: &str = "http://www.w3.org/2000/01/rdf-schema#subPropertyOf";

    pub const OWL_ONTOLOGY: &str = "http://www.w3.org/2002/07/owl#Ontology";
    pub const OWL_CLASS: &str = "http://www.w3.org/2002/07/owl#Class";
    pub const OWL_OBJECT_PROPERTY: &str = "http://www.w3.org/2002/07/owl#ObjectProperty";
    pub const OWL_DATATYPE_PROPERTY: &str = "http://www.w3.org/2002/07/owl#DatatypeProperty";
    pub const OWL_ANNOTATION_PROPERTY: &str = "http://www.w3.org/2002/07/owl#AnnotationProperty";
    pub const OWL_FUNCTIONAL_PROPERTY: &str = "http://www.w3.org/2002/07/owl#FunctionalProperty";
    pub const OWL_INVERSE_FUNCTIONAL_PROPERTY: &str =
        "http://www.w3.org/2002/07/owl#InverseFunctionalProperty";
    pub const OWL_SYMMETRIC_PROPERTY: &str = "http://www.w3.org/2002/07/owl#SymmetricProperty";
    pub const OWL_TRANSITIVE_PROPERTY: &str = "http://www.w3.org/2002/07/owl#TransitiveProperty";
    pub const OWL_EQUIVALENT_CLASS: &str = "http://www.w3.org/2002/07/owl#equivalentClass";
    pub const OWL_EQUIVALENT_PROPERTY: &str = "http://www.w3.org/2002/07/owl#equivalentProperty";
    pub const OWL_VERSION_INFO: &str = "http://www.w3.org/2002/07/owl#versionInfo";
    pub const OWL_DEPRECATED: &str = "http://www.w3.org/2002/07/owl#deprecated";

    pub const SKOS_CONCEPT_SCHEME: &str = "http://www.w3.org/2004/02/skos/core#ConceptScheme";
    pub const SKOS_CONCEPT: &str = "http://www.w3.org/2004/02/skos/core#Concept";
    pub const SKOS_COLLECTION: &str = "http://www.w3.org/2004/02/skos/core#Collection";
    pub const SKOS_ORDERED_COLLECTION: &str =
        "http://www.w3.org/2004/02/skos/core#OrderedCollection";
    pub const SKOS_IN_SCHEME: &str = "http://www.w3.org/2004/02/skos/core#inScheme";
    pub const SKOS_TOP_CONCEPT_OF: &str = "http://www.w3.org/2004/02/skos/core#topConceptOf";
    pub const SKOS_HAS_TOP_CONCEPT: &str = "http://www.w3.org/2004/02/skos/core#hasTopConcept";
    pub const SKOS_PREF_LABEL: &str = "http://www.w3.org/2004/02/skos/core#prefLabel";
    pub const SKOS_ALT_LABEL: &str = "http://www.w3.org/2004/02/skos/core#altLabel";
    pub const SKOS_HIDDEN_LABEL: &str = "http://www.w3.org/2004/02/skos/core#hiddenLabel";
    pub const SKOS_NOTATION: &str = "http://www.w3.org/2004/02/skos/core#notation";
    pub const SKOS_DEFINITION: &str = "http://www.w3.org/2004/02/skos/core#definition";
    pub const SKOS_NOTE: &str = "http://www.w3.org/2004/02/skos/core#note";
    pub const SKOS_SCOPE_NOTE: &str = "http://www.w3.org/2004/02/skos/core#scopeNote";
    pub const SKOS_EXAMPLE: &str = "http://www.w3.org/2004/02/skos/core#example";
    pub const SKOS_EDITORIAL_NOTE: &str = "http://www.w3.org/2004/02/skos/core#editorialNote";
    pub const SKOS_HISTORY_NOTE: &str = "http://www.w3.org/2004/02/skos/core#historyNote";
    pub const SKOS_CHANGE_NOTE: &str = "http://www.w3.org/2004/02/skos/core#changeNote";
    pub const SKOS_BROADER: &str = "http://www.w3.org/2004/02/skos/core#broader";
    pub const SKOS_NARROWER: &str = "http://www.w3.org/2004/02/skos/core#narrower";
    pub const SKOS_RELATED: &str = "http://www.w3.org/2004/02/skos/core#related";
    pub const SKOS_MEMBER: &str = "http://www.w3.org/2004/02/skos/core#member";
    pub const SKOS_MEMBER_LIST: &str = "http://www.w3.org/2004/02/skos/core#memberList";
    pub const SKOS_EXACT_MATCH: &str = "http://www.w3.org/2004/02/skos/core#exactMatch";
    pub const SKOS_CLOSE_MATCH: &str = "http://www.w3.org/2004/02/skos/core#closeMatch";
    pub const SKOS_BROAD_MATCH: &str = "http://www.w3.org/2004/02/skos/core#broadMatch";
    pub const SKOS_NARROW_MATCH: &str = "http://www.w3.org/2004/02/skos/core#narrowMatch";
    pub const SKOS_RELATED_MATCH: &str = "http://www.w3.org/2004/02/skos/core#relatedMatch";

    pub const SKOSXL_LABEL: &str = "http://www.w3.org/2008/05/skos-xl#Label";
    pub const SKOSXL_PREF_LABEL: &str = "http://www.w3.org/2008/05/skos-xl#prefLabel";
    pub const SKOSXL_ALT_LABEL: &str = "http://www.w3.org/2008/05/skos-xl#altLabel";
    pub const SKOSXL_HIDDEN_LABEL: &str = "http://www.w3.org/2008/05/skos-xl#hiddenLabel";
    pub const SKOSXL_LITERAL_FORM: &str = "http://www.w3.org/2008/05/skos-xl#literalForm";

    pub const DCT_TITLE: &str = "http://purl.org/dc/terms/title";
    pub const DCT_DESCRIPTION: &str = "http://purl.org/dc/terms/description";
    pub const DCT_PUBLISHER: &str = "http://purl.org/dc/terms/publisher";
    pub const DCT_CREATOR: &str = "http://purl.org/dc/terms/creator";
    pub const DCT_HAS_VERSION: &str = "http://purl.org/dc/terms/hasVersion";

    pub const DC_TITLE: &str = "http://purl.org/dc/elements/1.1/title";
    pub const DC_DESCRIPTION: &str = "http://purl.org/dc/elements/1.1/description";
    pub const DC_PUBLISHER: &str = "http://purl.org/dc/elements/1.1/publisher";
    pub const DC_CREATOR: &str = "http://purl.org/dc/elements/1.1/creator";

    pub const FOAF_NAME: &str = "http://xmlns.com/foaf/0.1/name";
    pub const VANN_PREFIX: &str = "http://purl.org/vocab/vann/preferredNamespacePrefix";
    pub const VANN_URI: &str = "http://purl.org/vocab/vann/preferredNamespaceUri";

    pub const XSD_BOOLEAN: &str = "http://www.w3.org/2001/XMLSchema#boolean";
    pub const XSD_INTEGER: &str = "http://www.w3.org/2001/XMLSchema#integer";
    pub const XSD_DECIMAL: &str = "http://www.w3.org/2001/XMLSchema#decimal";
    pub const XSD_DOUBLE: &str = "http://www.w3.org/2001/XMLSchema#double";

    pub const SCHEMA_HTTP_NAME: &str = "http://schema.org/name";
    pub const SCHEMA_HTTPS_NAME: &str = "https://schema.org/name";
    pub const SCHEMA_HTTP_DESC: &str = "http://schema.org/description";
    pub const SCHEMA_HTTPS_DESC: &str = "https://schema.org/description";
    pub const SCHEMA_HTTP_VERSION: &str = "http://schema.org/version";
    pub const SCHEMA_HTTPS_VERSION: &str = "https://schema.org/version";
    pub const SCHEMA_HTTP_PROPERTY: &str = "http://schema.org/Property";
    pub const SCHEMA_HTTPS_PROPERTY: &str = "https://schema.org/Property";
}

/// An RDF node or literal term.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RdfTerm {
    Iri(String),
    Blank(String),
    Literal {
        value: String,
        lang: Option<String>,
        datatype: Option<String>,
    },
}

impl RdfTerm {
    pub fn iri(value: impl Into<String>) -> Self {
        Self::Iri(value.into())
    }

    pub fn blank(id: impl Into<String>) -> Self {
        Self::Blank(id.into())
    }

    pub fn literal(
        value: impl Into<String>,
        lang: Option<String>,
        datatype: Option<String>,
    ) -> Self {
        Self::Literal {
            value: value.into(),
            lang: lang.map(|l| l.to_ascii_lowercase()),
            datatype,
        }
    }

    pub fn as_iri(&self) -> Option<&str> {
        match self {
            Self::Iri(iri) => Some(iri.as_str()),
            _ => None,
        }
    }

    pub fn as_node_key(&self) -> Option<NodeKey> {
        match self {
            Self::Iri(iri) => Some(NodeKey::Iri(iri.clone())),
            Self::Blank(id) => Some(NodeKey::Blank(id.clone())),
            Self::Literal { .. } => None,
        }
    }
}

/// A subject/object graph node (IRI or blank node).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum NodeKey {
    Iri(String),
    Blank(String),
}

impl NodeKey {
    pub fn as_iri(&self) -> Option<&str> {
        match self {
            Self::Iri(iri) => Some(iri.as_str()),
            Self::Blank(_) => None,
        }
    }
}

/// A single RDF triple `(subject, predicate, object)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Triple {
    pub subject: NodeKey,
    pub predicate: String,
    pub object: RdfTerm,
}

/// Collected RDF triples plus optional declared base IRI / prefixes.
#[derive(Debug, Clone, Default)]
pub struct RdfGraph {
    pub triples: Vec<Triple>,
    pub base: Option<String>,
    pub prefixes: BTreeMap<String, String>,
}

impl RdfGraph {
    pub fn push(&mut self, subject: NodeKey, predicate: impl Into<String>, object: RdfTerm) {
        self.triples.push(Triple {
            subject,
            predicate: predicate.into(),
            object,
        });
    }

    pub fn merge(&mut self, other: RdfGraph) {
        if self.base.is_none() {
            self.base = other.base;
        }
        for (k, v) in other.prefixes {
            self.prefixes.entry(k).or_insert(v);
        }
        self.triples.extend(other.triples);
    }
}

/// Resolve a possibly-relative IRI reference against an optional base IRI.
pub fn resolve_iri(reference: &str, base: Option<&str>) -> String {
    if reference.is_empty() {
        return base.unwrap_or("").to_string();
    }
    if has_uri_scheme(reference) {
        return reference.to_string();
    }
    let Some(base) = base else {
        return reference.to_string();
    };
    if reference.starts_with('#') {
        let base_no_frag = base.split('#').next().unwrap_or(base);
        return format!("{base_no_frag}{reference}");
    }
    if reference.starts_with("//") {
        if let Some((scheme, _)) = base.split_once(':') {
            return format!("{scheme}:{reference}");
        }
        return reference.to_string();
    }
    let base_no_frag = base.split('#').next().unwrap_or(base);
    let base_no_query = base_no_frag.split('?').next().unwrap_or(base_no_frag);
    if reference.starts_with('?') {
        return format!("{base_no_query}{reference}");
    }
    if reference.starts_with('/') {
        if let Some(scheme_end) = base_no_query.find("://") {
            let after_scheme = &base_no_query[scheme_end + 3..];
            let authority = after_scheme.split('/').next().unwrap_or(after_scheme);
            return format!(
                "{}://{}{}",
                &base_no_query[..scheme_end],
                authority,
                reference
            );
        }
        return reference.to_string();
    }
    // Relative path against directory of base
    let dir = match base_no_query.rfind('/') {
        Some(idx) => &base_no_query[..=idx],
        None => base_no_query,
    };
    normalize_dot_segments(&format!("{dir}{reference}"))
}

fn has_uri_scheme(s: &str) -> bool {
    let Some((scheme, _)) = s.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn normalize_dot_segments(iri: &str) -> String {
    let Some(scheme_pos) = iri.find("://") else {
        return iri.to_string();
    };
    let prefix_end = match iri[scheme_pos + 3..].find('/') {
        Some(rel) => scheme_pos + 3 + rel,
        None => return iri.to_string(),
    };
    let (origin, rest) = iri.split_at(prefix_end);
    let (path, suffix) = match rest.find(['?', '#']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let mut stack: Vec<&str> = Vec::new();
    let trailing_slash = path.ends_with('/');
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    let mut rebuilt = String::from(origin);
    rebuilt.push('/');
    rebuilt.push_str(&stack.join("/"));
    if trailing_slash && !stack.is_empty() {
        rebuilt.push('/');
    }
    rebuilt.push_str(suffix);
    rebuilt
}

#[derive(Debug, Clone)]
struct LiteralCandidate {
    value: String,
    lang: Option<String>,
}

/// Rank a literal's language tag for deterministic English-first selection (Amendment #3):
/// 0 = exact match (`en`), 1 = subtag (`en-us`), 2 = untagged, 3 = other language.
fn language_tier(lang: Option<&str>, preferred: &str) -> (u8, String) {
    let pref = preferred.to_ascii_lowercase();
    match lang {
        Some(tag) => {
            let lower = tag.to_ascii_lowercase();
            if lower == pref {
                (0, lower)
            } else if lower.starts_with(&format!("{pref}-")) {
                (1, lower)
            } else {
                (3, lower)
            }
        }
        None => (2, String::new()),
    }
}

fn select_single_literal(
    candidates: &[LiteralCandidate],
    preferred_lang: &str,
) -> (Option<String>, usize) {
    let cleaned: Vec<LiteralCandidate> = candidates
        .iter()
        .filter_map(|c| {
            let trimmed = c.value.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(LiteralCandidate {
                    value: trimmed.to_string(),
                    lang: c.lang.clone(),
                })
            }
        })
        .collect();
    if cleaned.is_empty() {
        return (None, 0);
    }
    let mut ranked: Vec<((u8, String, String), &LiteralCandidate)> = cleaned
        .iter()
        .map(|c| {
            let (tier, tag) = language_tier(c.lang.as_deref(), preferred_lang);
            ((tier, tag, c.value.clone()), c)
        })
        .collect();
    ranked.sort_by(|a, b| a.0.cmp(&b.0));

    let best_tier = ranked[0].0 .0;
    let best_tag = &ranked[0].0 .1;
    let same_lang_distinct: BTreeSet<&str> = ranked
        .iter()
        .filter(|((tier, tag, _), _)| *tier == best_tier && tag == best_tag)
        .map(|(_, c)| c.value.as_str())
        .collect();

    (Some(ranked[0].1.value.clone()), same_lang_distinct.len())
}

fn select_multi_literals(candidates: &[LiteralCandidate], preferred_lang: &str) -> BTreeSet<String> {
    let cleaned: Vec<(u8, String)> = candidates
        .iter()
        .filter_map(|c| {
            let trimmed = c.value.trim();
            if trimmed.is_empty() {
                None
            } else {
                let (tier, _) = language_tier(c.lang.as_deref(), preferred_lang);
                Some((tier, trimmed.to_string()))
            }
        })
        .collect();
    if cleaned.is_empty() {
        return BTreeSet::new();
    }
    // Keep preferred-language + untagged literals whenever any exist; fall back
    // to non-preferred language literals only if nothing in preferred/untagged exists.
    let has_preferred_or_untagged = cleaned.iter().any(|(tier, _)| *tier <= 2);
    let mut out = BTreeSet::new();
    for (tier, value) in cleaned {
        if !has_preferred_or_untagged || tier <= 2 {
            out.insert(value);
        }
    }
    out
}

/// Normalize an [`RdfGraph`] (from Turtle, RDF/XML, or JSON-LD) into a
/// [`VocabularySchemeIr`] matching `ontology-lingo/schema/vocabularies.tql`.
pub fn rdf_graph_to_vocabulary_ir(
    graph: &RdfGraph,
    default_stem: &str,
    options: &ParseOptions,
) -> Result<VocabularySchemeIr> {
    let preferred_lang = if options.language.trim().is_empty() {
        "en"
    } else {
        options.language.trim()
    };

    // Index triples by subject -> predicate -> objects
    let mut by_subject: HashMap<NodeKey, HashMap<&str, Vec<&RdfTerm>>> = HashMap::new();
    for triple in &graph.triples {
        by_subject
            .entry(triple.subject.clone())
            .or_default()
            .entry(triple.predicate.as_str())
            .or_default()
            .push(&triple.object);
    }

    let get_types = |node: &NodeKey| -> HashSet<&str> {
        by_subject
            .get(node)
            .and_then(|m| m.get(ns::RDF_TYPE))
            .map(|objs| objs.iter().filter_map(|t| t.as_iri()).collect())
            .unwrap_or_default()
    };

    let get_literals = |node: &NodeKey, predicates: &[&str]| -> Vec<LiteralCandidate> {
        let mut out = Vec::new();
        if let Some(preds) = by_subject.get(node) {
            for &pred in predicates {
                if let Some(objs) = preds.get(pred) {
                    for obj in objs {
                        if let RdfTerm::Literal { value, lang, .. } = obj {
                            out.push(LiteralCandidate {
                                value: value.clone(),
                                lang: lang.clone(),
                            });
                        }
                    }
                }
            }
        }
        out
    };

    // Unwrap SKOS-XL label resources via skosxl:literalForm (Amendment #7).
    let get_skosxl_literals = |node: &NodeKey, xl_pred: &str| -> Vec<LiteralCandidate> {
        let mut out = Vec::new();
        if let Some(objs) = by_subject.get(node).and_then(|m| m.get(xl_pred)) {
            for obj in objs {
                if let Some(lbl_node) = obj.as_node_key() {
                    out.extend(get_literals(&lbl_node, &[ns::SKOSXL_LITERAL_FORM]));
                }
            }
        }
        out
    };

    // Traverse an RDF list (rdf:first / rdf:rest / rdf:nil).
    let collect_rdf_list = |start: &NodeKey| -> Vec<RdfTerm> {
        let mut items = Vec::new();
        let mut cursor = start.clone();
        let mut visited = HashSet::new();
        while visited.insert(cursor.clone()) {
            if cursor.as_iri() == Some(ns::RDF_NIL) {
                break;
            }
            let Some(preds) = by_subject.get(&cursor) else {
                break;
            };
            if let Some(firsts) = preds.get(ns::RDF_FIRST) {
                if let Some(first) = firsts.first() {
                    items.push((*first).clone());
                }
            }
            let next = preds
                .get(ns::RDF_REST)
                .and_then(|v| v.first())
                .and_then(|t| t.as_node_key());
            match next {
                Some(n) => cursor = n,
                None => break,
            }
        }
        items
    };

    let mut parse_warnings = Vec::new();

    // 1. Discover ConceptScheme / owl:Ontology nodes.
    let mut scheme_iris: BTreeSet<String> = BTreeSet::new();
    let mut owl_ontology_iris: BTreeSet<String> = BTreeSet::new();
    for node in by_subject.keys() {
        let Some(iri) = node.as_iri() else {
            continue;
        };
        let types = get_types(node);
        if types.contains(ns::SKOS_CONCEPT_SCHEME) {
            scheme_iris.insert(iri.to_string());
        } else if types.contains(ns::OWL_ONTOLOGY) {
            owl_ontology_iris.insert(iri.to_string());
        }
    }
    let primary_scheme_iri = scheme_iris
        .iter()
        .next()
        .or_else(|| owl_ontology_iris.iter().next())
        .cloned();
    let primary_scheme_node = primary_scheme_iri
        .as_ref()
        .map(|iri| NodeKey::Iri(iri.clone()));

    // 2. Discover Collections (`skos:Collection` / `skos:OrderedCollection`).
    let mut collection_iris: BTreeSet<String> = BTreeSet::new();
    for node in by_subject.keys() {
        let Some(iri) = node.as_iri() else {
            continue;
        };
        let types = get_types(node);
        if types.contains(ns::SKOS_COLLECTION) || types.contains(ns::SKOS_ORDERED_COLLECTION) {
            collection_iris.insert(iri.to_string());
        }
    }

    // 3. Discover Concepts (`skos:Concept`, `owl:Class`/`rdfs:Class`, `rdf:Property`/`owl:*Property`).
    let mut concept_constructs: BTreeMap<String, SourceConstructKind> = BTreeMap::new();
    let mut explicit_top_concept_iris: BTreeSet<String> = BTreeSet::new();

    for (node, preds) in &by_subject {
        // Track top concepts referenced from schemes via skos:hasTopConcept
        if let Some(tops) = preds.get(ns::SKOS_HAS_TOP_CONCEPT) {
            for t in tops {
                if let Some(top_iri) = t.as_iri() {
                    explicit_top_concept_iris.insert(top_iri.to_string());
                }
            }
        }
        let Some(iri) = node.as_iri() else {
            continue;
        };
        let types = get_types(node);

        // Enforce S9/S37: ConceptScheme and Collection are disjoint from Concept.
        let is_scheme =
            types.contains(ns::SKOS_CONCEPT_SCHEME) || types.contains(ns::OWL_ONTOLOGY);
        let is_collection =
            types.contains(ns::SKOS_COLLECTION) || types.contains(ns::SKOS_ORDERED_COLLECTION);
        let is_skosxl_label = types.contains(ns::SKOSXL_LABEL);

        let construct = if types.contains(ns::SKOS_CONCEPT) {
            Some(SourceConstructKind::SkosConcept)
        } else if types.contains(ns::OWL_CLASS) || types.contains(ns::RDFS_CLASS) {
            Some(SourceConstructKind::OwlClass)
        } else if is_rdf_property_type(&types) {
            Some(SourceConstructKind::RdfProperty)
        } else if !is_scheme
            && !is_collection
            && !is_skosxl_label
            && (preds.contains_key(ns::SKOS_IN_SCHEME)
                || preds.contains_key(ns::SKOS_TOP_CONCEPT_OF))
        {
            Some(SourceConstructKind::SkosConcept)
        } else {
            None
        };

        if let Some(kind) = construct {
            if is_scheme {
                parse_warnings.push(ValidationFinding {
                    code: "S9".to_string(),
                    severity: FindingSeverity::Warning,
                    message: format!(
                        "resource <{iri}> is typed as both Concept and ConceptScheme/Ontology; keeping as ConceptScheme"
                    ),
                    concept_key: None,
                    related_concept_key: None,
                });
                continue;
            }
            if is_collection {
                parse_warnings.push(ValidationFinding {
                    code: "S37".to_string(),
                    severity: FindingSeverity::Warning,
                    message: format!(
                        "resource <{iri}> is typed as both Concept and Collection; keeping as Collection"
                    ),
                    concept_key: None,
                    related_concept_key: None,
                });
                continue;
            }
            concept_constructs.insert(iri.to_string(), kind);
        }

        if preds.contains_key(ns::SKOS_TOP_CONCEPT_OF) {
            explicit_top_concept_iris.insert(iri.to_string());
        }
    }

    // Include any top concepts referenced by skos:hasTopConcept that lacked an explicit rdf:type.
    for top_iri in &explicit_top_concept_iris {
        if !scheme_iris.contains(top_iri)
            && !owl_ontology_iris.contains(top_iri)
            && !collection_iris.contains(top_iri)
        {
            concept_constructs
                .entry(top_iri.clone())
                .or_insert(SourceConstructKind::SkosConcept);
        }
    }

    if concept_constructs.is_empty() {
        return Err(Error::Invalid(format!(
            "no SKOS concepts, OWL/RDFS classes, or RDF properties found in '{default_stem}'"
        )));
    }

    // 4. Resolve scheme metadata (key, name, version, sourceUri, description, governingBody, importMode).
    let derived_scheme_key = options.scheme_key.clone().unwrap_or_else(|| {
        if let Some(ref node) = primary_scheme_node {
            if let (Some(prefix), _) =
                select_single_literal(&get_literals(node, &[ns::VANN_PREFIX]), preferred_lang)
            {
                return slugify(&prefix);
            }
        }
        slugify(default_stem)
    });

    let scheme_source_uri = options
        .source_uri
        .clone()
        .or_else(|| primary_scheme_iri.clone())
        .or_else(|| {
            primary_scheme_node.as_ref().and_then(|node| {
                select_single_literal(&get_literals(node, &[ns::VANN_URI]), preferred_lang).0
            })
        })
        .or_else(|| graph.base.clone())
        .or_else(|| infer_namespace_from_iris(concept_constructs.keys()))
        .unwrap_or_else(|| format!("urn:vocabulary:{derived_scheme_key}"));

    let scheme_name = options
        .name
        .clone()
        .or_else(|| {
            primary_scheme_node.as_ref().and_then(|node| {
                let mut cands = get_literals(
                    node,
                    &[
                        ns::DCT_TITLE,
                        ns::DC_TITLE,
                        ns::SKOS_PREF_LABEL,
                        ns::RDFS_LABEL,
                        ns::SCHEMA_HTTP_NAME,
                        ns::SCHEMA_HTTPS_NAME,
                    ],
                );
                cands.extend(get_skosxl_literals(node, ns::SKOSXL_PREF_LABEL));
                select_single_literal(&cands, preferred_lang).0
            })
        })
        .unwrap_or_else(|| humanize_identifier(&derived_scheme_key));

    let scheme_version = options
        .scheme_version
        .clone()
        .or_else(|| {
            primary_scheme_node.as_ref().and_then(|node| {
                select_single_literal(
                    &get_literals(
                        node,
                        &[
                            ns::OWL_VERSION_INFO,
                            ns::DCT_HAS_VERSION,
                            ns::SCHEMA_HTTP_VERSION,
                            ns::SCHEMA_HTTPS_VERSION,
                        ],
                    ),
                    preferred_lang,
                )
                .0
            })
        })
        .unwrap_or_else(|| "1.0.0".to_string());

    let scheme_description = primary_scheme_node.as_ref().and_then(|node| {
        select_single_literal(
            &get_literals(
                node,
                &[
                    ns::DCT_DESCRIPTION,
                    ns::DC_DESCRIPTION,
                    ns::SKOS_DEFINITION,
                    ns::RDFS_COMMENT,
                    ns::SCHEMA_HTTP_DESC,
                    ns::SCHEMA_HTTPS_DESC,
                ],
            ),
            preferred_lang,
        )
        .0
    });

    let governing_body = resolve_governing_body(
        options,
        primary_scheme_node.as_ref(),
        &by_subject,
        &get_literals,
        preferred_lang,
    );

    let has_projected = concept_constructs
        .values()
        .any(|k| !matches!(k, SourceConstructKind::SkosConcept));
    let import_mode = options.import_mode.unwrap_or(if has_projected {
        ImportMode::OntologyGlossaryProjection
    } else {
        ImportMode::NativeSkos
    });

    // 5. Assign deterministic, collision-free concept keys (`<schemeKey>:<localId>`).
    let iri_to_concept_key = assign_unique_keys(&derived_scheme_key, concept_constructs.keys());
    let iri_to_collection_key = assign_unique_keys(&derived_scheme_key, collection_iris.iter());

    // 6. Populate concepts.
    let mut concepts: BTreeMap<String, VocabularyConceptIr> = BTreeMap::new();
    let mut crosswalks: BTreeSet<CrosswalkIr> = BTreeSet::new();

    // First pass: attributes, labels, notes, crosswalks.
    for (iri, &construct) in &concept_constructs {
        let node = NodeKey::Iri(iri.clone());
        let concept_key = iri_to_concept_key[iri].clone();

        // prefLabel: prefer skos:prefLabel + skosxl:prefLabel, fall back to rdfs:label / schema:name / dct:title
        let mut skos_pref = get_literals(&node, &[ns::SKOS_PREF_LABEL]);
        skos_pref.extend(get_skosxl_literals(&node, ns::SKOSXL_PREF_LABEL));
        let (pref_label, pref_same_lang_count) = if !skos_pref.is_empty() {
            select_single_literal(&skos_pref, preferred_lang)
        } else {
            let fallback = get_literals(
                &node,
                &[
                    ns::RDFS_LABEL,
                    ns::SCHEMA_HTTP_NAME,
                    ns::SCHEMA_HTTPS_NAME,
                    ns::DCT_TITLE,
                    ns::DC_TITLE,
                ],
            );
            select_single_literal(&fallback, preferred_lang)
        };
        if pref_same_lang_count > 1 {
            parse_warnings.push(ValidationFinding {
                code: "S14".to_string(),
                severity: FindingSeverity::Warning,
                message: format!(
                    "concept '{concept_key}' has {pref_same_lang_count} prefLabels in the selected language; deterministically chose '{}'",
                    pref_label.as_deref().unwrap_or("")
                ),
                concept_key: Some(concept_key.clone()),
                related_concept_key: None,
            });
        }
        let pref_label = pref_label.or_else(|| Some(humanize_identifier(&iri_local_name(iri))));

        let mut alt_cands = get_literals(&node, &[ns::SKOS_ALT_LABEL]);
        alt_cands.extend(get_skosxl_literals(&node, ns::SKOSXL_ALT_LABEL));
        let alt_labels = select_multi_literals(&alt_cands, preferred_lang);

        let mut hidden_cands = get_literals(&node, &[ns::SKOS_HIDDEN_LABEL]);
        hidden_cands.extend(get_skosxl_literals(&node, ns::SKOSXL_HIDDEN_LABEL));
        let hidden_labels = select_multi_literals(&hidden_cands, preferred_lang);

        let notations: BTreeSet<String> = get_literals(&node, &[ns::SKOS_NOTATION])
            .into_iter()
            .map(|c| c.value.trim().to_string())
            .filter(|v| !v.is_empty())
            .collect();

        // definition: prefer skos:definition, fall back to rdfs:comment / dct:description / schema:description
        let skos_def = get_literals(&node, &[ns::SKOS_DEFINITION]);
        let definition = if !skos_def.is_empty() {
            select_single_literal(&skos_def, preferred_lang).0
        } else {
            let fallback_def = get_literals(
                &node,
                &[
                    ns::RDFS_COMMENT,
                    ns::DCT_DESCRIPTION,
                    ns::DC_DESCRIPTION,
                    ns::SCHEMA_HTTP_DESC,
                    ns::SCHEMA_HTTPS_DESC,
                ],
            );
            select_single_literal(&fallback_def, preferred_lang).0
        };

        let scope_notes =
            select_multi_literals(&get_literals(&node, &[ns::SKOS_SCOPE_NOTE]), preferred_lang);
        let examples =
            select_multi_literals(&get_literals(&node, &[ns::SKOS_EXAMPLE]), preferred_lang);
        let vocabulary_notes =
            select_multi_literals(&get_literals(&node, &[ns::SKOS_NOTE]), preferred_lang);
        let editorial_notes = select_multi_literals(
            &get_literals(&node, &[ns::SKOS_EDITORIAL_NOTE]),
            preferred_lang,
        );
        let history_notes = select_multi_literals(
            &get_literals(&node, &[ns::SKOS_HISTORY_NOTE]),
            preferred_lang,
        );
        let change_notes = select_multi_literals(
            &get_literals(&node, &[ns::SKOS_CHANGE_NOTE]),
            preferred_lang,
        );

        let deprecated = get_literals(&node, &[ns::OWL_DEPRECATED])
            .iter()
            .any(|c| matches!(c.value.trim().to_ascii_lowercase().as_str(), "true" | "1"));

        // Collect crosswalks
        if let Some(preds) = by_subject.get(&node) {
            let mapping_preds: &[(&str, CrosswalkStrengthKind)] = &[
                (ns::SKOS_EXACT_MATCH, CrosswalkStrengthKind::ExactMatch),
                (ns::OWL_EQUIVALENT_CLASS, CrosswalkStrengthKind::ExactMatch),
                (
                    ns::OWL_EQUIVALENT_PROPERTY,
                    CrosswalkStrengthKind::ExactMatch,
                ),
                (ns::SKOS_CLOSE_MATCH, CrosswalkStrengthKind::CloseMatch),
                (ns::SKOS_BROAD_MATCH, CrosswalkStrengthKind::BroadMatch),
                (ns::SKOS_NARROW_MATCH, CrosswalkStrengthKind::NarrowMatch),
                (ns::SKOS_RELATED_MATCH, CrosswalkStrengthKind::RelatedMatch),
            ];
            for &(pred, strength) in mapping_preds {
                if let Some(objs) = preds.get(pred) {
                    for obj in objs {
                        if let Some(target_iri) = obj.as_iri() {
                            if target_iri == iri {
                                continue;
                            }
                            crosswalks.insert(CrosswalkIr {
                                source_concept_key: concept_key.clone(),
                                target_uri: target_iri.to_string(),
                                target_concept_key: iri_to_concept_key.get(target_iri).cloned(),
                                strength,
                                rationale: None,
                            });
                        }
                    }
                }
            }
        }

        concepts.insert(
            concept_key.clone(),
            VocabularyConceptIr {
                concept_key,
                source_uri: iri.clone(),
                source_construct: construct,
                pref_label,
                alt_labels,
                hidden_labels,
                notations,
                definition,
                scope_notes,
                examples,
                vocabulary_notes,
                editorial_notes,
                history_notes,
                change_notes,
                deprecated,
                is_top_concept: explicit_top_concept_iris.contains(iri),
                broader_keys: BTreeSet::new(),
                related_keys: BTreeSet::new(),
            },
        );
    }

    // Second pass: broader, narrower (inverted to broader), subClassOf, subPropertyOf, related.
    for iri in concept_constructs.keys() {
        let node = NodeKey::Iri(iri.clone());
        let Some(preds) = by_subject.get(&node) else {
            continue;
        };
        let key = iri_to_concept_key[iri].clone();

        for &broader_pred in &[
            ns::SKOS_BROADER,
            ns::RDFS_SUBCLASS_OF,
            ns::RDFS_SUBPROPERTY_OF,
        ] {
            if let Some(objs) = preds.get(broader_pred) {
                for obj in objs {
                    if let Some(parent_iri) = obj.as_iri() {
                        if let Some(parent_key) = iri_to_concept_key.get(parent_iri) {
                            if parent_key != &key {
                                if let Some(c) = concepts.get_mut(&key) {
                                    c.broader_keys.insert(parent_key.clone());
                                }
                            }
                        }
                    }
                }
            }
        }

        // skos:narrower is the inverse of skos:broader
        if let Some(objs) = preds.get(ns::SKOS_NARROWER) {
            for obj in objs {
                if let Some(child_iri) = obj.as_iri() {
                    if let Some(child_key) = iri_to_concept_key.get(child_iri) {
                        if child_key != &key {
                            if let Some(child) = concepts.get_mut(child_key) {
                                child.broader_keys.insert(key.clone());
                            }
                        }
                    }
                }
            }
        }

        // skos:related is symmetric
        if let Some(objs) = preds.get(ns::SKOS_RELATED) {
            for obj in objs {
                if let Some(other_iri) = obj.as_iri() {
                    if let Some(other_key) = iri_to_concept_key.get(other_iri) {
                        if other_key != &key {
                            if let Some(c) = concepts.get_mut(&key) {
                                c.related_keys.insert(other_key.clone());
                            }
                            if let Some(o) = concepts.get_mut(other_key) {
                                o.related_keys.insert(key.clone());
                            }
                        }
                    }
                }
            }
        }
    }

    // If no explicit topConceptOf / hasTopConcept was authored, infer top concepts
    // as concepts with no in-scheme broader parent.
    if explicit_top_concept_iris.is_empty() {
        for concept in concepts.values_mut() {
            if concept.broader_keys.is_empty() {
                concept.is_top_concept = true;
            }
        }
    }

    // 7. Populate Collections & nested sub-collections (Amendment #1).
    let mut collections: BTreeMap<String, VocabularyCollectionIr> = BTreeMap::new();
    for col_iri in &collection_iris {
        let node = NodeKey::Iri(col_iri.clone());
        let collection_key = iri_to_collection_key[col_iri].clone();

        let mut name_cands = get_literals(
            &node,
            &[
                ns::SKOS_PREF_LABEL,
                ns::RDFS_LABEL,
                ns::DCT_TITLE,
                ns::DC_TITLE,
                ns::SCHEMA_HTTP_NAME,
                ns::SCHEMA_HTTPS_NAME,
            ],
        );
        name_cands.extend(get_skosxl_literals(&node, ns::SKOSXL_PREF_LABEL));
        let col_name = select_single_literal(&name_cands, preferred_lang)
            .0
            .unwrap_or_else(|| humanize_identifier(&iri_local_name(col_iri)));

        let col_desc = select_single_literal(
            &get_literals(
                &node,
                &[
                    ns::SKOS_DEFINITION,
                    ns::RDFS_COMMENT,
                    ns::DCT_DESCRIPTION,
                    ns::DC_DESCRIPTION,
                ],
            ),
            preferred_lang,
        )
        .0;

        let mut member_concept_keys = BTreeSet::new();
        let mut sub_collection_keys = BTreeSet::new();

        if let Some(preds) = by_subject.get(&node) {
            let mut member_terms: Vec<RdfTerm> = Vec::new();
            if let Some(members) = preds.get(ns::SKOS_MEMBER) {
                member_terms.extend(members.iter().map(|t| (*t).clone()));
            }
            if let Some(lists) = preds.get(ns::SKOS_MEMBER_LIST) {
                for list_head in lists {
                    if let Some(head_node) = list_head.as_node_key() {
                        member_terms.extend(collect_rdf_list(&head_node));
                    }
                }
            }
            for term in member_terms {
                if let Some(member_iri) = term.as_iri() {
                    if let Some(ckey) = iri_to_concept_key.get(member_iri) {
                        member_concept_keys.insert(ckey.clone());
                    } else if let Some(sub_key) = iri_to_collection_key.get(member_iri) {
                        if sub_key != &collection_key {
                            sub_collection_keys.insert(sub_key.clone());
                        }
                    }
                }
            }
        }

        collections.insert(
            collection_key.clone(),
            VocabularyCollectionIr {
                collection_key,
                name: col_name,
                description: col_desc,
                source_uri: Some(col_iri.clone()),
                member_concept_keys,
                sub_collection_keys,
            },
        );
    }

    let domains: BTreeSet<String> = options
        .domains
        .iter()
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty())
        .collect();

    Ok(VocabularySchemeIr {
        scheme_key: derived_scheme_key,
        name: scheme_name,
        scheme_version,
        source_uri: scheme_source_uri,
        description: scheme_description,
        default_language: preferred_lang.to_string(),
        import_mode,
        domains,
        governing_body,
        concepts,
        collections,
        crosswalks,
        parse_warnings,
    })
}

fn is_rdf_property_type(types: &HashSet<&str>) -> bool {
    types.contains(ns::RDF_PROPERTY)
        || types.contains(ns::OWL_OBJECT_PROPERTY)
        || types.contains(ns::OWL_DATATYPE_PROPERTY)
        || types.contains(ns::OWL_ANNOTATION_PROPERTY)
        || types.contains(ns::OWL_FUNCTIONAL_PROPERTY)
        || types.contains(ns::OWL_INVERSE_FUNCTIONAL_PROPERTY)
        || types.contains(ns::OWL_SYMMETRIC_PROPERTY)
        || types.contains(ns::OWL_TRANSITIVE_PROPERTY)
        || types.contains(ns::SCHEMA_HTTP_PROPERTY)
        || types.contains(ns::SCHEMA_HTTPS_PROPERTY)
}

fn resolve_governing_body<'a, F>(
    options: &ParseOptions,
    scheme_node: Option<&NodeKey>,
    by_subject: &HashMap<NodeKey, HashMap<&'a str, Vec<&'a RdfTerm>>>,
    get_literals: &F,
    preferred_lang: &str,
) -> Option<GoverningBodySpec>
where
    F: Fn(&NodeKey, &[&str]) -> Vec<LiteralCandidate>,
{
    if let Some(ref name) = options.governing_body {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            let org_id = options
                .governing_body_id
                .clone()
                .unwrap_or_else(|| format!("org-{}", slugify(trimmed)));
            return Some(GoverningBodySpec {
                organization_id: org_id,
                name: trimmed.to_string(),
                source_uri: options.governing_body_uri.clone(),
            });
        }
    }

    let node = scheme_node?;
    let preds = by_subject.get(node)?;
    for &pred in &[
        ns::DCT_PUBLISHER,
        ns::DC_PUBLISHER,
        ns::DCT_CREATOR,
        ns::DC_CREATOR,
    ] {
        let Some(objs) = preds.get(pred) else {
            continue;
        };
        for obj in objs {
            match obj {
                RdfTerm::Literal { value, .. } if !value.trim().is_empty() => {
                    let name = value.trim().to_string();
                    let org_id = options
                        .governing_body_id
                        .clone()
                        .unwrap_or_else(|| format!("org-{}", slugify(&name)));
                    return Some(GoverningBodySpec {
                        organization_id: org_id,
                        name,
                        source_uri: options.governing_body_uri.clone(),
                    });
                }
                RdfTerm::Iri(org_iri) => {
                    let org_node = NodeKey::Iri(org_iri.clone());
                    let name = select_single_literal(
                        &get_literals(
                            &org_node,
                            &[
                                ns::FOAF_NAME,
                                ns::RDFS_LABEL,
                                ns::SCHEMA_HTTP_NAME,
                                ns::SCHEMA_HTTPS_NAME,
                                ns::SKOS_PREF_LABEL,
                            ],
                        ),
                        preferred_lang,
                    )
                    .0
                    .unwrap_or_else(|| humanize_identifier(&iri_local_name(org_iri)));
                    let org_id = options
                        .governing_body_id
                        .clone()
                        .unwrap_or_else(|| format!("org-{}", slugify(&name)));
                    return Some(GoverningBodySpec {
                        organization_id: org_id,
                        name,
                        source_uri: options
                            .governing_body_uri
                            .clone()
                            .or_else(|| Some(org_iri.clone())),
                    });
                }
                RdfTerm::Blank(b) => {
                    let org_node = NodeKey::Blank(b.clone());
                    if let (Some(name), _) = select_single_literal(
                        &get_literals(
                            &org_node,
                            &[
                                ns::FOAF_NAME,
                                ns::RDFS_LABEL,
                                ns::SCHEMA_HTTP_NAME,
                                ns::SCHEMA_HTTPS_NAME,
                            ],
                        ),
                        preferred_lang,
                    ) {
                        let org_id = options
                            .governing_body_id
                            .clone()
                            .unwrap_or_else(|| format!("org-{}", slugify(&name)));
                        return Some(GoverningBodySpec {
                            organization_id: org_id,
                            name,
                            source_uri: options.governing_body_uri.clone(),
                        });
                    }
                }
                _ => {}
            }
        }
    }
    None
}

fn infer_namespace_from_iris<'a>(iris: impl Iterator<Item = &'a String>) -> Option<String> {
    let first = iris.into_iter().next()?;
    if let Some((base, _)) = first.rsplit_once('#') {
        return Some(format!("{base}#"));
    }
    if let Some((base, _)) = first.rsplit_once('/') {
        return Some(format!("{base}/"));
    }
    Some(first.clone())
}

/// Deterministically assign `<schemeKey>:<localId>` keys, disambiguating if two
/// distinct IRIs share the same local name.
fn assign_unique_keys<'a>(
    scheme_key: &str,
    iris: impl Iterator<Item = &'a String>,
) -> HashMap<String, String> {
    let sorted_iris: BTreeSet<&String> = iris.collect();
    let mut local_counts: HashMap<String, usize> = HashMap::new();
    for iri in &sorted_iris {
        let local = iri_local_name(iri);
        *local_counts.entry(local).or_insert(0) += 1;
    }

    let mut used = HashSet::new();
    let mut map = HashMap::new();
    for iri in sorted_iris {
        let local = iri_local_name(iri);
        let candidate = if local_counts.get(&local).copied().unwrap_or(0) == 1 && !local.is_empty()
        {
            format!("{scheme_key}:{local}")
        } else {
            iri.clone()
        };
        let key = if used.insert(candidate.clone()) {
            candidate
        } else {
            // Extreme fallback: full IRI is guaranteed unique in sorted_iris
            used.insert(iri.clone());
            iri.clone()
        };
        map.insert(iri.clone(), key);
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_first_literal_selection_is_deterministic() {
        let cands = vec![
            LiteralCandidate {
                value: "Fehler".into(),
                lang: Some("de".into()),
            },
            LiteralCandidate {
                value: "Defect".into(),
                lang: Some("en".into()),
            },
            LiteralCandidate {
                value: "Fault".into(),
                lang: Some("en-gb".into()),
            },
            LiteralCandidate {
                value: "Untagged".into(),
                lang: None,
            },
        ];
        assert_eq!(
            select_single_literal(&cands, "en").0.as_deref(),
            Some("Defect")
        );

        // Without exact "en", falls back to "en-gb" before untagged and "de"
        let no_exact = vec![cands[0].clone(), cands[2].clone(), cands[3].clone()];
        assert_eq!(
            select_single_literal(&no_exact, "en").0.as_deref(),
            Some("Fault")
        );

        // Without any English, falls back to untagged before other languages
        let no_en = vec![cands[0].clone(), cands[3].clone()];
        assert_eq!(
            select_single_literal(&no_en, "en").0.as_deref(),
            Some("Untagged")
        );

        // Without English or untagged, falls back deterministically to first language alphabetically
        let only_other = vec![
            LiteralCandidate {
                value: "Défaut".into(),
                lang: Some("fr".into()),
            },
            LiteralCandidate {
                value: "Fehler".into(),
                lang: Some("de".into()),
            },
        ];
        assert_eq!(
            select_single_literal(&only_other, "en").0.as_deref(),
            Some("Fehler")
        );
    }

    #[test]
    fn resolves_relative_iris_against_base() {
        assert_eq!(
            resolve_iri("#Defect", Some("http://open-services.net/ns/cm")),
            "http://open-services.net/ns/cm#Defect"
        );
        assert_eq!(
            resolve_iri("Defect", Some("https://example.org/ns/cm/")),
            "https://example.org/ns/cm/Defect"
        );
        assert_eq!(
            resolve_iri("http://other.org/X", Some("https://example.org/ns/")),
            "http://other.org/X"
        );
    }
}
