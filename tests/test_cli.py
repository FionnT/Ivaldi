# ruff: file-ignore[unannotated-parameter]
import runpy

import pytest

import ivaldi


def test_main_prints_help_for_no_arguments(capsys):
    assert ivaldi.main([]) == 0
    assert "Usage: ivaldi" in capsys.readouterr().out


def test_main_rejects_unknown_commands_and_command_arguments():
    with pytest.raises(SystemExit, match="Unknown command"):
        ivaldi.main(["unknown"])
    with pytest.raises(SystemExit, match="does not accept arguments"):
        ivaldi.main(["build", "extra"])


def test_public_api_exports(monkeypatch):
    assert callable(ivaldi.main)
    assert callable(ivaldi.build)
    assert callable(ivaldi.install)
    assert callable(ivaldi.run)
    assert callable(ivaldi.application)
    assert ivaldi.version() == "0.9.1"


def test_module_entrypoint_exits_with_application_status(monkeypatch):
    monkeypatch.setattr(ivaldi, "application", lambda: 12)
    with pytest.raises(SystemExit) as raised:
        runpy.run_module("ivaldi.__main__", run_name="__main__")
    assert raised.value.code == 12


def test_main_supports_short_help(capsys):
    assert ivaldi.main(["-h"]) == 0
    assert "Usage: ivaldi" in capsys.readouterr().out


def test_main_rejects_extra_arguments_for_commands():
    with pytest.raises(SystemExit, match="does not accept arguments"):
        ivaldi.main(["install", "extra"])


def test_main_supports_long_help(capsys):
    assert ivaldi.main(["--help"]) == 0
    assert "Usage: ivaldi" in capsys.readouterr().out


def test_main_supports_version(capsys):
    assert ivaldi.main(["--version"]) == 0
    assert capsys.readouterr().out.strip() == ivaldi.version()


def test_main_build_reports_missing_configuration(temp_path, monkeypatch):
    monkeypatch.chdir(temp_path)
    with pytest.raises(RuntimeError, match=r"Could not find ivaldi\.toml"):
        ivaldi.main(["build"])
