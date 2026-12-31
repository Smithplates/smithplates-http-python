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
pub use smithplates_http_core::strategy::{fresh_avoiding, variant};
use smithplates_http_core::{
    self as core_http, Backend, Renderer, View, expose, external, external::Programs,
    http_validate as http, name, namespace, planner,
};
#[cfg(test)]
use smithplates_http_core::{Strategy, model};
use std::path::Path;

/// Renderer and embedded Python HTTP assets.
pub const BACKEND: Backend = Backend {
    language: "python",
    asset: resources::asset,
    http_page: resources::http_page,
    renderer: |model| Box::new(Cache::new(model)),
};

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
