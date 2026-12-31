"""Compare unformatted output and exercise freshly generated Python modules."""

import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

TESTS = Path(__file__).resolve().parent
ROOT = TESTS.parent
FIXTURES = TESTS / "fixtures"
BINARY = ROOT / "target/debug/smithplates-http-python"
CONFIG = ROOT / "pyproject.toml"


def generate(model: Path, settings: Path, output: Path) -> subprocess.CompletedProcess:
    return subprocess.run(
        [BINARY, "--settings", settings, "--output", output],
        input=model.read_bytes(),
        cwd=ROOT,
        env=dict(os.environ, SMITHY_ROOT_DIR=str(ROOT)),
        capture_output=True,
    )


def python(src: Path, *args: str | Path, extra: tuple[Path, ...] = ()) -> None:
    # Isolate identically named packages in different cases, including child imports.
    search = os.pathsep.join(map(str, (src, *extra)))
    env = dict(os.environ, PYTHONPATH=search, PYTHONOPTIMIZE="0", PYTHONDONTWRITEBYTECODE="1")
    env.pop("MYPYPATH", None)
    subprocess.run([sys.executable, *args], check=True, cwd=src, env=env)


def hashes(root: Path) -> dict[str, str]:
    return {
        p.relative_to(root).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest()
        for p in root.rglob("*") if p.is_file()
    }


def behavior(case: Path, src: Path, *extra: Path) -> None:
    tests = sorted(case.glob("test_*.py"))
    if tests:
        print(case.name, "(split)" if extra else "", flush=True)
        python(src, "-m", "pytest", "-q", "-c", CONFIG, "-p", "no:cacheprovider", *tests, extra=extra)


def fixtures(root: Path) -> None:
    cases = sorted(FIXTURES.glob("http-*"))
    assert len(cases) == 25
    for case in cases:
        output = root / case.name
        expected = json.loads((case / "expected.json").read_text())
        result = generate(case / "model.json", case / "settings.json", output)
        assert result.returncode == expected["exit"], (case, result.stderr)
        assert result.stdout.decode() == expected["stdout"], (case, result.stdout)
        assert result.stderr.decode() == expected["stderr"], (case, result.stderr)
        files = hashes(output)
        reference = expected["files"]
        assert files.keys() == reference.keys(), (case, files.keys() ^ reference.keys())
        for path, digest in reference.items():
            assert files[path] == digest, (case, path, files[path], digest)
        behavior(case, output / "src")


def split(root: Path) -> None:
    case = FIXTURES / "http-nested-properties-api"
    config = json.loads((case / "settings.json").read_text())
    roles = ("server", "client", "models", "runtime")
    http = config["python"]["http"]
    http["namespacePackages"] = True
    http["outputs"] = [
        {"targets": [role], "sourceOutputDir": f"{role}/generated"} for role in roles
    ]
    settings = root / "split.json"
    settings.write_text(json.dumps(config))
    output = root / "split"
    result = generate(case / "model.json", settings, output)
    assert not result.returncode, result.stderr
    roots = [output / role for role in roles]
    joined = {}
    for src in roots:
        files = hashes(src)
        assert files and joined.keys().isdisjoint(files.keys()), src
        joined.update(files)
    combined = hashes(root / case.name / "src")
    del combined["generated/example/__init__.py"]
    assert joined == combined
    behavior(case, *roots)


def requests(root: Path, library: str) -> None:
    settings = root / "requests.json"
    settings.write_text(json.dumps({"python": {"http": {
        "server": {}, "client": {"httpLibrary": library, "mode": "both"},
        "outputs": [{"sourceOutputDir": "src/generated", "testOutputDir": "tests"}],
    }}}))
    output = root / f"{library}-requests"
    result = generate(TESTS / "requests.json", settings, output)
    assert not result.returncode, result.stderr
    src = output / "src"
    python(src, TESTS / "check_requests.py", library)
    python(src, "-m", "mypy", "--explicit-package-bases", "--config-file", CONFIG,
           "--cache-dir", root / "mypy", "generated/example/catalog/client",
           "generated/example/update_input.py", "generated/example/reset_input.py")


def clients(root: Path) -> None:
    case = FIXTURES / "http-httpx2-client-api"
    config = json.loads((case / "settings.json").read_text())
    settings = root / "settings.json"
    for library in ("httpx", "httpx2"):
        requests(root, library)
        for mode in ("async", "sync", "both"):
            config["python"]["http"]["client"] = {"httpLibrary": library, "mode": mode}
            for telemetry in (False, True):
                config["python"]["openTelemetry"] = {"enabled": telemetry}
                output = root / f"{library}-{mode}-{telemetry}"
                settings.write_text(json.dumps(config))
                result = generate(case / "model.json", settings, output)
                assert not result.returncode, result.stderr
                src = output / "src"
                assert (src / "generated/smithplates/codegen/_otel.py").exists() == telemetry
                python(src, TESTS / "check_client.py", library, mode)
                python(src, "-m", "mypy", "--explicit-package-bases", "--config-file", CONFIG,
                       "--cache-dir", root / "mypy", "generated")

    settings.write_text(json.dumps({"python": {"http": {
        "client": {}, "outputs": [{"sourceOutputDir": "src/generated", "testOutputDir": "tests"}]
    }}}))
    output = root / "validation"
    result = generate(TESTS / "catalog.json", settings, output)
    assert not result.returncode, result.stderr
    src = output / "src"
    shutil.copy(TESTS / "check_validation.py", src)
    python(src, "-m", "mypy", "--explicit-package-bases", "--config-file", CONFIG,
           "--cache-dir", root / "mypy", "generated", "check_validation.py")
    python(src, "check_validation.py")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as scratch:
        fixtures(Path(scratch))
        split(Path(scratch))
        clients(Path(scratch))
