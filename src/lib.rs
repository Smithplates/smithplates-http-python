//! Python HTTP generation from a projected Smithy JSON AST.
//!
//! Use [`generate`] for an in-memory result, or register [`BACKEND`] with
//! the shared HTTP planner. These interfaces are versioned with HTTP core.

mod fastapi;
mod httpx;
mod py_bindings;
mod py_models;

mod resources {
    include!(concat!(env!("OUT_DIR"), "/assets.rs"));
}

use serde_json::Value;
#[cfg(test)]
use smithplates_http_core::model;
pub use smithplates_http_core::strategy::{fresh_avoiding, variant};
use smithplates_http_core::{
    self as core_http, Backend, Renderer, Strategy, TelemetryDeck, View, expose, external,
    external::Programs, http_validate as http, name, namespace, planner,
};
use std::{collections::BTreeSet, path::Path};

/// Renderer and embedded Python HTTP assets.
pub const BACKEND: Backend = Backend {
    language: "python",
    asset,
    http_page: resources::http_page,
    renderer: |model| Box::new(Cache::new(model)),
};

// Custom decks can still refer to the original telemetry classpath.
fn asset(key: &str) -> Option<&'static [u8]> {
    if let Some(name) = key.strip_prefix("python/src/telemetry/") {
        return resources::asset(&format!("python/src/http/telemetry/{name}"));
    }
    resources::asset(key)
}

/// Resolve Python HTTP model class and module names for one projection.
pub fn python_strategy(model: &Value) -> Result<Strategy, String> {
    let mut strategy = Strategy::new("python")?;
    let shapes = model["shapes"].as_object().ok_or("missing shapes")?;
    if !shapes
        .keys()
        .map(|id| name(id))
        .any(|s| matches!(s, "__name__" | "__file__") || s.eq_ignore_ascii_case("__path__"))
    {
        return Ok(strategy);
    }
    // Reserve both classes and modules before applying service filters.
    let mut classes = BTreeSet::new();
    let mut files = BTreeSet::new();
    for (id, shape) in shapes {
        if matches!(
            shape["type"].as_str(),
            Some("structure" | "union" | "enum" | "intEnum")
        ) {
            classes.insert(strategy.base_class(name(id)));
            files.insert(strategy.base_file(name(id)));
        }
    }
    for key in ["__name__", "__file__"] {
        if classes.contains(key) {
            let class = fresh_avoiding(format!("Model{key}"), |s| classes.contains(s));
            strategy.rename_class(key, class);
        }
    }
    // Importing __path__.py replaces the package's search path.
    if files.contains("__path__.py") {
        let stem = fresh_avoiding("model__path__".into(), |stem| {
            files.contains(&format!("{stem}.py"))
        });
        strategy.rewrite_file("__path__.py", format!("{stem}.py"));
    }
    Ok(strategy)
}

/// Generate files in memory. `settings` contains the `python` language block.
/// Relative paths to external templates resolve against `root`.
pub fn generate(
    model: &Value,
    settings: &Value,
    root: &Path,
) -> Result<core_http::Generation, core_http::Diagnostic> {
    core_http::generate(BACKEND, model, settings, root)
}

struct Cache<'a> {
    models: py_models::ValidationCache,
    server: fastapi::Cache<'a>,
    client: httpx::Cache<'a>,
}

impl<'a> Cache<'a> {
    fn new(model: &'a Value) -> Self {
        Self {
            models: Default::default(),
            server: fastapi::Cache::new(model),
            client: httpx::Cache::new(model),
        }
    }
}

impl Renderer for Cache<'_> {
    fn telemetry(&self, settings: &Value, role: &str) -> Option<TelemetryDeck> {
        core_http::settings::instrumented(settings, role).then_some(TelemetryDeck {
            directory: "python/src/http/telemetry",
            signals: match role {
                "server" => &["http", "server"],
                _ => &["http"],
            },
        })
    }

    fn strategy(&self, model: &Value) -> Result<Option<Strategy>, String> {
        Ok(Some(python_strategy(model)?))
    }

    fn render(&mut self, v: &View<'_>, programs: &mut Programs<'_>) -> Result<String, String> {
        match (v.role, v.template) {
            ("models", _) | (_, "models/model_validation.ssp") => {
                py_models::render(v, &mut self.models, programs)
            }
            (_, "operation_bindings.ssp") => py_bindings::render(v, programs),
            ("server", _) => fastapi::render(v, &mut self.server, programs),
            ("client", _) => httpx::render(v, &mut self.client, programs),
            _ => Err(format!("no bundled renderer for {}", v.id)),
        }
    }
}

#[cfg(test)]
fn planned<'a>(v: &View<'a>) -> Result<Programs<'a>, String> {
    let mut settings = v.settings.clone();
    if v.role != "models" && settings["http"][v.role].is_null() {
        settings["http"][v.role] = serde_json::json!({});
    }
    let plan = http::plan(
        v.model,
        v.service,
        v.operations,
        v.language,
        &settings,
        v.root,
        BACKEND.asset,
    )?;
    let mut programs = Programs::new(plan.protected);
    programs.http_page = BACKEND.http_page;
    programs.operations.insert(
        v.service,
        plan.operations.into_iter().map(|op| (op.id, op)).collect(),
    );
    Ok(programs)
}

#[cfg(test)]
mod strategy_tests {
    use super::python_strategy;
    use serde_json::json;

    #[test]
    fn escapes_the_resolved_package_path_filename() {
        let mut model = json!({"shapes":{"sample#__Path__":{"type":"structure"}}});
        let http = python_strategy(&model).unwrap();
        assert_eq!(http.file("__Path__"), "model__path__.py");
        assert_eq!(http.class("__Path__"), "__Path__");
        assert_eq!(http.file("__other__"), "__other__.py");
        assert_eq!(
            smithplates_http_core::Strategy::new("python")
                .unwrap()
                .file("__Path__"),
            "__path__.py"
        );

        model["shapes"]["sample#Model__Path__"] = json!({"type":"union"});
        model["shapes"]["other#Model__path___"] = json!({"type":"enum"});
        let http = python_strategy(&model).unwrap();
        assert_eq!(http.file("__Path__"), "model__path____.py");
        assert_eq!(http.file("Model__Path__"), "model__path__.py");
    }
}
