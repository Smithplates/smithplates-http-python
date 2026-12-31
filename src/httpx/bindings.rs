use super::{Framework, Import, Value, View, name};
use crate::{
    http,
    py_bindings::{request::*, shape_id},
};
use std::cell::OnceCell;
use std::collections::BTreeSet;

const UNIT: &str = "smithy.api#Unit";

pub(super) fn target(field: &Value) -> &str {
    field["target"].as_str().unwrap_or(UNIT)
}

fn timestamp_format<'a>(member: &'a Value, shape: &'a Value) -> Option<&'a str> {
    member["traits"]["smithy.api#timestampFormat"]
        .as_str()
        .or_else(|| shape["traits"]["smithy.api#timestampFormat"].as_str())
}

pub(super) fn fields(shape: &Value) -> impl Iterator<Item = (&str, &Value)> {
    shape["members"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, f)| (k.as_str(), f))
}

pub(super) fn json_name<'a>(key: &'a str, field: &'a Value) -> &'a str {
    field["traits"]["smithy.api#jsonName"]
        .as_str()
        .unwrap_or(key)
}

impl Member<'_> {
    pub(super) fn timestamp<'v>(&'v self, v: &'v View<'_>) -> Option<&'v str> {
        let shape = v.shape(self.id());
        if shape["type"] == "list" {
            let member = &shape["member"];
            let element = v.shape(target(member));
            if element["type"] != "timestamp" {
                return None;
            }
            if self.binding == Binding::Query
                && let Some(format) = timestamp_format(member, element)
            {
                return Some(format);
            }
            // Older projections placed the format on the outer query member.
        } else if shape["type"] != "timestamp" {
            return None;
        }
        Some(timestamp_format(self.field, shape).unwrap_or("date-time"))
    }

    pub(super) fn annotation(&self, v: &View<'_>, fw: &Framework) -> String {
        let route = self.binding != Binding::Body;
        let mut ty = render_type(v, fw, self.id(), route, self.timestamp(v), &mut Vec::new());
        if !self.required {
            ty.push_str(" | None");
        }
        ty
    }
}

// Keep framework aliases separate from user types named Decimal or datetime.
fn render_type<'a>(
    v: &'a View<'_>,
    fw: &Framework,
    id: &'a str,
    route: bool,
    format: Option<&str>,
    stack: &mut Vec<&'a str>,
) -> String {
    let shape = v.shape(id);
    match shape["type"].as_str() {
        Some("bigDecimal") => fw.local("Decimal"),
        Some("timestamp") if format == Some("epoch-seconds") => "float".into(),
        Some("timestamp") => fw.local("datetime"),
        Some("list" | "set" | "map") if !stack.contains(&id) => {
            stack.push(id);
            let map = shape["type"] == "map";
            let child = &shape[if map { "value" } else { "member" }];
            let inner = target(child);
            let format = if route {
                format
            } else {
                timestamp_format(child, v.shape(inner))
            };
            let mut ty = render_type(v, fw, inner, route, format, stack);
            stack.pop();
            if !route && !shape["traits"]["smithy.api#sparse"].is_null() {
                ty.push_str(" | None");
            }
            if map {
                format!("dict[str, {ty}]")
            } else {
                format!("list[{ty}]")
            }
        }
        _ if id == UNIT => "None".to_owned(),
        _ => v.strategy.render_type(v.model, id, false),
    }
}

#[derive(Default)]
pub(super) struct Types {
    pub imports: BTreeSet<Import>,
    pub datetime: bool,
    pub decimal: bool,
}

impl Types {
    pub fn add(&mut self, v: &View<'_>, member: &Member<'_>, flattened: bool) {
        let mut id = member.id();
        let mut seen = BTreeSet::new();
        while seen.insert(id) {
            let shape = v.shape(id);
            match shape["type"].as_str() {
                Some("map") => id = target(&shape["value"]),
                Some("list" | "set") => id = target(&shape["member"]),
                Some("structure" | "union" | "enum" | "intEnum") if id != UNIT => {
                    self.imports.insert(Import::new(v, id));
                    break;
                }
                Some("bigDecimal") => {
                    self.decimal |= flattened;
                    break;
                }
                Some("timestamp") => {
                    self.datetime |= member.timestamp(v) != Some("epoch-seconds");
                    break;
                }
                _ => break,
            }
        }
    }
}

fn needs_mask<'a>(v: &'a View<'_>, input: &'a str) -> bool {
    let mut visited = BTreeSet::new();
    let mut pending = vec![input];
    while let Some(id) = pending.pop() {
        if !visited.insert(id) {
            continue;
        }
        let shape = v.shape(id);
        for (_, field) in fields(shape) {
            if shape["type"] == "structure"
                && !field["traits"]["smithplates.codegen.http#explicitNull"].is_null()
            {
                return true;
            }
            pending.push(target(field));
        }
        for slot in ["member", "key", "value"] {
            if let Some(field) = shape.get(slot) {
                pending.push(target(field));
            }
        }
    }
    false
}

#[derive(Clone)]
pub(super) struct Operation<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub method: String,
    pub tag: &'a str,
    pub traits: &'a Value,
    pub uri: String,
    pub verb: String,
    pub status: u64,
    pub empty_success: bool,
    pub ws: bool,
    pub auth: bool,
    pub optional_auth: bool,
    pub input: &'a str,
    pub output: Option<&'a str>,
    pub members: Vec<Member<'a>>,
    pub body: Body,
    pub document_param: Option<String>,
    pub signature: Option<&'a str>,
    pub multipart: Option<(String, &'a str)>,
    pub request: Option<Blob>,
    pub response: Option<Blob>,
    masked: OnceCell<bool>,
    pub success: Option<&'a str>,
    pub errors: Vec<&'a str>,
}

impl<'a> Operation<'a> {
    pub fn new(
        v: &View<'_>,
        shapes: &'a Value,
        id: &'a str,
        op: &http::Operation<'_>,
    ) -> Result<Self, String> {
        let traits = &shapes[id]["traits"];
        let Request {
            input,
            members,
            body,
            signature,
            request_blob: request,
            response_blob: response,
            output,
            success,
        } = Request::new(v, shapes, op)?;
        let document_param = match body {
            Body::Nested => Some(members[0].local.clone()),
            Body::Document => Some(v.strategy.member(name(input))),
            _ => None,
        };
        let multipart = members.iter().find_map(|m| {
            m.field["traits"]["smithplates.codegen.http#multipartFile"]
                .as_str()
                .map(|filename| (m.wire.clone(), filename))
        });
        let errors = op
            .errors()
            .map(|error| shape_id(shapes, error.id))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            id,
            name: name(id),
            method: v.strategy.function(name(id)),
            traits,
            uri: op.uri.to_owned(),
            verb: op.method.to_uppercase(),
            status: u64::from(op.status),
            empty_success: op.empty_success,
            tag: traits["smithy.api#tags"][0].as_str().unwrap_or("default"),
            ws: op.websocket,
            auth: op.auth.authenticated(),
            optional_auth: op.auth.optional,
            input,
            output,
            members,
            body,
            document_param,
            signature,
            multipart,
            request,
            response,
            masked: OnceCell::new(),
            success,
            errors,
        })
    }

    // Only the response and REST client pages need to walk the input graph.
    pub fn masked(&self, v: &View<'_>) -> bool {
        *self.masked.get_or_init(|| {
            !self.ws
                && self.signature.is_none()
                && self.request.is_none()
                && self.body != Body::Empty
                && needs_mask(v, self.input)
        })
    }

    pub fn success_model(&self) -> Option<&'a str> {
        self.success.filter(|_| self.response.is_none())
    }

    pub fn response_models(&self) -> impl Iterator<Item = &'a str> + '_ {
        self.success_model()
            .into_iter()
            .chain(self.errors.iter().copied())
    }

    pub fn extra_204(&self) -> bool {
        self.status != 204 && self.empty_success
    }

    pub fn empty_response(&self) -> bool {
        self.success.is_none() || self.extra_204()
    }

    // Streaming successes are yielded directly by the transport context manager.
    pub fn parses_response(&self) -> bool {
        !self.download() || !self.errors.is_empty() || self.empty_response()
    }

    pub fn response_type(&self, types: impl Iterator<Item = String>) -> String {
        let mut names = Vec::new();
        for ty in types {
            if !names.contains(&ty) {
                names.push(ty);
            }
        }
        if self.empty_response() {
            names.push("None".into());
        }
        names.join(" | ")
    }

    pub fn bound(&self, binding: Binding) -> impl Iterator<Item = &Member<'a>> {
        self.members.iter().filter(move |m| m.binding == binding)
    }

    pub fn has(&self, binding: Binding) -> bool {
        self.bound(binding).next().is_some()
    }

    pub fn signed_json(&self) -> bool {
        self.signature.is_some() && self.request.is_none()
    }
    pub fn upload(&self) -> bool {
        self.request.as_ref().is_some_and(|b| b.streaming)
    }
    pub fn download(&self) -> bool {
        self.response.as_ref().is_some_and(|b| b.streaming)
    }
    pub fn member_json(&self) -> bool {
        self.body == Body::Members && self.request.is_none() && self.signature.is_none()
    }
}
