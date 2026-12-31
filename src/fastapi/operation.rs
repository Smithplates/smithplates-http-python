use super::*;

pub(super) struct Operation<'a> {
    pub id: &'a str,
    pub tag: &'a str,
    pub ws: bool,
    pub method: String,
    pub verb: String,
    pub path: String,
    pub documentation: Option<&'a str>,
    pub input: &'a str,
    pub input_name: String,
    pub parameters: Vec<Member<'a>>,
    pub body: Body,
    pub fields: Vec<Member<'a>>,
    pub request_blob: Option<Blob>,
    pub signature: Option<&'a str>,
    pub output: Option<&'a str>,
    pub response_blob: Option<Blob>,
    pub status: u64,
    pub errors: Vec<ServiceError<'a>>,
    pub auth: bool,
    pub optional_auth: bool,
    pub authenticate: &'static str,
    pub auth_name: String,
}

impl<'a> Operation<'a> {
    pub fn new(
        v: &View<'_>,
        shapes: &'a Value,
        id: &'a str,
        op: &http::Operation<'_>,
        otel: bool,
    ) -> Result<Self, String> {
        let traits = &shapes[id]["traits"];
        let ws = op.websocket;
        let mut path = op.uri.to_owned();
        let tag = traits["smithy.api#tags"][0]
            .as_str()
            .ok_or_else(|| format!("{id}: expected route tag"))?;
        let method = v.strategy.function(name(id));
        let Request {
            input,
            members,
            signature,
            request_blob,
            response_blob,
            body,
            success: output,
            ..
        } = Request::new(v, shapes, op)?;
        let mut input_name = v.strategy.member(name(input));
        let (mut parameters, mut fields): (Vec<_>, Vec<_>) = members
            .into_iter()
            .partition(|m| m.binding != Binding::Body);
        let auth = op.auth.authenticated();
        let optional_auth = op.auth.optional;
        let authenticate = if optional_auth {
            "authenticate_optional_request"
        } else {
            "authenticate_required_request"
        };
        // Flattened arguments use the same aliases on the server and client.
        if !ws {
            let mut taken: Names = parameters
                .iter()
                .chain(&fields)
                .map(|m| m.local.clone())
                .collect();
            taken.insert(method.clone());
            if body == Body::Document {
                taken.insert(input_name.clone());
            }
            let bound = |kind| parameters.iter().any(|m| m.binding == kind);
            let mut runtime = BTreeSet::from([
                "self",
                if response_blob.is_some() {
                    "bytes"
                } else {
                    "dispatch_api_response"
                },
            ]);
            if bound(Binding::Header) {
                runtime.insert("str");
            }
            if bound(Binding::Path) {
                runtime.insert("_encode_path_label");
            }
            if bound(Binding::Query) {
                runtime.insert("_serialize_query_value");
            }
            if bound(Binding::Query) || auth {
                if request_blob.is_some() || response_blob.is_some() || signature.is_some() {
                    runtime.insert("tuple");
                }
                if !parameters
                    .iter()
                    .any(|m| m.binding == Binding::Query && Some(m.raw) == signature)
                {
                    runtime.extend(["quote", "urlencode"]);
                }
            }
            if auth {
                runtime.extend(["apply_operation_auth", "get_auth_verifier", authenticate]);
            }
            if otel {
                runtime.extend([
                    "_client_call",
                    "_prepare_request",
                    "_parse_response",
                    "_client_failure",
                    "_otel_server",
                ]);
            } else {
                runtime.insert("parse_client_response");
            }
            for local in parameters
                .iter_mut()
                .chain(&mut fields)
                .map(|m| &mut m.local)
                .chain(std::iter::once(&mut input_name))
            {
                if runtime.contains(local.as_str()) {
                    *local = fresh(local, &taken);
                }
            }
        }
        for m in parameters.iter().filter(|m| m.binding == Binding::Path) {
            if ws {
                path = path.replace(&format!("{{{}}}", m.raw), &format!("{{{}}}", m.local));
            } else if m.greedy {
                path = path.replace(&format!("{{{}+}}", m.raw), &format!("{{{}:path}}", m.raw));
            }
        }
        let mut auth_reserved: Names = parameters.iter().map(|m| m.local.clone()).collect();
        if matches!(body, Body::Nested | Body::Document) {
            auth_reserved.insert(input_name.clone());
        }
        if matches!(body, Body::Nested | Body::Members) {
            auth_reserved.extend(fields.iter().map(|m| m.local.clone()));
        }
        Ok(Self {
            id,
            tag,
            ws,
            method,
            verb: op.method.to_lowercase(),
            path,
            documentation: traits["smithy.api#documentation"].as_str(),
            input,
            input_name,
            parameters,
            fields,
            body,
            request_blob,
            signature,
            output,
            response_blob,
            status: u64::from(op.status),
            errors: errors(v, shapes, &op.operation_errors)?,
            auth,
            optional_auth,
            authenticate,
            auth_name: fresh("auth", &auth_reserved),
        })
    }
    pub fn signed_json(&self) -> bool {
        self.signature.is_some() && self.request_blob.is_none()
    }
    pub fn manual(&self) -> bool {
        self.signature.is_some() || self.request_blob.is_some()
    }
    pub fn streaming(&self) -> bool {
        self.request_blob.as_ref().is_some_and(|b| b.streaming)
    }
    pub fn flat(&self) -> &[Member<'a>] {
        if self.body == Body::Members {
            &self.fields
        } else {
            &[]
        }
    }
    pub fn document(&self) -> Option<(&str, &'a str)> {
        match self.body {
            Body::Document => Some((&self.input_name, self.input)),
            Body::Nested => Some((&self.fields[0].local, self.fields[0].id())),
            _ => None,
        }
    }
}
