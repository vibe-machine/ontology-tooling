//! Pure-Rust RDF/XML parser (`.rdf`, `.owl`, `.xml`) producing an [`RdfGraph`].
//!
//! Handles XML namespaces (`xmlns`, `xmlns:prefix`), `xml:base`, `xml:lang`,
//! `<!ENTITY ...>` internal subset entities (common in OWL ontologies such as SEON),
//! `rdf:RDF`, typed node elements, `rdf:Description`, `rdf:about`, `rdf:ID`,
//! `rdf:nodeID`, `rdf:resource`, `rdf:datatype`, `rdf:parseType="Resource"`,
//! `rdf:parseType="Collection"`, nested node elements, and property attributes.

use std::collections::HashMap;

use crate::error::{Error, Result};

use super::rdf::{ns, resolve_iri, NodeKey, RdfGraph, RdfTerm};

/// Parse an RDF/XML document (`.rdf`, `.owl`, `.xml`) into an [`RdfGraph`].
pub fn parse_rdf_xml(input: &str, initial_base: Option<&str>) -> Result<RdfGraph> {
    let (entities, root) = parse_xml_document(input)?;
    let mut ctx = RdfXmlEmitter {
        graph: RdfGraph {
            triples: Vec::new(),
            base: initial_base.map(ToOwned::to_owned),
            prefixes: Default::default(),
        },
        bnode_counter: 0,
        _entities: entities,
    };
    let initial_ns = default_namespaces();
    let base = initial_base.map(ToOwned::to_owned);
    ctx.visit_root(&root, &initial_ns, base.as_deref(), None)?;
    Ok(ctx.graph)
}

fn default_namespaces() -> HashMap<String, String> {
    let mut m = HashMap::new();
    m.insert("xml".into(), "http://www.w3.org/XML/1998/namespace".into());
    m.insert("rdf".into(), ns::RDF.into());
    m
}

// ── Lightweight XML DOM parser ──────────────────────────────────────────────

#[derive(Debug, Clone)]
struct XmlElement {
    tag: String,
    attrs: Vec<(String, String)>,
    children: Vec<XmlNode>,
}

#[derive(Debug, Clone)]
enum XmlNode {
    Element(XmlElement),
    Text(String),
}

struct XmlParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    entities: HashMap<String, String>,
}

fn parse_xml_document(input: &str) -> Result<(HashMap<String, String>, XmlElement)> {
    let mut p = XmlParser {
        src: input,
        bytes: input.as_bytes(),
        pos: 0,
        entities: HashMap::new(),
    };
    if p.src.starts_with('\u{feff}') {
        p.pos += 3;
    }
    p.skip_prolog()?;
    let root = p.parse_element()?;
    Ok((p.entities, root))
}

impl<'a> XmlParser<'a> {
    fn err(&self, msg: impl Into<String>) -> Error {
        let prefix = &self.src[..self.pos.min(self.src.len())];
        let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
        Error::Invalid(format!(
            "RDF/XML parse error at line {line}: {}",
            msg.into()
        ))
    }

    fn eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn skip_prolog(&mut self) -> Result<()> {
        loop {
            self.skip_ws();
            if self.rest().starts_with("<?") {
                let end = self
                    .rest()
                    .find("?>")
                    .ok_or_else(|| self.err("unterminated processing instruction"))?;
                self.pos += end + 2;
            } else if self.rest().starts_with("<!--") {
                let end = self
                    .rest()
                    .find("-->")
                    .ok_or_else(|| self.err("unterminated XML comment"))?;
                self.pos += end + 3;
            } else if self.rest().starts_with("<!DOCTYPE") {
                self.parse_doctype()?;
            } else {
                break;
            }
        }
        Ok(())
    }

    fn parse_doctype(&mut self) -> Result<()> {
        self.pos += "<!DOCTYPE".len();
        let mut in_internal = false;
        while !self.eof() {
            if !in_internal {
                if self.bytes[self.pos] == b'[' {
                    in_internal = true;
                    self.pos += 1;
                } else if self.bytes[self.pos] == b'>' {
                    self.pos += 1;
                    return Ok(());
                } else {
                    self.pos += 1;
                }
            } else {
                self.skip_ws();
                if self.rest().starts_with("]>") {
                    self.pos += 2;
                    return Ok(());
                }
                if self.rest().starts_with("<!--") {
                    let end = self
                        .rest()
                        .find("-->")
                        .ok_or_else(|| self.err("unterminated comment in DOCTYPE"))?;
                    self.pos += end + 3;
                } else if self.rest().starts_with("<!ENTITY") {
                    self.pos += "<!ENTITY".len();
                    self.skip_ws();
                    let name = self.parse_name()?;
                    self.skip_ws();
                    if matches!(self.bytes.get(self.pos), Some(b'"' | b'\'')) {
                        let val = self.parse_quoted_raw()?;
                        self.entities.insert(name, val);
                    }
                    let end = self
                        .rest()
                        .find('>')
                        .ok_or_else(|| self.err("unterminated <!ENTITY>"))?;
                    self.pos += end + 1;
                } else if self.bytes[self.pos] == b']' {
                    self.pos += 1;
                    in_internal = false;
                } else {
                    self.pos += 1;
                }
            }
        }
        Err(self.err("unterminated <!DOCTYPE>"))
    }

    fn parse_element(&mut self) -> Result<XmlElement> {
        self.skip_ws();
        if !self.rest().starts_with('<') || self.rest().starts_with("</") {
            return Err(self.err("expected opening XML element"));
        }
        self.pos += 1;
        let tag = self.parse_name()?;
        let mut attrs = Vec::new();
        loop {
            self.skip_ws();
            if self.rest().starts_with("/>") {
                self.pos += 2;
                return Ok(XmlElement {
                    tag,
                    attrs,
                    children: Vec::new(),
                });
            }
            if self.rest().starts_with('>') {
                self.pos += 1;
                break;
            }
            if self.eof() {
                return Err(self.err(format!("unterminated opening tag <{tag}>")));
            }
            let attr_name = self.parse_name()?;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b'=') {
                return Err(self.err(format!("expected '=' after attribute '{attr_name}'")));
            }
            self.pos += 1;
            self.skip_ws();
            let raw_val = self.parse_quoted_raw()?;
            let decoded = self.decode_entities(&raw_val);
            attrs.push((attr_name, decoded));
        }

        let mut children = Vec::new();
        loop {
            if self.eof() {
                return Err(self.err(format!("unclosed element <{tag}>")));
            }
            if self.rest().starts_with("</") {
                self.pos += 2;
                let close_tag = self.parse_name()?;
                self.skip_ws();
                if self.bytes.get(self.pos) != Some(&b'>') {
                    return Err(self.err(format!("expected '>' closing </{close_tag}>")));
                }
                self.pos += 1;
                if close_tag != tag {
                    return Err(self.err(format!(
                        "mismatched closing tag </{close_tag}> for <{tag}>"
                    )));
                }
                break;
            }
            if self.rest().starts_with("<!--") {
                let end = self
                    .rest()
                    .find("-->")
                    .ok_or_else(|| self.err("unterminated XML comment"))?;
                self.pos += end + 3;
            } else if self.rest().starts_with("<![CDATA[") {
                self.pos += "<![CDATA[".len();
                let end = self
                    .rest()
                    .find("]]>")
                    .ok_or_else(|| self.err("unterminated CDATA section"))?;
                children.push(XmlNode::Text(self.rest()[..end].to_string()));
                self.pos += end + 3;
            } else if self.rest().starts_with("<?") {
                let end = self
                    .rest()
                    .find("?>")
                    .ok_or_else(|| self.err("unterminated processing instruction"))?;
                self.pos += end + 2;
            } else if self.rest().starts_with('<') {
                children.push(XmlNode::Element(self.parse_element()?));
            } else {
                let start = self.pos;
                while !self.eof() && self.bytes[self.pos] != b'<' {
                    self.pos += 1;
                }
                let text = self.decode_entities(&self.src[start..self.pos]);
                if !text.is_empty() {
                    children.push(XmlNode::Text(text));
                }
            }
        }
        Ok(XmlElement {
            tag,
            attrs,
            children,
        })
    }

    fn parse_name(&mut self) -> Result<String> {
        let start = self.pos;
        while let Some(ch) = self.rest().chars().next() {
            if ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.' | ':') {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(self.err("expected XML name"));
        }
        Ok(self.src[start..self.pos].to_string())
    }

    fn parse_quoted_raw(&mut self) -> Result<String> {
        let quote = *self
            .bytes
            .get(self.pos)
            .filter(|&&b| b == b'"' || b == b'\'')
            .ok_or_else(|| self.err("expected quoted attribute value"))?;
        self.pos += 1;
        let start = self.pos;
        while !self.eof() && self.bytes[self.pos] != quote {
            self.pos += 1;
        }
        if self.eof() {
            return Err(self.err("unterminated quoted attribute value"));
        }
        let val = self.src[start..self.pos].to_string();
        self.pos += 1;
        Ok(val)
    }

    fn decode_entities(&self, s: &str) -> String {
        if !s.contains('&') {
            return s.to_string();
        }
        let mut out = String::with_capacity(s.len());
        let mut i = 0;
        let bytes = s.as_bytes();
        while i < bytes.len() {
            if bytes[i] == b'&' {
                if let Some(rel_semi) = s[i + 1..].find(';') {
                    let entity = &s[i + 1..i + 1 + rel_semi];
                    let replacement = match entity {
                        "amp" => Some("&".to_string()),
                        "lt" => Some("<".to_string()),
                        "gt" => Some(">".to_string()),
                        "quot" => Some("\"".to_string()),
                        "apos" => Some("'".to_string()),
                        _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                            u32::from_str_radix(&entity[2..], 16)
                                .ok()
                                .and_then(char::from_u32)
                                .map(|c| c.to_string())
                        }
                        _ if entity.starts_with('#') => entity[1..]
                            .parse::<u32>()
                            .ok()
                            .and_then(char::from_u32)
                            .map(|c| c.to_string()),
                        other => self.entities.get(other).cloned(),
                    };
                    if let Some(rep) = replacement {
                        out.push_str(&rep);
                        i += rel_semi + 2;
                        continue;
                    }
                }
            }
            let ch = s[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }
}

// ── RDF/XML Graph Emitter ───────────────────────────────────────────────────

struct RdfXmlEmitter {
    graph: RdfGraph,
    bnode_counter: u64,
    _entities: HashMap<String, String>,
}

impl RdfXmlEmitter {
    fn next_blank(&mut self) -> NodeKey {
        self.bnode_counter += 1;
        NodeKey::Blank(format!("xml_b{}", self.bnode_counter))
    }

    fn extend_scope(
        &mut self,
        elem: &XmlElement,
        parent_ns: &HashMap<String, String>,
        parent_base: Option<&str>,
        parent_lang: Option<&str>,
    ) -> (HashMap<String, String>, Option<String>, Option<String>) {
        let mut ns_map = parent_ns.clone();
        let mut base = parent_base.map(ToOwned::to_owned);
        let mut lang = parent_lang.map(ToOwned::to_owned);

        for (k, v) in &elem.attrs {
            if k == "xmlns" {
                ns_map.insert(String::new(), v.clone());
                self.graph.prefixes.entry(String::new()).or_insert_with(|| v.clone());
            } else if let Some(prefix) = k.strip_prefix("xmlns:") {
                ns_map.insert(prefix.to_string(), v.clone());
                self.graph
                    .prefixes
                    .entry(prefix.to_string())
                    .or_insert_with(|| v.clone());
            } else if k == "xml:base" {
                let resolved = resolve_iri(v, parent_base);
                if self.graph.base.is_none() {
                    self.graph.base = Some(resolved.clone());
                }
                base = Some(resolved);
            } else if k == "xml:lang" {
                lang = if v.trim().is_empty() {
                    None
                } else {
                    Some(v.to_ascii_lowercase())
                };
            }
        }
        (ns_map, base, lang)
    }

    fn expand_qname(&self, name: &str, ns_map: &HashMap<String, String>) -> Result<String> {
        if let Some((prefix, local)) = name.split_once(':') {
            let ns_uri = ns_map.get(prefix).ok_or_else(|| {
                Error::Invalid(format!("RDF/XML undeclared XML namespace prefix '{prefix}'"))
            })?;
            Ok(format!("{ns_uri}{local}"))
        } else if let Some(default_ns) = ns_map.get("") {
            Ok(format!("{default_ns}{name}"))
        } else {
            Ok(name.to_string())
        }
    }

    fn visit_root(
        &mut self,
        root: &XmlElement,
        parent_ns: &HashMap<String, String>,
        parent_base: Option<&str>,
        parent_lang: Option<&str>,
    ) -> Result<()> {
        let (ns_map, base, lang) = self.extend_scope(root, parent_ns, parent_base, parent_lang);
        let root_iri = self.expand_qname(&root.tag, &ns_map)?;
        if root_iri == format!("{}RDF", ns::RDF) {
            for child in &root.children {
                if let XmlNode::Element(el) = child {
                    self.visit_node_element(el, &ns_map, base.as_deref(), lang.as_deref())?;
                }
            }
        } else {
            self.visit_node_element(root, parent_ns, parent_base, parent_lang)?;
        }
        Ok(())
    }

    fn visit_node_element(
        &mut self,
        elem: &XmlElement,
        parent_ns: &HashMap<String, String>,
        parent_base: Option<&str>,
        parent_lang: Option<&str>,
    ) -> Result<NodeKey> {
        let (ns_map, base, lang) = self.extend_scope(elem, parent_ns, parent_base, parent_lang);
        let tag_iri = self.expand_qname(&elem.tag, &ns_map)?;

        let mut about = None;
        let mut rdf_id = None;
        let mut node_id = None;
        let mut prop_attrs = Vec::new();

        for (k, v) in &elem.attrs {
            if k == "xmlns" || k.starts_with("xmlns:") || k.starts_with("xml:") {
                continue;
            }
            let attr_iri = self.expand_qname(k, &ns_map)?;
            if attr_iri == format!("{}about", ns::RDF) {
                about = Some(resolve_iri(v, base.as_deref()));
            } else if attr_iri == format!("{}ID", ns::RDF) {
                rdf_id = Some(resolve_iri(&format!("#{v}"), base.as_deref()));
            } else if attr_iri == format!("{}nodeID", ns::RDF) {
                node_id = Some(v.clone());
            } else if attr_iri == format!("{}type", ns::RDF) {
                prop_attrs.push((attr_iri, RdfTerm::Iri(resolve_iri(v, base.as_deref()))));
            } else {
                prop_attrs.push((attr_iri, RdfTerm::literal(v.clone(), lang.clone(), None)));
            }
        }

        let subject = if let Some(iri) = about.or(rdf_id) {
            NodeKey::Iri(iri)
        } else if let Some(nid) = node_id {
            NodeKey::Blank(nid)
        } else {
            self.next_blank()
        };

        if tag_iri != format!("{}Description", ns::RDF) {
            self.graph
                .push(subject.clone(), ns::RDF_TYPE, RdfTerm::Iri(tag_iri));
        }

        for (pred, obj) in prop_attrs {
            self.graph.push(subject.clone(), pred, obj);
        }

        for child in &elem.children {
            if let XmlNode::Element(prop_el) = child {
                self.visit_property_element(
                    &subject,
                    prop_el,
                    &ns_map,
                    base.as_deref(),
                    lang.as_deref(),
                )?;
            }
        }

        Ok(subject)
    }

    fn visit_property_element(
        &mut self,
        subject: &NodeKey,
        elem: &XmlElement,
        parent_ns: &HashMap<String, String>,
        parent_base: Option<&str>,
        parent_lang: Option<&str>,
    ) -> Result<()> {
        let (ns_map, base, lang) = self.extend_scope(elem, parent_ns, parent_base, parent_lang);
        let pred_iri = self.expand_qname(&elem.tag, &ns_map)?;

        let mut resource = None;
        let mut node_id = None;
        let mut datatype = None;
        let mut parse_type = None;
        let mut extra_prop_attrs = Vec::new();

        for (k, v) in &elem.attrs {
            if k == "xmlns" || k.starts_with("xmlns:") || k.starts_with("xml:") {
                continue;
            }
            let attr_iri = self.expand_qname(k, &ns_map)?;
            if attr_iri == format!("{}resource", ns::RDF) {
                resource = Some(resolve_iri(v, base.as_deref()));
            } else if attr_iri == format!("{}nodeID", ns::RDF) {
                node_id = Some(v.clone());
            } else if attr_iri == format!("{}datatype", ns::RDF) {
                datatype = Some(resolve_iri(v, base.as_deref()));
            } else if attr_iri == format!("{}parseType", ns::RDF) {
                parse_type = Some(v.clone());
            } else if attr_iri == format!("{}ID", ns::RDF) {
                // Reification ID on property ignored for vocabulary harvesting.
            } else {
                extra_prop_attrs.push((attr_iri, v.clone()));
            }
        }

        if let Some(pt) = parse_type.as_deref() {
            match pt {
                "Resource" => {
                    let bnode = self.next_blank();
                    self.graph
                        .push(subject.clone(), pred_iri, node_to_term(bnode.clone()));
                    for child in &elem.children {
                        if let XmlNode::Element(sub_prop) = child {
                            self.visit_property_element(
                                &bnode,
                                sub_prop,
                                &ns_map,
                                base.as_deref(),
                                lang.as_deref(),
                            )?;
                        }
                    }
                    return Ok(());
                }
                "Collection" => {
                    let mut items = Vec::new();
                    for child in &elem.children {
                        if let XmlNode::Element(item_el) = child {
                            let item_node = self.visit_node_element(
                                item_el,
                                &ns_map,
                                base.as_deref(),
                                lang.as_deref(),
                            )?;
                            items.push(node_to_term(item_node));
                        }
                    }
                    let head = self.emit_rdf_list(items);
                    self.graph
                        .push(subject.clone(), pred_iri, node_to_term(head));
                    return Ok(());
                }
                _ => {}
            }
        }

        if let Some(res_iri) = resource {
            let obj_node = NodeKey::Iri(res_iri.clone());
            self.graph
                .push(subject.clone(), pred_iri, RdfTerm::Iri(res_iri));
            for (k, v) in extra_prop_attrs {
                self.graph
                    .push(obj_node.clone(), k, RdfTerm::literal(v, lang.clone(), None));
            }
            return Ok(());
        }

        if let Some(nid) = node_id {
            let obj_node = NodeKey::Blank(nid.clone());
            self.graph
                .push(subject.clone(), pred_iri, RdfTerm::Blank(nid));
            for (k, v) in extra_prop_attrs {
                self.graph
                    .push(obj_node.clone(), k, RdfTerm::literal(v, lang.clone(), None));
            }
            return Ok(());
        }

        let child_elements: Vec<&XmlElement> = elem
            .children
            .iter()
            .filter_map(|n| match n {
                XmlNode::Element(el) => Some(el),
                XmlNode::Text(_) => None,
            })
            .collect();

        if !child_elements.is_empty() {
            for child_el in child_elements {
                let child_node =
                    self.visit_node_element(child_el, &ns_map, base.as_deref(), lang.as_deref())?;
                self.graph
                    .push(subject.clone(), pred_iri.clone(), node_to_term(child_node));
            }
            return Ok(());
        }

        if !extra_prop_attrs.is_empty() {
            let bnode = self.next_blank();
            self.graph
                .push(subject.clone(), pred_iri, node_to_term(bnode.clone()));
            for (k, v) in extra_prop_attrs {
                self.graph
                    .push(bnode.clone(), k, RdfTerm::literal(v, lang.clone(), None));
            }
            return Ok(());
        }

        // Plain/typed literal value
        let mut text = String::new();
        for child in &elem.children {
            if let XmlNode::Text(t) = child {
                text.push_str(t);
            }
        }
        let lit_lang = if datatype.is_some() { None } else { lang };
        self.graph
            .push(subject.clone(), pred_iri, RdfTerm::literal(text, lit_lang, datatype));
        Ok(())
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
    fn parses_seon_style_owl_rdf_xml() {
        let owl = r#"<?xml version="1.0"?>
<!DOCTYPE rdf:RDF [
  <!ENTITY spo "https://nemo.inf.ufes.br/seon/SPO#" >
]>
<rdf:RDF
    xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
    xmlns:rdfs="http://www.w3.org/2000/01/rdf-schema#"
    xmlns:owl="http://www.w3.org/2002/07/owl#"
    xmlns:skos="http://www.w3.org/2004/02/skos/core#"
    xmlns:dct="http://purl.org/dc/terms/"
    xml:base="https://nemo.inf.ufes.br/seon/SPO">

  <owl:Ontology rdf:about="https://nemo.inf.ufes.br/seon/SPO#">
    <dct:title xml:lang="en">SEON Software Process Ontology</dct:title>
    <owl:versionInfo>1.0</owl:versionInfo>
    <dct:publisher>NEMO Research Group</dct:publisher>
  </owl:Ontology>

  <owl:Class rdf:about="&spo;SoftwareIssue">
    <rdfs:label xml:lang="en">Software Issue</rdfs:label>
    <rdfs:label xml:lang="pt">Problema de Software</rdfs:label>
    <skos:altLabel xml:lang="en">Bug Report</skos:altLabel>
    <rdfs:comment xml:lang="en">An anomaly or work item raised against a software product.</rdfs:comment>
  </owl:Class>

  <owl:Class rdf:about="&spo;Defect">
    <rdfs:subClassOf rdf:resource="&spo;SoftwareIssue"/>
    <rdfs:label xml:lang="en">Defect</rdfs:label>
    <owl:equivalentClass rdf:resource="http://open-services.net/ns/cm#Defect"/>
  </owl:Class>

  <owl:ObjectProperty rdf:about="&spo;reportedBy">
    <rdfs:label xml:lang="en">reported by</rdfs:label>
  </owl:ObjectProperty>
</rdf:RDF>
"#;

        let graph = parse_rdf_xml(owl, None).expect("parse rdf/xml");
        let mut opts = ParseOptions::with_default_language();
        opts.scheme_key = Some("seon-spo".into());
        let ir = rdf_graph_to_vocabulary_ir(&graph, "seon-spo", &opts).expect("normalize ir");

        assert_eq!(ir.name, "SEON Software Process Ontology");
        assert_eq!(ir.scheme_version, "1.0");
        assert_eq!(ir.concepts.len(), 3);
        assert_eq!(
            ir.concepts["seon-spo:SoftwareIssue"].pref_label.as_deref(),
            Some("Software Issue")
        );
        assert!(ir.concepts["seon-spo:Defect"]
            .broader_keys
            .contains("seon-spo:SoftwareIssue"));
        assert_eq!(
            ir.concepts["seon-spo:reportedBy"].source_construct,
            SourceConstructKind::RdfProperty
        );
        assert_eq!(ir.crosswalks.len(), 1);
    }
}
