"""Which ``geopackage_rs`` the plugin loads.

Each case runs in a subprocess, since a process imports the module once. The
modules are stand-ins: only where they come from matters.
"""

import pathlib
import shutil
import subprocess
import sys

import pytest

NATIVE = pathlib.Path(__file__).parent.parent / "gpkg_toolkit" / "native.py"
REPORT = """
import sys
sys.path[:0] = sys.argv[1:]
import native
print(getattr(native.gpkg, "ORIGIN", None))
print(native.LOAD_ERROR)
"""


def write_module(directory, origin):
    package = directory / "geopackage_rs"
    package.mkdir(parents=True)
    (package / "__init__.py").write_text(f"ORIGIN = {origin!r}\n")


def platform_tag(plugin):
    code = "import sys; sys.path.insert(0, sys.argv[1]); import native; print(native._platform_tag())"
    return run(code, plugin)[0]


def run(code, *paths):
    # `-S` leaves out site-packages, and with it an installed geopackage_rs.
    result = subprocess.run(
        [sys.executable, "-S", "-c", code, *map(str, paths)],
        capture_output=True,
        text=True,
        check=True,
    )
    return result.stdout.splitlines()


@pytest.fixture
def plugin(tmp_path):
    directory = tmp_path / "plugin"
    directory.mkdir()
    shutil.copy(NATIVE, directory)
    return directory


@pytest.fixture
def installed(tmp_path):
    directory = tmp_path / "installed"
    write_module(directory, "installed")
    return directory


def test_the_plugins_copy_takes_precedence_over_an_installed_one(plugin, installed):
    write_module(plugin / "ext-libs" / platform_tag(plugin), "plugin")
    assert run(REPORT, installed, plugin) == ["plugin", "None"]


def test_an_installed_module_serves_a_plugin_without_a_copy(plugin, installed):
    assert run(REPORT, installed, plugin) == ["installed", "None"]


def test_the_error_names_the_platform_when_there_is_no_module(plugin):
    module, error = run(REPORT, plugin)
    assert module == "None"
    assert platform_tag(plugin) in error
