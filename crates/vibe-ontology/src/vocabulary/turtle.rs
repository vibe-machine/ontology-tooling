//! W3C Turtle 1.1 (and N-Triples) parser producing an [`RdfGraph`].
//!
//! Supports `@prefix`/`PREFIX`, `@base`/`BASE`, `#` comments, `<IRI>`, prefixed
//! names (with `\` escapes), `a` shorthand, single/triple-quoted string literals
//! (`"..."`, `'...'`, `"""..."""`, `'''...'''`) with `@lang` and `^^datatype`,
//! numeric/boolean literals, blank nodes (`_:id` and `[ ... ]` property lists),
//! RDF collections `( ... )`, and `;` / `,` shorthand lists.

use std::collections::HashMap;

use crate::error::{Error, Result};

use super::rdf::{ns, resolve_iri, NodeKey, RdfGraph, RdfTerm};

/// Parse a Turtle or N-Triples document into an [`RdfGraph`].
pub fn parse_turtle(input: &str, initial_base: Option<&str>) -> Result<RdfGraph> {
    let mut parser = TurtleParser::new(input, initial_base);
    parser.parse_document()
}

struct TurtleParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    base: Option<String>,
    prefixes: HashMap<String, String>,
    bnode_counter: u64,
    graph: RdfGraph,
}

impl<'a> TurtleParser<'a> {
    fn new(src: &'a str, initial_base: Option<&str>) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            base: initial_base.map(ToOwned::to_owned),
            prefixes: HashMap::new(),
            bnode_counter: 0,
            graph: RdfGraph {
                triples: Vec::new(),
                base: initial_base.map(ToOwned::to_owned),
                prefixes: Default::default(),
            },
        }
    }

    fn next_blank(&mut self) -> NodeKey {
        self.bnode_counter += 1;
        NodeKey::Blank(format!("b{}", self.bnode_counter))
    }

    fn err(&self, message: impl Into<String>) -> Error {
        let (line, col) = self.line_col();
        Error::Invalid(format!(
            "Turtle parse error at line {line}, col {col}: {}",
            message.into()
        ))
    }

    fn line_col(&self) -> (usize, usize) {
        let prefix = &self.src[..self.pos.min(self.src.len())];
        let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
        let col = match prefix.rfind('\n') {
            Some(idx) => prefix.len() - idx,
            None => prefix.len() + 1,
        };
        (line, col)
    }

    fn eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn skip_ws_and_comments(&mut self) {
        // Skip optional UTF-8 BOM at start
        if self.pos == 0 && self.src.starts_with('\u{feff}') {
            self.pos += 3;
        }
        loop {
            while let Some(b) = self.peek() {
                if b.is_ascii_whitespace() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.peek() == Some(b'#') {
                while let Some(b) = self.peek() {
                    self.pos += 1;
                    if b == b'\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    fn parse_document(&mut self) -> Result<RdfGraph> {
        loop {
            self.skip_ws_and_comments();
            if self.eof() {
                break;
            }
            if self.try_directive()? {
                continue;
            }
            self.parse_triples_statement()?;
        }
        self.graph.base = self.base.clone();
        for (k, v) in &self.prefixes {
            self.graph.prefixes.insert(k.clone(), v.clone());
        }
        Ok(std::mem::take(&mut self.graph))
    }

    fn try_directive(&mut self) -> Result<bool> {
        if self.starts_with_keyword("@prefix") {
            self.pos += "@prefix".len();
            self.parse_prefix_body(true)?;
            return Ok(true);
        }
        if self.starts_with_keyword("@base") {
            self.pos += "@base".len();
            self.parse_base_body(true)?;
            return Ok(true);
        }
        if self.starts_with_ci_keyword("PREFIX") {
            self.pos += "PREFIX".len();
            self.parse_prefix_body(false)?;
            return Ok(true);
        }
        if self.starts_with_ci_keyword("BASE") {
            self.pos += "BASE".len();
            self.parse_base_body(false)?;
            return Ok(true);
        }
        Ok(false)
    }

    fn starts_with_keyword(&self, kw: &str) -> bool {
        let rest = self.rest();
        if !rest.starts_with(kw) {
            return false;
        }
        rest[kw.len()..]
            .chars()
            .next()
            .is_none_or(|c| c.is_ascii_whitespace() || c == '<')
    }

    fn starts_with_ci_keyword(&self, kw: &str) -> bool {
        let rest = self.rest();
        if rest.len() < kw.len() || !rest.is_char_boundary(kw.len()) {
            return false;
        }
        if !rest[..kw.len()].eq_ignore_ascii_case(kw) {
            return false;
        }
        // Ensure it is not a prefixed name like `prefix:foo`
        rest[kw.len()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_whitespace() || c == '<')
    }

    fn parse_prefix_body(&mut self, require_dot: bool) -> Result<()> {
        self.skip_ws_and_comments();
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b == b':' {
                break;
            }
            if b.is_ascii_whitespace() {
                return Err(self.err("expected ':' in prefix declaration"));
            }
            self.pos += 1;
        }
        let prefix = self.src[start..self.pos].to_string();
        if self.peek() != Some(b':') {
            return Err(self.err("expected ':' in prefix declaration"));
        }
        self.pos += 1;
        self.skip_ws_and_comments();
        let iri = self.parse_iriref()?;
        let resolved = resolve_iri(&iri, self.base.as_deref());
        self.prefixes.insert(prefix, resolved);
        if require_dot {
            self.skip_ws_and_comments();
            self.expect_byte(b'.')?;
        }
        Ok(())
    }

    fn parse_base_body(&mut self, require_dot: bool) -> Result<()> {
        self.skip_ws_and_comments();
        let iri = self.parse_iriref()?;
        let resolved = resolve_iri(&iri, self.base.as_deref());
        self.base = Some(resolved);
        if require_dot {
            self.skip_ws_and_comments();
            self.expect_byte(b'.')?;
        }
        Ok(())
    }

    fn parse_triples_statement(&mut self) -> Result<()> {
        self.skip_ws_and_comments();
        if self.peek() == Some(b'[') {
            // Blank node property list as subject; trailing predicate-object list is optional.
            let subject = self.parse_blank_node_property_list()?;
            self.skip_ws_and_comments();
            if self.peek() == Some(b'.') {
                self.pos += 1;
                return Ok(());
            }
            self.parse_predicate_object_list(&subject)?;
            self.skip_ws_and_comments();
            self.expect_byte(b'.')?;
            return Ok(());
        }
        let subject = self.parse_subject()?;
        self.parse_predicate_object_list(&subject)?;
        self.skip_ws_and_comments();
        self.expect_byte(b'.')?;
        Ok(())
    }

    fn parse_subject(&mut self) -> Result<NodeKey> {
        self.skip_ws_and_comments();
        match self.peek() {
            Some(b'<') => Ok(NodeKey::Iri(self.parse_resolved_iriref()?)),
            Some(b'_') if self.rest().starts_with("_:") => Ok(self.parse_blank_node_label()?),
            Some(b'(') => self.parse_collection(),
            Some(b'[') => self.parse_blank_node_property_list(),
            _ => Ok(NodeKey::Iri(self.parse_prefixed_name()?)),
        }
    }

    fn parse_predicate_object_list(&mut self, subject: &NodeKey) -> Result<()> {
        loop {
            self.skip_ws_and_comments();
            if matches!(self.peek(), None | Some(b'.') | Some(b']')) {
                break;
            }
            let predicate = self.parse_verb()?;
            self.parse_object_list(subject, &predicate)?;
            self.skip_ws_and_comments();
            let mut saw_semicolon = false;
            while self.peek() == Some(b';') {
                saw_semicolon = true;
                self.pos += 1;
                self.skip_ws_and_comments();
            }
            if !saw_semicolon || matches!(self.peek(), None | Some(b'.') | Some(b']')) {
                break;
            }
        }
        Ok(())
    }

    fn parse_verb(&mut self) -> Result<String> {
        self.skip_ws_and_comments();
        // Check `a` shorthand (must be followed by whitespace, `<`, `[`, `(`, `"`, `'`, `_`, `+`, `-`, digit)
        if self.peek() == Some(b'a') {
            let next = self.src[self.pos + 1..].chars().next();
            if next.is_some_and(|c| {
                c.is_ascii_whitespace() || matches!(c, '<' | '[' | '(' | '"' | '\'' | '_')
            }) {
                self.pos += 1;
                return Ok(ns::RDF_TYPE.to_string());
            }
        }
        self.parse_iri()
    }

    fn parse_object_list(&mut self, subject: &NodeKey, predicate: &str) -> Result<()> {
        loop {
            self.skip_ws_and_comments();
            let object = self.parse_object()?;
            self.graph
                .push(subject.clone(), predicate.to_string(), object);
            self.skip_ws_and_comments();
            if self.peek() == Some(b',') {
                self.pos += 1;
            } else {
                break;
            }
        }
        Ok(())
    }

    fn parse_object(&mut self) -> Result<RdfTerm> {
        self.skip_ws_and_comments();
        match self.peek() {
            Some(b'<') => Ok(RdfTerm::Iri(self.parse_resolved_iriref()?)),
            Some(b'"') | Some(b'\'') => self.parse_rdf_literal(),
            Some(b'[') => {
                let node = self.parse_blank_node_property_list()?;
                Ok(node_to_term(node))
            }
            Some(b'(') => {
                let node = self.parse_collection()?;
                Ok(node_to_term(node))
            }
            Some(b'_') if self.rest().starts_with("_:") => {
                Ok(node_to_term(self.parse_blank_node_label()?))
            }
            Some(b'+' | b'-' | b'0'..=b'9') => self.parse_numeric_literal(),
            Some(b'.')
                if self
                    .bytes
                    .get(self.pos + 1)
                    .is_some_and(u8::is_ascii_digit) =>
            {
                self.parse_numeric_literal()
            }
            _ => {
                if self.starts_with_bool("true") {
                    self.pos += 4;
                    return Ok(RdfTerm::literal(
                        "true",
                        None,
                        Some(ns::XSD_BOOLEAN.to_string()),
                    ));
                }
                if self.starts_with_bool("false") {
                    self.pos += 5;
                    return Ok(RdfTerm::literal(
                        "false",
                        None,
                        Some(ns::XSD_BOOLEAN.to_string()),
                    ));
                }
                Ok(RdfTerm::Iri(self.parse_prefixed_name()?))
            }
        }
    }

    fn starts_with_bool(&self, word: &str) -> bool {
        let rest = self.rest();
        if !rest.starts_with(word) {
            return false;
        }
        rest[word.len()..].chars().next().is_none_or(|c| {
            c.is_ascii_whitespace() || matches!(c, '.' | ';' | ',' | ']' | ')' | '#')
        })
    }

    fn parse_blank_node_property_list(&mut self) -> Result<NodeKey> {
        self.expect_byte(b'[')?;
        let node = self.next_blank();
        self.skip_ws_and_comments();
        if self.peek() != Some(b']') {
            self.parse_predicate_object_list(&node)?;
            self.skip_ws_and_comments();
        }
        self.expect_byte(b']')?;
        Ok(node)
    }

    fn parse_collection(&mut self) -> Result<NodeKey> {
        self.expect_byte(b'(')?;
        let mut items = Vec::new();
        loop {
            self.skip_ws_and_comments();
            if self.peek() == Some(b')') {
                self.pos += 1;
                break;
            }
            items.push(self.parse_object()?);
        }
        if items.is_empty() {
            return Ok(NodeKey::Iri(ns::RDF_NIL.to_string()));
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
        Ok(head)
    }

    fn parse_blank_node_label(&mut self) -> Result<NodeKey> {
        self.expect_byte(b'_')?;
        self.expect_byte(b':')?;
        let start = self.pos;
        while let Some(ch) = self.rest().chars().next() {
            if ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.') {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
        // Trailing dots belong to statement terminator
        while self.pos > start && self.bytes[self.pos - 1] == b'.' {
            self.pos -= 1;
        }
        if self.pos == start {
            return Err(self.err("empty blank node label"));
        }
        Ok(NodeKey::Blank(self.src[start..self.pos].to_string()))
    }

    fn parse_iri(&mut self) -> Result<String> {
        self.skip_ws_and_comments();
        if self.peek() == Some(b'<') {
            self.parse_resolved_iriref()
        } else {
            self.parse_prefixed_name()
        }
    }

    fn parse_resolved_iriref(&mut self) -> Result<String> {
        let raw = self.parse_iriref()?;
        Ok(resolve_iri(&raw, self.base.as_deref()))
    }

    fn parse_iriref(&mut self) -> Result<String> {
        self.expect_byte(b'<')?;
        let mut out = String::new();
        while !self.eof() {
            let ch = self.next_char().ok_or_else(|| self.err("unterminated IRI"))?;
            match ch {
                '>' => return Ok(out),
                '\\' => out.push(self.parse_unicode_escape()?),
                '\n' | '\r' => return Err(self.err("newline inside IRI reference")),
                other => out.push(other),
            }
        }
        Err(self.err("unterminated IRI reference"))
    }

    fn parse_prefixed_name(&mut self) -> Result<String> {
        let start = self.pos;
        let mut colon_pos = None;
        while let Some(ch) = self.rest().chars().next() {
            if ch == ':' {
                colon_pos = Some(self.pos);
                self.pos += 1;
                break;
            }
            if ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.') {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
        let Some(colon) = colon_pos else {
            return Err(self.err(format!(
                "expected IRI or prefixed name near '{}'",
                self.rest().chars().take(20).collect::<String>()
            )));
        };
        let prefix = &self.src[start..colon];
        let base_ns = self
            .prefixes
            .get(prefix)
            .ok_or_else(|| self.err(format!("undeclared prefix '{prefix}:'")))?
            .clone();

        // Parse local part (PN_LOCAL), handling backslash escapes and percent-encodings
        let mut local = String::new();
        let mut last_was_dot = false;
        while let Some(ch) = self.rest().chars().next() {
            if ch == '\\' {
                self.pos += 1;
                let escaped = self
                    .next_char()
                    .ok_or_else(|| self.err("dangling escape in prefixed name"))?;
                local.push(escaped);
                last_was_dot = false;
            } else if ch == '%' {
                // Percent-encoded hex pair
                if self.pos + 3 <= self.bytes.len()
                    && self.bytes[self.pos + 1].is_ascii_hexdigit()
                    && self.bytes[self.pos + 2].is_ascii_hexdigit()
                {
                    local.push_str(&self.src[self.pos..self.pos + 3]);
                    self.pos += 3;
                    last_was_dot = false;
                } else {
                    break;
                }
            } else if ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.' | ':' | '~') {
                self.pos += ch.len_utf8();
                local.push(ch);
                last_was_dot = ch == '.';
            } else {
                break;
            }
        }
        // A trailing unescaped '.' is the Turtle statement terminator, not part of PN_LOCAL.
        while last_was_dot && local.ends_with('.') {
            local.pop();
            self.pos -= 1;
            last_was_dot = local.ends_with('.');
        }
        Ok(format!("{base_ns}{local}"))
    }

    fn parse_rdf_literal(&mut self) -> Result<RdfTerm> {
        let value = self.parse_string_literal()?;
        if self.peek() == Some(b'@') {
            self.pos += 1;
            let start = self.pos;
            while let Some(b) = self.peek() {
                if b.is_ascii_alphanumeric() || b == b'-' {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.pos == start {
                return Err(self.err("empty language tag after '@'"));
            }
            let lang = self.src[start..self.pos].to_ascii_lowercase();
            return Ok(RdfTerm::literal(value, Some(lang), None));
        }
        if self.rest().starts_with("^^") {
            self.pos += 2;
            let dt = self.parse_iri()?;
            return Ok(RdfTerm::literal(value, None, Some(dt)));
        }
        Ok(RdfTerm::literal(value, None, None))
    }

    fn parse_string_literal(&mut self) -> Result<String> {
        let quote = self.peek().ok_or_else(|| self.err("expected string"))?;
        let is_long = self.bytes.get(self.pos + 1) == Some(&quote)
            && self.bytes.get(self.pos + 2) == Some(&quote);
        if is_long {
            self.pos += 3;
        } else {
            self.pos += 1;
        }

        let mut out = String::new();
        while !self.eof() {
            if is_long {
                if self.bytes.get(self.pos) == Some(&quote)
                    && self.bytes.get(self.pos + 1) == Some(&quote)
                    && self.bytes.get(self.pos + 2) == Some(&quote)
                {
                    self.pos += 3;
                    return Ok(out);
                }
            } else if self.peek() == Some(quote) {
                self.pos += 1;
                return Ok(out);
            }
            let ch = self
                .next_char()
                .ok_or_else(|| self.err("unterminated string literal"))?;
            if ch == '\\' {
                out.push(self.parse_string_escape()?);
            } else {
                out.push(ch);
            }
        }
        Err(self.err("unterminated string literal"))
    }

    fn parse_string_escape(&mut self) -> Result<char> {
        let esc = self
            .next_char()
            .ok_or_else(|| self.err("unterminated escape sequence"))?;
        match esc {
            't' => Ok('\t'),
            'b' => Ok('\u{0008}'),
            'n' => Ok('\n'),
            'r' => Ok('\r'),
            'f' => Ok('\u{000C}'),
            '"' => Ok('"'),
            '\'' => Ok('\''),
            '\\' => Ok('\\'),
            'u' => self.parse_hex_scalar(4),
            'U' => self.parse_hex_scalar(8),
            other => Err(self.err(format!("invalid escape '\\{other}'"))),
        }
    }

    fn parse_unicode_escape(&mut self) -> Result<char> {
        match self.next_char() {
            Some('u') => self.parse_hex_scalar(4),
            Some('U') => self.parse_hex_scalar(8),
            Some(other) => Err(self.err(format!("invalid IRI escape '\\{other}'"))),
            None => Err(self.err("unterminated IRI escape")),
        }
    }

    fn parse_hex_scalar(&mut self, digits: usize) -> Result<char> {
        if self.pos + digits > self.bytes.len() {
            return Err(self.err("truncated unicode escape"));
        }
        let hex = &self.src[self.pos..self.pos + digits];
        self.pos += digits;
        let code = u32::from_str_radix(hex, 16)
            .map_err(|_| self.err(format!("invalid hex escape '{hex}'")))?;
        char::from_u32(code).ok_or_else(|| self.err(format!("invalid unicode scalar U+{hex}")))
    }

    fn parse_numeric_literal(&mut self) -> Result<RdfTerm> {
        let start = self.pos;
        if matches!(self.peek(), Some(b'+' | b'-')) {
            self.pos += 1;
        }
        let mut is_decimal = false;
        let mut is_double = false;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.peek() == Some(b'.')
            && self
                .bytes
                .get(self.pos + 1)
                .is_some_and(u8::is_ascii_digit)
        {
            is_decimal = true;
            self.pos += 1;
            while let Some(b) = self.peek() {
                if b.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_double = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while let Some(b) = self.peek() {
                if b.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        let raw = self.src[start..self.pos].to_string();
        let dt = if is_double {
            ns::XSD_DOUBLE
        } else if is_decimal {
            ns::XSD_DECIMAL
        } else {
            ns::XSD_INTEGER
        };
        Ok(RdfTerm::literal(raw, None, Some(dt.to_string())))
    }

    fn next_char(&mut self) -> Option<char> {
        let ch = self.rest().chars().next()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn expect_byte(&mut self, expected: u8) -> Result<()> {
        if self.peek() == Some(expected) {
            self.pos += 1;
            Ok(())
        } else {
            Err(self.err(format!(
                "expected '{}', found '{}'",
                expected as char,
                self.rest().chars().next().unwrap_or('∅')
            )))
        }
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
    use crate::vocabulary::ir::{ImportMode, ParseOptions, SourceConstructKind};
    use crate::vocabulary::rdf::rdf_graph_to_vocabulary_ir;

    #[test]
    fn parses_oslc_turtle_with_skosxl_and_collections() {
        let ttl = r#"
@prefix rdf:    <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix rdfs:   <http://www.w3.org/2000/01/rdf-schema#> .
@prefix owl:    <http://www.w3.org/2002/07/owl#> .
@prefix skos:   <http://www.w3.org/2004/02/skos/core#> .
@prefix skosxl: <http://www.w3.org/2008/05/skos-xl#> .
@prefix dct:    <http://purl.org/dc/terms/> .
@prefix cm:     <http://open-services.net/ns/cm#> .

<http://open-services.net/ns/cm#> a owl:Ontology ;
    dct:title "OSLC Change Management"@en ;
    owl:versionInfo "3.1" ;
    dct:publisher "OASIS Open" .

cm:ChangeRequest a owl:Class ;
    rdfs:label "Change Request"@en, "Demande de changement"@fr ;
    rdfs:comment """A tracked request to alter a software artifact."""@en .

cm:Defect a owl:Class ;
    rdfs:subClassOf cm:ChangeRequest ;
    skosxl:prefLabel [ a skosxl:Label ; skosxl:literalForm "Defect"@en ] ;
    skosxl:altLabel [ a skosxl:Label ; skosxl:literalForm "Bug"@en ] ;
    skos:hiddenLabel "glitch"@en ;
    skos:notation "OSLC-CM-02" ;
    skos:definition "A confirmed flaw in software."@en ;
    skos:exactMatch <https://nemo.inf.ufes.br/seon/SPO#SoftwareIssue> .

cm:tracksChangeSet a rdf:Property ;
    rdfs:label "tracks change set"@en ;
    rdfs:comment "Links a change request to its change set."@en .

cm:CoreCollection a skos:Collection ;
    skos:prefLabel "Core"@en ;
    skos:member cm:ChangeRequest, cm:DefectCollection .

cm:DefectCollection a skos:Collection ;
    skos:prefLabel "Defects"@en ;
    skos:member cm:Defect .
"#;

        let graph = parse_turtle(ttl, None).expect("parse turtle");
        let mut opts = ParseOptions::with_default_language();
        opts.scheme_key = Some("oslc-cm".into());
        opts.domains = vec!["software-engineering".into()];
        let ir = rdf_graph_to_vocabulary_ir(&graph, "oslc-cm", &opts).expect("normalize ir");

        assert_eq!(ir.scheme_key, "oslc-cm");
        assert_eq!(ir.name, "OSLC Change Management");
        assert_eq!(ir.scheme_version, "3.1");
        assert_eq!(ir.import_mode, ImportMode::OntologyGlossaryProjection);
        assert_eq!(
            ir.governing_body.as_ref().map(|g| g.name.as_str()),
            Some("OASIS Open")
        );
        assert_eq!(ir.concepts.len(), 3);

        let defect = &ir.concepts["oslc-cm:Defect"];
        assert_eq!(defect.pref_label.as_deref(), Some("Defect"));
        assert!(defect.alt_labels.contains("Bug"));
        assert!(defect.hidden_labels.contains("glitch"));
        assert!(defect.notations.contains("OSLC-CM-02"));
        assert_eq!(defect.source_construct, SourceConstructKind::OwlClass);
        assert!(defect.broader_keys.contains("oslc-cm:ChangeRequest"));

        let prop = &ir.concepts["oslc-cm:tracksChangeSet"];
        assert_eq!(prop.source_construct, SourceConstructKind::RdfProperty);

        assert_eq!(ir.collections.len(), 2);
        assert!(ir.collections["oslc-cm:CoreCollection"]
            .sub_collection_keys
            .contains("oslc-cm:DefectCollection"));
        assert!(ir.collections["oslc-cm:DefectCollection"]
            .member_concept_keys
            .contains("oslc-cm:Defect"));

        assert_eq!(ir.crosswalks.len(), 1);
    }
}
