"""Runs the Python examples of the book's guide, in order, in one namespace."""

import pathlib
import re

import pygpkg as g
import pytest

pytest.importorskip("geopandas")
pytest.importorskip("pyarrow")
shapely = pytest.importorskip("shapely")
if not hasattr(g, "ArrowStream"):
    pytest.skip("built without the arrow feature", allow_module_level=True)

GUIDE = pathlib.Path(__file__).parents[2] / "docs/book/src/how-to/python.md"


def test_the_guides_examples_run(tmp_path, monkeypatch, capsys):
    monkeypatch.chdir(tmp_path)
    with g.GeoPackage.create("roads.gpkg") as gpkg:
        gpkg.add_epsg_srs(4326)
        columns = [("name", "TEXT"), ("lanes", "INTEGER")]
        roads = gpkg.create_layer("roads", "LINESTRING", 4326, columns)
        line = shapely.LineString([(-6.3, 53.3), (-6.2, 53.4)]).wkb
        far = shapely.LineString([(10, 10), (11, 10)]).wkb
        roads.insert([(None, line, ["a", 2]), (None, line, ["b", 1])])
        roads.insert([(None, far, ["c", 2])])
        gpkg.create_layer("surveys", columns=[("year", "INTEGER")]).insert(
            [(None, None, [2026])]
        )

    names = {}
    text = GUIDE.read_text(encoding="utf-8")
    for match in re.finditer(r"^```python\n(.*?)^```$", text, re.DOTALL | re.MULTILINE):
        # The blank lines give a traceback the guide's line numbers.
        padding = "\n" * text[: match.start(1)].count("\n")
        exec(compile(padding + match[1], str(GUIDE), "exec"), names)

    assert list(names["roads"]["name"]) == ["a", "b", "c"]
    assert names["roads"].crs.to_epsg() == 4326
    assert names["surveys"].to_pydict()["year"] == [2026]
    assert list(names["wide"]["name"]) == ["a"]
    assert "2 b" in capsys.readouterr().out
    with g.GeoPackage("wide.gpkg", read_only=True) as gpkg:
        assert gpkg.layer("roads").count() == 2
    with g.GeoPackage("stops.gpkg", read_only=True) as gpkg:
        rows = list(gpkg.layer("stops").features())
        assert [values for _, _, values in rows] == [["O'Connell Street", 14]]
