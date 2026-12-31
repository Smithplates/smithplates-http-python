use super::{literal, response_key};
use crate::{View, http, name};
use serde_json::Value;
use std::collections::BTreeSet;

const UNIT: &str = "smithy.api#Unit";
const PROBLEM: &str = "smithplates.codegen.http#httpProblem";
const STATIC_HEADER: &str = "smithplates.codegen.http#httpStaticHeader";
type Headers = Vec<(String, String)>;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Variant {
    // Equal wire type names can refer to different shapes (e.g. blob aliases).
    model: Option<String>,
    type_name: String,
    pub status: u64,
    media_type: Option<String>,
    headers: Headers,
    static_headers: Headers,
}

crate::expose!(Variant { status } computed {
    type_literal: Text,
    media_type_literal: Text,
    has_headers: Bool,
    has_static_headers: Bool,
    header_pairs: Text,
    static_header_pairs: Text
});

impl Variant {
    pub fn type_literal(&self) -> String {
        literal(&self.type_name)
    }

    pub fn media_type_literal(&self) -> String {
        super::optional_literal(&self.media_type)
    }

    pub fn has_headers(&self) -> bool {
        !self.headers.is_empty()
    }

    pub fn has_static_headers(&self) -> bool {
        !self.static_headers.is_empty()
    }

    pub fn header_pairs(&self) -> String {
        pairs(&self.headers)
    }

    pub fn static_header_pairs(&self) -> String {
        pairs(&self.static_headers)
    }

    fn empty(status: u64) -> Self {
        Self {
            model: None,
            type_name: "__empty__".into(),
            status,
            media_type: None,
            headers: Vec::new(),
            static_headers: Vec::new(),
        }
    }
}

fn pairs(headers: &Headers) -> String {
    let items = headers
        .iter()
        .map(|(k, v)| format!("({}, {})", Value::String(k.clone()), literal(v)))
        .collect::<Vec<_>>();
    let suffix = if items.len() == 1 { "," } else { "" };
    format!("({}{suffix})", items.join(", "))
}

fn attribute(v: &View<'_>, shape: &Value, member: &http::Member<'_>) -> String {
    if v.role == "client" {
        return member.json_name.to_owned();
    }
    let field = member.key;
    let keyword = matches!(field, "True" | "False" | "None")
        || (field != "id" && v.strategy.member(field) == format!("{field}_"));
    let mut attr = field.to_owned();
    if keyword || field.starts_with('_') {
        while shape["members"].get(&attr).is_some() {
            attr.insert_str(0, "field_");
        }
    }
    attr
}

fn static_headers(response: &http::Response<'_>, flattened: Option<&Value>) -> Headers {
    let mut headers = Vec::new();
    let header = match flattened {
        Some(shape) => {
            let header = &shape["traits"][STATIC_HEADER];
            header["name"].as_str().zip(header["value"].as_str())
        }
        None => response.static_header,
    };
    if let Some((name, value)) = header {
        headers.push((name.into(), value.into()));
    }
    if (response.problem.is_some() || flattened.is_some_and(|s| s["traits"].get(PROBLEM).is_some()))
        && !headers.iter().any(|(k, _)| k == "Content-Type")
    {
        headers.push(("Content-Type".into(), "application/problem+json".into()));
        headers.sort();
    }
    headers
}

fn payload_type(v: &View<'_>, id: &str) -> Result<String, String> {
    let mut target = id;
    let mut seen = BTreeSet::new();
    let mut result = String::new();
    loop {
        if !seen.insert(target) {
            return Err(format!("{id}: recursive payload collection"));
        }
        let shape = v.shape(target);
        match shape["type"].as_str() {
            Some(kind @ ("list" | "map")) => {
                let (prefix, child) = if kind == "list" {
                    ("List[", "member")
                } else {
                    ("Map[String, ", "value")
                };
                result.push_str(prefix);
                target = shape[child]["target"]
                    .as_str()
                    .ok_or_else(|| format!("{target}: missing {child} target"))?;
            }
            Some(
                kind @ ("string" | "integer" | "long" | "float" | "double" | "bigDecimal"
                | "bigInteger" | "boolean" | "blob" | "document" | "timestamp"),
            ) if !target.starts_with("smithy.api#") => {
                result.push_str(&kind[..1].to_ascii_uppercase());
                result.push_str(&kind[1..]);
                break;
            }
            None if !target.starts_with("smithy.api#") => {
                return Err(format!("undefined payload shape '{target}'"));
            }
            _ if result.is_empty() => return Ok(response_key(v, target).to_owned()),
            _ => {
                result.push_str(name(target));
                break;
            }
        }
    }
    result.push_str(&"]".repeat(seen.len() - 1));
    Ok(result)
}

fn resolve(
    v: &View<'_>,
    response: &http::Response<'_>,
    error: bool,
    websocket: bool,
) -> Result<Variant, String> {
    let id = response.id;
    let status = u64::from(response.status);
    if id == UNIT {
        return Ok(Variant::empty(status));
    }
    let shape = v.shape(id);
    let headers: Headers = response
        .headers()
        .map(|m| (attribute(v, shape, m), m.wire.to_owned()))
        .collect();
    let payload = response.payload();
    let blob = payload.filter(|m| !error && m.kind == "blob");
    let media_type = if !headers.is_empty() && headers.len() == response.members.len() {
        None
    } else if let Some(blob) = blob {
        Some(blob.media_type.unwrap_or("application/octet-stream").into())
    } else {
        Some("application/json".into())
    };
    let flattened = payload
        .filter(|_| headers.is_empty() && !websocket)
        .map(|m| m.target);
    // Binary payloads keep the wrapper's static headers. Modeled errors keep its identity.
    let source = flattened.filter(|_| blob.is_none()).map(|id| v.shape(id));
    let (model, type_name) = match flattened {
        Some(target) if !error => (target, payload_type(v, target)?),
        _ => (id, response_key(v, id).to_owned()),
    };
    Ok(Variant {
        model: (model != UNIT).then(|| model.to_owned()),
        type_name,
        status,
        media_type,
        headers,
        static_headers: static_headers(response, source),
    })
}

pub(crate) fn success(v: &View<'_>, op: &http::Operation<'_>) -> Result<Variant, String> {
    resolve(v, &op.response, false, op.websocket)
}

pub(super) fn variants(v: &View<'_>, op: &http::Operation<'_>) -> Result<Vec<Variant>, String> {
    let mut variants = vec![success(v, op)?];
    if v.role == "client" {
        for error in op.errors() {
            variants.push(resolve(v, error, true, false)?);
        }
        let mut seen = BTreeSet::new();
        variants.retain(|variant| {
            seen.insert((
                variant
                    .model
                    .clone()
                    .unwrap_or_else(|| variant.type_name.clone()),
                variant.status,
            ))
        });
        if op.empty_success && !variants.iter().any(|v| v.status == 204) {
            variants.push(Variant::empty(204));
        }
    } else {
        for error in &op.operation_errors {
            variants.push(resolve(v, error, true, false)?);
        }
    }
    Ok(variants)
}
