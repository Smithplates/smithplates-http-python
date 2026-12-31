use super::{http, literal, string_tuple};

pub(super) struct SchemeLiterals {
    pub id: String,
    pub location: String,
    pub name: String,
    pub prefix: String,
}

crate::expose!(SchemeLiterals {
    id,
    location,
    name,
    prefix
});

impl SchemeLiterals {
    pub fn new(scheme: &http::Scheme<'_>, client: bool) -> Self {
        let prefix = match scheme.prefix {
            Some(text)
                if !client
                    && !text.contains(['"', '\\'])
                    && (text.contains('\n') || text.encode_utf16().count() > 100) =>
            {
                format!("\"\"\"{text}\"\"\"")
            }
            prefix => prefix.map_or_else(|| "None".into(), literal),
        };
        Self {
            id: literal(scheme.id),
            location: literal(scheme.location),
            name: literal(scheme.name),
            prefix,
        }
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Auth {
    ids: Vec<String>,
    pub anonymous: bool,
}

crate::expose!(Auth { anonymous } computed { formatted_ids: Text });

impl Auth {
    pub fn new(auth: &http::Alternatives<'_>, client: bool) -> Self {
        let anonymous = auth.optional || !auth.authenticated();
        let mut ids: Vec<_> = auth.active.iter().map(|s| s.id.to_owned()).collect();
        if client && anonymous {
            ids.push("smithy.api#noAuth".into());
        }
        Self { ids, anonymous }
    }

    pub fn formatted_ids(&self) -> String {
        string_tuple(&self.ids, 12)
    }
}
