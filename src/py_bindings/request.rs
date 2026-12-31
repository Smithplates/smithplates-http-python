//! Python argument layout shared by FastAPI and both clients.
use super::{Programs, View, http, shape_id};
use serde_json::Value;

const UNIT: &str = "smithy.api#Unit";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Binding {
    Header,
    Path,
    Query,
    Body,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Body {
    Empty,
    Document,
    Nested,
    Members,
}

impl Body {
    fn of(op: &http::Operation<'_>) -> Self {
        let request = &op.request;
        if op.websocket && request.members.is_empty() && request.id != UNIT {
            return Self::Document;
        }
        let fields = request
            .members
            .iter()
            .filter(|m| matches!(m.binding, http::Binding::Payload | http::Binding::Document))
            .count();
        if fields == 0 {
            Self::Empty
        } else if request.blob() || fields != request.members.len() {
            Self::Members
        } else if request.members.len() == 1 && request.members[0].nested {
            Self::Nested
        } else {
            Self::Document
        }
    }
}

/// Validation covers every use of a shared model, including other services and tags.
pub(crate) fn inputs<'a>(
    programs: &'a Programs<'_>,
) -> impl Iterator<Item = (&'a str, Body, bool)> {
    programs
        .operations
        .values()
        .flat_map(|ops| ops.values())
        .filter(|op| op.request.id != UNIT)
        .map(|op| {
            let signed = op.request.payload().is_some_and(|m| m.signed_by.is_some());
            (op.request.id, Body::of(op), signed)
        })
}

#[derive(Clone)]
pub(crate) struct Blob {
    pub media: String,
    pub streaming: bool,
}

impl Blob {
    fn new(member: Option<&http::Member<'_>>, header: Option<(&str, &str)>) -> Option<Self> {
        let blob = member.filter(|m| m.kind == "blob")?;
        let media = header
            .filter(|(key, _)| key.eq_ignore_ascii_case("content-type"))
            .map(|(_, value)| value)
            .or(blob.media_type)
            .unwrap_or("application/octet-stream");
        Some(Self {
            media: media.to_owned(),
            streaming: blob.streaming,
        })
    }
}

#[derive(Clone)]
pub(crate) struct Member<'a> {
    pub raw: &'a str,
    pub local: String,
    pub wire: String,
    pub field: &'a Value,
    pub binding: Binding,
    pub greedy: bool,
    pub required: bool,
    pub default: Option<Value>,
}

pub(crate) fn enum_default<'a>(shape: &'a Value, value: &Value) -> Option<&'a str> {
    shape["members"]
        .as_object()?
        .iter()
        .find_map(|(key, member)| {
            let literal = &member["traits"]["smithy.api#enumValue"];
            (literal == value || (literal.is_null() && value == key)).then_some(key.as_str())
        })
}

impl<'a> Member<'a> {
    pub fn id(&self) -> &'a str {
        self.field["target"].as_str().unwrap_or(UNIT)
    }

    fn new(
        v: &View<'_>,
        shapes: &'a Value,
        input: &str,
        m: &http::Member<'_>,
    ) -> Result<Self, String> {
        let (raw, field) = shapes[input]["members"]
            .as_object()
            .and_then(|members| members.get_key_value(m.key))
            .ok_or_else(|| format!("{}: missing input member '{}'", v.service, m.key))?;
        let binding = match m.binding {
            http::Binding::Header => Binding::Header,
            http::Binding::Label { .. } => Binding::Path,
            http::Binding::Query => Binding::Query,
            http::Binding::Payload | http::Binding::Document => Binding::Body,
            http::Binding::Other(id) => {
                return Err(format!("{input}${raw}: unsupported @{id} binding"));
            }
        };
        let default = m.default.filter(|value| {
            binding != Binding::Path
                && match m.kind {
                    "enum" | "intEnum" => enum_default(v.shape(m.target), value).is_some(),
                    "boolean" => value.is_boolean(),
                    "string" => value.is_string(),
                    "byte" | "short" | "integer" | "long" | "bigInteger" | "float" | "double"
                    | "bigDecimal" => value.is_number(),
                    "list" | "set" => value.as_array().is_some_and(Vec::is_empty),
                    "map" => value.as_object().is_some_and(serde_json::Map::is_empty),
                    _ => false,
                }
        });
        Ok(Self {
            raw,
            local: v.strategy.member(raw),
            wire: m.wire.to_owned(),
            field,
            binding,
            greedy: matches!(m.binding, http::Binding::Label { greedy: true, .. }),
            required: m.required && (v.role == "server" || default.is_none()),
            default: default.cloned(),
        })
    }
}

pub(crate) struct Request<'a> {
    pub input: &'a str,
    pub members: Vec<Member<'a>>,
    pub body: Body,
    pub signature: Option<&'a str>,
    pub request_blob: Option<Blob>,
    pub response_blob: Option<Blob>,
    pub output: Option<&'a str>,
    pub success: Option<&'a str>,
}

impl<'a> Request<'a> {
    pub fn new(v: &View<'_>, shapes: &'a Value, op: &http::Operation<'_>) -> Result<Self, String> {
        let request = &op.request;
        let response = &op.response;
        let input = shape_id(shapes, request.id)?;
        let mut members = request
            .ordered()
            .map(|m| Member::new(v, shapes, input, m))
            .collect::<Result<Vec<_>, _>>()?;
        // Python's positional API puts the greedy label after all ordinary labels.
        if let Some(index) = members.iter().position(|m| m.greedy) {
            let rest = &mut members[index..];
            let end = rest.partition_point(|m| m.binding == Binding::Path);
            rest[..end].rotate_left(1);
        }
        let signature = request
            .payload()
            .and_then(|m| m.signed_by)
            .map(|name| {
                members
                    .iter()
                    .find(|m| m.raw == name)
                    .map(|m| m.raw)
                    .ok_or_else(|| format!("{}: missing signature parameter {name}", op.id))
            })
            .transpose()?;
        // FastAPI uses an explicit Content-Type header before the blob's media type.
        let server_header = |header| if v.role == "server" { header } else { None };
        let request_blob = Blob::new(request.payload(), server_header(request.static_header));
        let response_blob = Blob::new(response.payload(), server_header(response.static_header));
        let output = (response.id != UNIT)
            .then(|| shape_id(shapes, response.id))
            .transpose()?;
        let success = if !op.websocket
            && response.headers().next().is_none()
            && let Some(payload) = response.payload()
        {
            Some(shape_id(shapes, payload.target)?)
        } else {
            output
        };
        Ok(Self {
            input,
            members,
            body: Body::of(op),
            signature,
            request_blob,
            response_blob,
            output,
            success,
        })
    }
}
