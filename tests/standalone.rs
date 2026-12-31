//! Compare the public renderer, in-memory API and executable.
use serde_json::{Value, json};
use smithplates_http_python::{BACKEND, generate};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

fn invoke(model: &Value, config: &Value, root: &Path, args: &[&str]) -> Output {
    fs::write(root.join("settings.json"), config.to_string()).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_smithplates-http-python"))
        .current_dir(root)
        .env_remove("SMITHY_ROOT_DIR")
        .env_remove("SMITHY_PLUGIN_DIR")
        .args(["--settings", "settings.json"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(model.to_string().as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut result = BTreeMap::new();
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                result.insert(
                    path.strip_prefix(root).unwrap().to_owned(),
                    fs::read(path).unwrap(),
                );
            }
        }
    }
    result
}

fn catalog() -> Value {
    serde_json::from_str(include_str!("catalog.json")).unwrap()
}

fn settings() -> Value {
    json!({"python":{"http":{
        "server":{}, "client":{"httpLibrary":"httpx2","mode":"both"},
        "outputs":[{"sourceOutputDir":"src/generated","testOutputDir":"tests"}]
    }}})
}

#[test]
fn websocket_multipart_errors_prevent_client_publication() {
    let mut model: Value = serde_json::from_str(include_str!("requests.json")).unwrap();
    model["shapes"]["example#Upload"]["traits"]["smithplates.codegen.http#websocket"] = json!({});
    let root = tempfile::tempdir().unwrap();
    for library in ["httpx", "httpx2"] {
        let config = json!({"python":{"http":{
            "client":{"httpLibrary":library},
            "outputs":[{"sourceOutputDir":"src","testOutputDir":"tests"}]
        }}});
        generate(&model, &config, root.path()).unwrap();
        for (target, reason) in [
            ("smithy.api#Blob", "required string route member 'fileName'"),
            ("smithy.api#String", "non-streaming blob payload"),
        ] {
            let mut invalid = model.clone();
            let members = &mut invalid["shapes"]["example#UploadInput"]["members"];
            members.as_object_mut().unwrap().remove("fileName");
            members["data"]["target"] = target.into();
            let result = invoke(&invalid, &config, root.path(), &["--output", "out"]);
            assert!(!result.status.success());
            let error = String::from_utf8_lossy(&result.stderr);
            assert!(error.contains(reason), "{error}");
            assert!(!root.path().join("out").exists());
        }
    }
}

#[test]
fn multipart_filenames_must_be_supplied_by_the_caller() {
    let mut model: Value = serde_json::from_str(include_str!("requests.json")).unwrap();
    let mut config = settings();
    let field = "/shapes/example#UploadInput/members/fileName";
    let root = tempfile::tempdir().unwrap();
    for library in ["httpx", "httpx2"] {
        config["python"]["http"]["client"]["httpLibrary"] = library.into();
        for binding in ["smithy.api#httpQuery", "smithy.api#httpHeader"] {
            let filename = |target| json!({"target":target,"traits":{"smithy.api#required":{}, (binding):"file"}});
            let mut direct = filename("smithy.api#String");
            direct["traits"]["smithy.api#default"] = "local.bin".into();
            for member in [direct, filename("example#FileName")] {
                *model.pointer_mut(field).unwrap() = member;
                let error = generate(&model, &config, root.path()).unwrap_err();
                assert!(
                    error.message.contains("@multipartFile") && error.message.contains("fileName"),
                    "{error}"
                );
                let result = invoke(&model, &config, root.path(), &["--output", "output"]);
                assert!(!result.status.success());
                assert_eq!(result.stderr, format!("smithplates: {error}\n").as_bytes());
                assert!(!root.path().join("output").exists());
            }
            let mut cancelled = filename("example#FileName");
            cancelled["traits"]["smithy.api#default"] = Value::Null;
            *model.pointer_mut(field).unwrap() = cancelled;
            let out = generate(&model, &config, root.path()).unwrap();
            for file in ["items_client.py", "items_sync_client.py"] {
                let path = Path::new("src/generated/example/catalog/client").join(file);
                let source = std::str::from_utf8(&out.artifacts[&path]).unwrap();
                assert!(source.contains("file_name: str,"));
                assert!(
                    source.contains(
                        r#"files={"data": (file_name, data, "application/octet-stream")}"#
                    )
                );
            }
        }
    }
}

#[test]
fn standalone_matches_the_registered_backend_including_warnings() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let model = serde_json::from_str(include_str!(
        "fixtures/http-fastapi-httpx-combined-api/model.json"
    ))
    .unwrap();
    let config = settings();
    let expected = smithplates_http_core::generate(BACKEND, &model, &config, root).unwrap();
    assert!(!expected.warnings.is_empty());
    assert_eq!(generate(&model, &config, root).unwrap(), expected);
    assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    let result = invoke(&model, &config, root, &["--output", "output"]);
    assert!(result.status.success(), "{result:?}");
    assert!(result.stdout.is_empty());
    let warnings: String = expected
        .warnings
        .iter()
        .map(|warning| format!("smithplates: warning: {warning}\n"))
        .collect();
    assert_eq!(result.stderr, warnings.as_bytes());
    let actual = files(&root.join("output"));
    assert!(actual.keys().eq(expected.artifacts.keys()));
    for (path, bytes) in expected.artifacts {
        assert!(actual[&path] == bytes, "changed output: {}", path.display());
    }
}

#[test]
fn http_telemetry_assets_are_provider_owned_and_preserve_signal_variants() {
    let asset = BACKEND.asset;
    for file in [
        "outputs.json",
        "_otel.py",
        "_otel_http.py",
        "_otel_websocket.py",
        "_otel_server.py",
    ] {
        assert!(
            asset(&format!("python/src/http/telemetry/{file}")).is_some(),
            "missing provider telemetry asset {file}"
        );
    }
    for file in [
        "_otel.py",
        "_otel_db.py",
        "_otel_db_metrics.py",
        "_otel_http.py",
        "_otel_websocket.py",
        "_otel_server.py",
        "outputs.json",
    ] {
        assert!(
            asset(&format!("python/src/telemetry/{file}")).is_none(),
            "legacy core telemetry asset {file}"
        );
    }
    let directory =
        smithplates_http_core::deck::Directory::Builtin("python/src/http/telemetry".into(), asset);
    let server = directory
        .load()
        .unwrap()
        .expand(
            &directory,
            "server",
            &["http".into(), "server".into()],
            true,
        )
        .unwrap();
    assert_eq!(
        server
            .iter()
            .map(|artifact| (artifact.id.as_str(), artifact.path.as_str()))
            .collect::<Vec<_>>(),
        [
            ("python.telemetry.core", "smithplates/codegen/_otel.py"),
            ("python.telemetry.http", "smithplates/codegen/_otel_http.py"),
            (
                "python.telemetry.websocket",
                "smithplates/codegen/_otel_websocket.py"
            ),
            (
                "python.telemetry.server",
                "smithplates/codegen/_otel_server.py"
            ),
        ]
    );
    let client = directory
        .load()
        .unwrap()
        .expand(&directory, "client", &["http".into()], true)
        .unwrap();
    assert_eq!(
        client
            .iter()
            .map(|artifact| artifact.id.as_str())
            .collect::<Vec<_>>(),
        [
            "python.telemetry.core",
            "python.telemetry.http",
            "python.telemetry.websocket"
        ]
    );

    let root = tempfile::tempdir().unwrap();
    let model = catalog();
    let generate = |global: Value, server: Value, client: Value| {
        let config = json!({"python":{"openTelemetry":global,"http":{
            "server":server,"client":client,
            "outputs":[{"sourceOutputDir":"src/generated","testOutputDir":"tests"}]
        }}});
        generate(&model, &config, root.path()).unwrap()
    };
    let dir = Path::new("src/generated/smithplates/codegen");
    let files = |out: &smithplates_http_core::Generation| {
        out.artifacts
            .keys()
            .filter_map(|path| path.strip_prefix(dir).ok())
            .map(|path| path.to_string_lossy().into_owned())
            .filter(|path| path.starts_with("_otel"))
            .collect::<BTreeSet<_>>()
    };
    let all = BTreeSet::from([
        "_otel.py".to_string(),
        "_otel_http.py".to_string(),
        "_otel_server.py".to_string(),
        "_otel_websocket.py".to_string(),
    ]);
    let client_only = BTreeSet::from([
        "_otel.py".to_string(),
        "_otel_http.py".to_string(),
        "_otel_websocket.py".to_string(),
    ]);
    for (global, server, client, expected) in [
        (
            json!({"enabled":false}),
            json!({}),
            json!({}),
            BTreeSet::new(),
        ),
        (json!({"enabled":true}), json!({}), json!({}), all.clone()),
        (
            json!({"enabled":true,"metrics":false}),
            json!({}),
            json!({}),
            all.clone(),
        ),
        (
            json!({"enabled":true,"traces":false}),
            json!({}),
            json!({}),
            all.clone(),
        ),
        (
            json!({"enabled":true,"traces":false,"metrics":false}),
            json!({}),
            json!({}),
            BTreeSet::new(),
        ),
        (
            json!({"enabled":true}),
            json!({"openTelemetry":{"enabled":false}}),
            json!({}),
            client_only.clone(),
        ),
        (
            json!({"enabled":true}),
            json!({}),
            json!({"openTelemetry":{"enabled":false}}),
            all.clone(),
        ),
        (
            json!({"enabled":false}),
            json!({}),
            json!({"openTelemetry":{"enabled":true}}),
            client_only.clone(),
        ),
    ] {
        let out = generate(global, server, client);
        assert_eq!(files(&out), expected);
        for file in expected {
            let path = Path::new("src/generated/smithplates/codegen").join(&file);
            assert_eq!(
                out.artifacts[&path],
                asset(&format!("python/src/http/telemetry/{file}")).unwrap()
            );
        }
    }
}

#[test]
fn shared_telemetry_accepts_identical_helpers_and_rejects_conflicts_before_publication() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let model = catalog();
    let mut config = settings();
    config["python"]["http"]["server"]["openTelemetry"] = json!({"enabled":true});
    let expected = generate(&model, &config, root).unwrap();
    let path = "smithplates/codegen/_otel.py";
    let output = Path::new("src/generated").join(path);
    let dir = root.join("extra");
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("outputs.json"),
        json!({"shared":[{
            "id":"extra.helper","artifactKind":"src","template":"helper.py",
            "outputPath":path,"binding":{"type":"once"}
        }]})
        .to_string(),
    )
    .unwrap();
    config["python"]["enableExternalTemplates"] = json!(true);
    config["python"]["http"]["client"]["additionalTemplatesDirectory"] = "extra".into();
    fs::write(dir.join("helper.py"), &expected.artifacts[&output]).unwrap();
    assert_eq!(generate(&model, &config, root).unwrap(), expected);
    fs::write(dir.join("helper.py"), b"# different content\n").unwrap();
    let result = invoke(&model, &config, root, &["--output", "output"]);
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(
        error.contains(path) && error.contains("different content"),
        "{error}"
    );
    assert!(!root.join("output").exists());
}

#[test]
fn inspection_and_invalid_selections_do_not_publish() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let model = catalog();
    let config = settings();
    let path = "src/generated/catalog/item.py";
    let result = invoke(&model, &config, root, &["--inspect", path]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stdout).unwrap(),
        smithplates_http_core::inspect(BACKEND, &model, &config, root, path).unwrap()
    );
    assert!(!root.join("src").exists());

    for (pointer, value, field) in [
        ("/python/http/client", json!({"mode":"blocking"}), "mode"),
        (
            "/python/http/client",
            json!({"httpLibrary":"httpx.sync"}),
            "httpLibrary 'httpx' and mode 'sync'",
        ),
        (
            "/python/http/client",
            json!({"httpLibrary":"httpx2.sync"}),
            "httpLibrary 'httpx2' and mode 'sync'",
        ),
        (
            "/python/http/client",
            json!({"httpLibrary":"fetch"}),
            "httpLibrary",
        ),
        (
            "/python/http/server",
            json!({"webFramework":"other"}),
            "webFramework",
        ),
        (
            "/python/http/server",
            json!({"validation":{"extra_fields":"reject"}}),
            "extra_fields",
        ),
        (
            "/python/http/outputs/0",
            json!({"sourceOutputDir":"src","targets":["other"]}),
            "targets",
        ),
    ] {
        let mut invalid = config.clone();
        *invalid.pointer_mut(pointer).unwrap() = value;
        let error = generate(&model, &invalid, root).unwrap_err();
        assert_eq!(error.stage, "settings");
        assert!(error.message.contains(field), "{error}");
        let result = invoke(&model, &invalid, root, &["--output", "output"]);
        assert!(!result.status.success());
        assert_eq!(result.stderr, format!("smithplates: {error}\n").as_bytes());
        assert!(!root.join("output").exists());
    }
    let mut languages = config.clone();
    languages["rust"] =
        json!({"http":{"client":{},"outputs":[{"sourceOutputDir":"rust","testOutputDir":"test"}]}});
    let mut sql = config.clone();
    sql["python"]["sql"] = json!({"outputs":[{"sourceOutputDir":"src","testOutputDir":"test"}]});
    for invalid in [languages, sql] {
        assert_eq!(
            generate(&model, &invalid, root).unwrap_err().stage,
            "settings"
        );
    }
    fs::write(root.join("output"), b"existing file").unwrap();
    let result = invoke(&model, &config, root, &["--output", "output"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("output"));
    assert_eq!(fs::read(root.join("output")).unwrap(), b"existing file");
}

#[test]
fn editable_pages_includes_and_verbatim_helpers_reload_and_protect_auth() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let pages = root.join("pages");
    for group in ["fastapi", "httpx", "py_models", "py_bindings"] {
        let dir = pages.join(group);
        fs::create_dir_all(&dir).unwrap();
        for entry in fs::read_dir(Path::new("templates").join(group)).unwrap() {
            let entry = entry.unwrap();
            fs::copy(entry.path(), dir.join(entry.file_name())).unwrap();
        }
    }
    let model = catalog();
    let mut secure = catalog();
    secure["shapes"]["catalog#Catalog"]["traits"]["smithy.api#httpBearerAuth"] = json!({});
    let mut config = settings();
    let expected = generate(&model, &config, root).unwrap();
    let protected = generate(&secure, &config, root).unwrap();
    config["python"]["templateSourcesDirectory"] = "pages".into();
    assert_eq!(
        generate(&model, &config, root).unwrap_err().stage,
        "settings"
    );
    config["python"]["enableExternalTemplates"] = true.into();
    let run = |input| generate(input, &config, root);
    for (file, marker, invalid, reason) in [
        (
            "py_models/structure.py",
            "# {{ class }} edited",
            "{% if false %}{{ typo }}{% endif %}",
            "typo",
        ),
        (
            "fastapi/operation.py",
            "# {{ op.verb }} edited",
            "{% if false %}{{ fw.get(true) }}{% endif %}",
            "expected Text",
        ),
        (
            "httpx/route_group_client.txt",
            "# {{ common.library }} edited",
            "{% if false %}{{ *true }}{% endif %}",
            "unsupported expression",
        ),
        (
            "py_bindings/operation_bindings.py",
            "# {{ runtime }} edited",
            "{% if false %}{{ missing }}{% endif %}",
            "missing",
        ),
        (
            "py_models/model_validation.py",
            "# verbatim edited",
            "{{ missing }}",
            "",
        ),
    ] {
        assert_eq!(run(&model).unwrap(), expected);
        assert_eq!(run(&secure).unwrap(), protected);
        let path = pages.join(file);
        let original = fs::read_to_string(&path).unwrap();
        fs::write(&path, format!("{marker}\n{original}")).unwrap();
        let edited = run(&model).unwrap();
        assert!(
            edited
                .artifacts
                .values()
                .any(|bytes| String::from_utf8_lossy(bytes).contains(" edited\n")),
            "{file}"
        );
        let error = run(&secure).unwrap_err();
        assert!(
            error.message.contains(file) && error.message.contains("unmodified bundled HTTP"),
            "{error}"
        );
        fs::write(&path, invalid).unwrap();
        if reason.is_empty() {
            assert!(
                run(&model)
                    .unwrap()
                    .artifacts
                    .values()
                    .any(|bytes| bytes == invalid.as_bytes())
            );
        } else {
            let error = run(&model).unwrap_err();
            assert!(
                error.message.contains(&format!("{file}:1:")) && error.message.contains(reason),
                "{error}"
            );
            let result = invoke(&model, &config, root, &["--output", "output"]);
            assert!(!result.status.success());
            assert!(!root.join("output").exists());
        }
        fs::remove_file(&path).unwrap();
        assert!(run(&model).unwrap_err().message.contains(file));
        fs::write(path, original).unwrap();
    }
    assert_eq!(run(&model).unwrap(), expected);
    assert_eq!(run(&secure).unwrap(), protected);
}
