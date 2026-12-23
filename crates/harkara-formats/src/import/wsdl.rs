//! WSDL 1.1 with SOAP 1.1 or 1.2 bindings.

use super::{url, Draft};
use crate::ImportError;
use roxmltree::{Document, Node};
use serde_json::json;

const WSDL: &str = "http://schemas.xmlsoap.org/wsdl/";
const SOAP_11: &str = "http://schemas.xmlsoap.org/wsdl/soap/";
const SOAP_12: &str = "http://schemas.xmlsoap.org/wsdl/soap12/";
const SCHEMA: &str = "http://www.w3.org/2001/XMLSchema";

fn child<'a, 'i>(n: Node<'a, 'i>, ns: &str, name: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| c.has_tag_name((ns, name)))
}
/// The name without its prefix.
fn local(s: &str) -> &str {
    s.rsplit(':').next().unwrap_or(s)
}

pub(super) fn read(text: &str) -> Result<Draft, ImportError> {
    // Entities are off by default, so a small file cannot expand into a huge one.
    let doc = Document::parse(text).map_err(|_| ImportError::NotACollection)?;
    let root = doc.root_element();
    if !root.has_tag_name((WSDL, "definitions")) {
        return Err(ImportError::NotACollection);
    }
    let all = |name: &'static str| {
        root.children()
            .filter(move |c| c.has_tag_name((WSDL, name)))
    };
    let named = |kind: &'static str, name: &str| {
        let name = local(name).to_owned();
        all(kind).find(move |n| n.attribute("name") == Some(&name))
    };
    let mut draft = Draft::default();
    let service = all("service").next().and_then(|s| s.attribute("name"));
    draft.name = root
        .attribute("name")
        .or(service)
        .unwrap_or("SOAP service")
        .into();
    let ports: Vec<_> = all("service")
        .flat_map(|s| s.children().filter(|c| c.has_tag_name((WSDL, "port"))))
        .filter_map(|p| {
            let soap = |ns| Some((ns, child(p, ns, "address")?.attribute("location")?));
            let (version, address) = soap(SOAP_11).or_else(|| soap(SOAP_12))?;
            let binding = named("binding", p.attribute("binding")?)?;
            Some((
                p.attribute("name").unwrap_or_default(),
                version,
                address,
                binding,
            ))
        })
        .collect();
    for (port, version, address, binding) in &ports {
        let interface = binding.attribute("type").and_then(|t| named("portType", t));
        let mut items = vec![];
        for op in binding
            .children()
            .filter(|c| c.has_tag_name((WSDL, "operation")))
        {
            let name = op.attribute("name").unwrap_or_default();
            let action = child(op, version, "operation").and_then(|o| o.attribute("soapAction"));
            let action = action.unwrap_or_default();
            let same =
                |c: &Node| c.has_tag_name((WSDL, "operation")) && c.attribute("name") == Some(name);
            let input = interface
                .and_then(|i| i.children().find(same))
                .and_then(|o| child(o, WSDL, "input"))
                .and_then(|i| named("message", i.attribute("message")?));
            let part = input.and_then(|m| child(m, WSDL, "part"));
            let element = part.and_then(|p| p.attribute("element"));
            let content = match element.and_then(|e| find_element(root, local(e))) {
                Some(e) => sample(root, e, 2),
                None => format!("    <{name}/>\n"),
            };
            let (envelope, headers) = if *version == SOAP_12 {
                let kind = format!("application/soap+xml; charset=utf-8; action=\"{action}\"");
                (
                    "http://www.w3.org/2003/05/soap-envelope",
                    json!([{"key": "Content-Type", "value": kind}]),
                )
            } else {
                let kind = json!({"key": "Content-Type", "value": "text/xml; charset=utf-8"});
                let action = json!({"key": "SOAPAction", "value": format!("\"{action}\"")});
                (
                    "http://schemas.xmlsoap.org/soap/envelope/",
                    json!([kind, action]),
                )
            };
            let body = format!("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<soap:Envelope xmlns:soap=\"{envelope}\">\n  <soap:Body>\n{content}  </soap:Body>\n</soap:Envelope>\n");
            items.push(json!({"name": name, "request": {"method": "POST", "header": headers, "url": url(address, vec![]),
                "body": {"mode": "raw", "raw": body, "options": {"raw": {"language": "xml"}}}}}));
        }
        if ports.len() == 1 {
            draft.items = items;
        } else {
            draft.items.push(json!({"name": port, "item": items}));
        }
    }
    if ports.is_empty() {
        let name = draft.name.clone();
        draft.warn(&name, "the file has no SOAP address");
    }
    Ok(draft)
}

fn schemas<'a, 'i>(root: Node<'a, 'i>) -> impl Iterator<Item = Node<'a, 'i>> {
    root.descendants()
        .filter(|n| n.has_tag_name((SCHEMA, "schema")))
}

fn find_element<'a, 'i>(root: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    let is = |c: &Node| c.has_tag_name((SCHEMA, "element")) && c.attribute("name") == Some(name);
    schemas(root).find_map(|s| s.children().find(is))
}

/// XML with a value for each simple field. Types inside themselves stop at the depth limit.
fn sample(root: Node, element: Node, depth: usize) -> String {
    let name = element.attribute("name").unwrap_or("item");
    let pad = "  ".repeat(depth);
    let schema = element
        .ancestors()
        .find(|n| n.has_tag_name((SCHEMA, "schema")));
    let space = schema
        .and_then(|s| s.attribute("targetNamespace"))
        .filter(|_| depth == 2);
    let space = space.map(|s| format!(" xmlns=\"{s}\"")).unwrap_or_default();
    let kind = element.attribute("type").map(local).unwrap_or_default();
    let is =
        |c: &Node| c.has_tag_name((SCHEMA, "complexType")) && c.attribute("name") == Some(kind);
    let complex = child(element, SCHEMA, "complexType")
        .or_else(|| schemas(root).find_map(|s| s.children().find(is)));
    let Some(complex) = complex.filter(|_| depth < 7) else {
        let value = match kind {
            "int" | "integer" | "long" | "short" | "decimal" | "double" | "float" => "0",
            "boolean" => "true",
            "date" => "2024-01-01",
            "dateTime" => "2024-01-01T00:00:00Z",
            _ => "string",
        };
        return format!("{pad}<{name}{space}>{value}</{name}>\n");
    };
    let groups = ["sequence", "all", "choice"];
    let fields = complex
        .descendants()
        .filter(|n| n.has_tag_name((SCHEMA, "element")))
        // Only this type's own fields, not those of a type written inside one of them.
        .filter(|n| {
            n.ancestors()
                .skip(1)
                .take_while(|a| *a != complex)
                .all(|a| groups.contains(&a.tag_name().name()))
        });
    let inner: String = fields
        .filter_map(|f| match f.attribute("ref") {
            Some(r) => find_element(root, local(r)),
            None => Some(f),
        })
        .map(|f| sample(root, f, depth + 1))
        .collect();
    format!("{pad}<{name}{space}>\n{inner}{pad}</{name}>\n")
}
