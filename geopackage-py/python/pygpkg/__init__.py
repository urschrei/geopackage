"""Read, write, validate and repair OGC GeoPackage files.

A thin layer over the Rust ``geopackage`` crate. Start from
:class:`GeoPackage`::

    from pygpkg import GeoPackage

    with GeoPackage("roads.gpkg", read_only=True) as gpkg:
        layer = gpkg.layer("roads")
        for fid, wkb, values in layer.features(bbox=(0, 0, 10, 10)):
            ...
"""

from ._pygpkg import (
    Coverage,
    Extension,
    FeatureIterator,
    Field,
    Finding,
    GeometryColumn,
    GeoPackage,
    GeoPackageError,
    Layer,
    Srs,
    TileMatrix,
    __version__,
)

__all__ = [
    "Coverage",
    "Extension",
    "FeatureIterator",
    "Field",
    "Finding",
    "GeoPackage",
    "GeoPackageError",
    "GeometryColumn",
    "Layer",
    "Srs",
    "TileMatrix",
    "__version__",
]

# The QGIS plugin's build of the native module has no Arrow support.
try:
    from ._pygpkg import ArrowStream  # noqa: F401
except ImportError:
    pass
else:
    __all__ += ["ArrowStream"]
