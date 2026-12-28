# ruff: file-ignore[unannotated-parameter]
import gzip
import hashlib
import io
import json
import platform
import struct
import tarfile

import pytest

_ivaldi = pytest.importorskip("ivaldi._ivaldi")

PAYLOAD_MAGIC = b"IVALDI-PAYLOAD01"


def write_config(path, mode="executor"):
    system = platform.system().lower()
    path.write_text(
        "[app]\n"
        f"mode = '{mode}'\n"
        "entrypoint = 'pkg:main'\n"
        "[python]\nversion = '3.14.5'\n"
        "[uv]\nversion = '0.12.3'\n"
        f"[{system}]\nlocation = 'com.example.rust-core'\nalias = 'rust-core'\n",
        encoding="utf-8",
    )


def test_native_api_load_config_and_platform_paths(temp_path):
    config = temp_path / "ivaldi.toml"
    write_config(config)

    loaded = _ivaldi.load_config_dict(str(config))
    assert loaded["mode"] == "executor"
    assert loaded["security"] == "default"
    assert loaded["entrypoint"] == "pkg:main"
    assert loaded["python_version"] == "3.14.5"
    assert loaded["uv_version"] == "0.12.3"
    assert loaded["platform_location"] == "com.example.rust-core"

    paths = _ivaldi.platform_paths(str(config))
    assert paths["app"].endswith("com.example.rust-core")
    assert paths["bin"].endswith("bin")
    assert paths["venv"].endswith("venv")


def test_native_api_resolves_project_version(temp_path):
    project = temp_path / "project"
    dist = temp_path / "dist"
    project.mkdir()
    dist.mkdir()
    (project / "pyproject.toml").write_text('[project]\nversion = "4.2.0"\n', encoding="utf-8")
    assert _ivaldi.project_version(str(project), str(dist), "0.0.1") == ("4.2.0", False)
    assert _ivaldi.project_version(str(temp_path / "missing"), str(dist), "0.0.1") == ("0.0.1", True)


def test_native_api_validates_location():
    assert _ivaldi.validate_location("com.example.app") is None
    with pytest.raises(ValueError, match="relative application subdirectory"):
        _ivaldi.validate_location("../escape")


def test_native_api_settings_and_toml_helpers(temp_path):
    config = temp_path / "ivaldi.toml"
    write_config(config, mode="proxy")
    parsed = _ivaldi.parse_settings_json_rs(str(config), platform.system().lower())
    assert '"app":{"mode":"proxy"' in parsed
    settings = json.loads(parsed)
    assert isinstance(settings["platform"]["targets"], list)
    assert settings["platform"]["targets"]
    assert _ivaldi.format_toml_key("company name") == '"company name"'
    assert _ivaldi.format_toml_value('["one", "two"]') == '["one", "two"]'
    destination = temp_path / "generated.toml"
    _ivaldi.write_ivaldi_config_json_rs('{"app":{"entrypoint":"pkg:main"}}', str(destination), "https://example.test/schema.json")
    assert 'entrypoint = "pkg:main"' in destination.read_text(encoding="utf-8")


def test_native_api_collect_files(temp_path):
    project = temp_path / "project"
    (project / "pkg").mkdir(parents=True)
    (project / "pkg/__init__.py").touch()
    (project / "pkg/cache.py").touch()
    files = _ivaldi.collect_files(str(project), ["pkg/**/*"], ["pkg/cache.py"])
    assert "pkg/__init__.py" in files
    assert "pkg/cache.py" not in files


def test_native_api_assemble_launcher_writes_payload(temp_path):
    host = temp_path / "host"
    host.write_bytes(b"HOST")
    dist = temp_path / "dist"
    dist.mkdir()
    (dist / "ivaldi.toml").write_text("[app]\nentrypoint='pkg:main'\n", encoding="utf-8")
    output = temp_path / "output" / "launcher"

    _ivaldi.assemble_launcher(str(host), str(dist), str(output), '{"product_name": "Demo"}')

    raw = output.read_bytes()
    assert raw.startswith(b"HOST")
    payload_len = struct.unpack("<Q", raw[-88:-80])[0]
    digest = raw[-80:-48]
    assert raw[-48:-16] == b"\0" * 32
    assert raw[-16:] == PAYLOAD_MAGIC
    payload = raw[4 : 4 + payload_len]
    assert hashlib.sha256(payload).digest() == digest
    with tarfile.open(fileobj=io.BytesIO(gzip.decompress(payload)), mode="r:") as archive:
        names = archive.getnames()
        assert "dist/ivaldi.toml" in names
        assert "dist/.ivaldi-metadata.json" in names


def test_schema_uses_native_launcher_section():
    from pathlib import Path

    schema = json.loads((Path(__file__).resolve().parents[1] / "ivaldi.schema.json").read_text(encoding="utf-8"))
    assert "launcher" in schema["properties"]
    assert "build_args" not in schema["$defs"]["launcher"]["properties"]
    assert "mode" in schema["$defs"]["app"]["properties"]
    assert "mode" not in schema["properties"]
    security = schema["$defs"]["app"]["properties"]["security"]
    assert security["enum"] == ["default", "install", "runtime"]
    assert security["default"] == "default"
    targets = schema["$defs"]["platform"]["properties"]["targets"]
    assert targets["type"] == "array"
    items = targets["items"]
    assert items["type"] == "string"
    assert {
        "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-gnu",
        "x86_64-unknown-linux-musl",
        "aarch64-unknown-linux-musl",
        "armv7-unknown-linux-gnueabihf",
        "powerpc64le-unknown-linux-gnu",
        "s390x-unknown-linux-gnu",
        "riscv64gc-unknown-linux-gnu",
        "x86_64-apple-darwin",
        "aarch64-apple-darwin",
        "x86_64-pc-windows-msvc",
        "aarch64-pc-windows-msvc",
        "i686-pc-windows-msvc",
    } <= set(items["enum"])
