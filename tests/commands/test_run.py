from types import SimpleNamespace

import pytest

from ivaldi.commands.run import entrypoint_command, resolve_entrypoint, run
from ivaldi.types.enums import IVALDI, Mode


def test_entrypoint_command_uses_executable_entrypoint_without_colon():
    assert entrypoint_command("my-command", None, ["arg"]) == ["my-command", "arg"]


def test_run_uses_installed_python_and_forwards_all_arguments(temp_path, monkeypatch):
    uv = temp_path / "bin/uv"
    python = temp_path / "bin/cpython/bin/python"
    cache = temp_path / "cache"
    app = temp_path / "app"
    settings = SimpleNamespace(
        app=SimpleNamespace(entrypoint="someproject:main"),
        bin=SimpleNamespace(uv=uv, python=python),
        dirs=SimpleNamespace(uv=cache, app=app),
    )
    captured = {}

    monkeypatch.setattr("ivaldi.commands.run.load_settings", lambda **kwargs: settings)
    monkeypatch.setattr("ivaldi.commands.run.load_runtime_directories", lambda value: value)

    def execute(command, **kwargs):
        captured["command"] = command
        captured["kwargs"] = kwargs
        return SimpleNamespace(returncode=23)

    monkeypatch.setattr("ivaldi.commands.run.subprocess.run", execute)

    result = run(temp_path, ["--verbose", "--output", "some file.txt"])

    assert result == 23
    assert captured["kwargs"]["cwd"] == app
    assert captured["command"] == [
        str(uv.resolve()),
        "run",
        "--no-project",
        "--python",
        str(python.resolve()),
        "--no-python-downloads",
        "--no-config",
        "--cache-dir",
        str(cache.resolve()),
        "--",
        str(python.resolve()),
        "-c",
        IVALDI.ENTRYPOINT_RUNNER,
        "someproject",
        "main",
        "--verbose",
        "--output",
        "some file.txt",
    ]


def test_run_dispatches_executor_mode_in_process(temp_path, monkeypatch):
    settings = SimpleNamespace(mode=Mode.EXECUTOR)
    captured = {}

    monkeypatch.setattr("ivaldi.commands.run.load_settings", lambda **kwargs: settings)
    monkeypatch.setattr("ivaldi.commands.run.load_runtime_directories", lambda value: value)
    monkeypatch.setattr(
        "ivaldi.commands.run.run_executor",
        lambda value, args: captured.update(settings=value, args=args) or 31,
    )
    monkeypatch.setattr(
        "ivaldi.commands.run.subprocess.run",
        lambda *args, **kwargs: (_ for _ in ()).throw(AssertionError("spawned a subprocess")),
    )

    assert run(temp_path, ["--flag", "value"]) == 31
    assert captured["args"] == ["--flag", "value"]


def test_resolve_entrypoint_supports_module_and_callable(monkeypatch):
    module = SimpleNamespace(nested=SimpleNamespace(main=lambda: 5))
    monkeypatch.setattr("ivaldi.commands.run.importlib.import_module", lambda name: module)

    target, argv0 = resolve_entrypoint("pkg:nested.main")

    assert target() == 5
    assert argv0 == "pkg"


def test_resolve_entrypoint_reports_missing_console_script(monkeypatch):
    monkeypatch.setattr("ivaldi.commands.run.importlib.metadata.entry_points", lambda **kwargs: [])

    with pytest.raises(SystemExit, match="Could not resolve console script"):
        resolve_entrypoint("missing-command")
