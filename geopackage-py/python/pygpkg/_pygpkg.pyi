"""Type stubs for the native module.

`scripts/python_docs.py` copies the docstrings of the classes from the module.
"""

import datetime
from collections.abc import Iterable, Iterator, Mapping, Sequence
from os import PathLike
from typing import Any, Literal, Optional, Protocol, Union

from typing_extensions import TypeAlias

__version__: str

Value: TypeAlias = Union[None, bool, int, float, str, bytes, datetime.date, datetime.datetime]
"""A stored value. A `datetime` is aware when the stored text has an offset."""
Bounds: TypeAlias = tuple[float, float, float, float]
"""``(min_x, min_y, max_x, max_y)``."""
InputValue: TypeAlias = Any
"""What a write or a query parameter accepts: a `Value`, a NumPy scalar,
``pandas.NA`` or ``pandas.NaT``."""
Row: TypeAlias = tuple[int, Optional[bytes], list[Value]]
"""``(fid, wkb, values)``."""
ZmFlag: TypeAlias = Union[Literal["prohibited", "mandatory", "optional"], int]
"""Whether geometries have Z or M values, as a name or as the number that
``gpkg_geometry_columns`` stores: 0, 1 or 2."""

class GeoPackageError(Exception):
    """An error reported by the geopackage crate."""

class _ArrowStreamExportable(Protocol):
    def __arrow_c_stream__(self, requested_schema: Any = None) -> object: ...

class _ArrowArrayExportable(Protocol):
    def __arrow_c_array__(self, requested_schema: Any = None) -> tuple[object, object]: ...

ArrowData: TypeAlias = Union[_ArrowStreamExportable, _ArrowArrayExportable]
"""An object with the Arrow PyCapsule interface: ``__arrow_c_stream__`` or
``__arrow_c_array__``."""

class Srs:
    """A row of ``gpkg_spatial_ref_sys``."""

    srs_id: int
    """The identifier that layers in this file refer to."""
    name: str
    """The SRS name."""
    organization: str
    """The defining authority, such as ``"EPSG"``, or ``"NONE"``."""
    organization_coordsys_id: int
    """The authority's code for the SRS."""
    definition: str
    """The WKT1 definition, or ``"undefined"``."""
    definition_wkt2: Optional[str]
    """The WKT2 definition, when the file has the ``gpkg_crs_wkt_1_1``
    column.
    """
    description: Optional[str]
    """The description, or ``None``."""
    epoch: Optional[float]
    """The coordinate epoch of a dynamic SRS, in decimal years, or ``None``."""
    authid: Optional[str]
    """``"EPSG:4326"`` style, or ``None`` for an SRS no authority defines."""

class Finding:
    """One thing `GeoPackage.validate` found."""

    severity: Literal["error", "warning", "advisory"]
    """``"error"``, ``"warning"`` or ``"advisory"``."""
    code: str
    """The kind of finding, such as ``"SpatialIndexOutOfStep"``; stable
    enough to filter on.
    """
    message: str
    """What was found, as a sentence."""
    table_name: Optional[str]
    """The table it concerns, or ``None`` for the file as a whole."""
    repair: Optional[str]
    """The library operation that puts it right, if there is one."""

class Extension:
    """A row of ``gpkg_extensions``."""

    name: str
    """The extension name, such as ``"gpkg_rtree_index"``."""
    table_name: Optional[str]
    """The table it applies to, or ``None`` for the file as a whole."""
    column_name: Optional[str]
    """The column it applies to, or ``None``."""
    definition: str
    """The URL or text that defines the extension."""
    scope: str
    """``"read-write"`` or ``"write-only"``."""
    support: Literal["implemented", "known", "removed", "unrecognised"]
    """``"implemented"``, ``"known"``, ``"removed"`` or ``"unrecognised"``."""

class Field:
    """A value column: every column except the primary key and the geometry."""

    name: str
    """The column name."""
    declared_type: str
    """The declared type, as the table's DDL spells it, such as ``"TEXT"``
    or ``"DOUBLE"``.
    """
    column_type: Optional[str]
    """The GeoPackage type it parses to, upper case, or ``None`` for a type
    outside the spec's vocabulary.
    """
    not_null: bool
    """Whether the column is declared ``NOT NULL``."""
    default_value: Optional[str]
    """The SQL text of the column's ``DEFAULT``, or ``None``."""

class GeometryColumn:
    """A row of ``gpkg_geometry_columns``."""

    column_name: str
    """The geometry column's name."""
    geometry_type: str
    """Upper case, such as ``"MULTIPOLYGON"``."""
    srs_id: int
    """The ``srs_id`` of the geometries, for `GeoPackage.srs`."""
    z: str
    """Whether geometries have Z values: ``"prohibited"``, ``"mandatory"`` or
    ``"optional"``.
    """
    m: str
    """As :attr:`z`, for M values."""

class FeatureIterator(Iterator[Row]):
    """An iterator of ``(fid, wkb, values)`` tuples, from `Layer.features`."""

    columns: list[str]
    """The names of the values in each row, in order."""
    def __iter__(self) -> FeatureIterator: ...
    def __next__(self) -> Row: ...
    def next_chunk(self) -> list[Row]:
        """Returns up to the next chunk of rows as a list, or an empty list when
        the read is over. Cheaper than ``next`` per row for large reads.
        """
    def close(self) -> None:
        """Stops the read and releases its connection."""

class ArrowStream:
    """A layer's rows as an Arrow stream, from `Layer.read_arrow`.

    Implements the Arrow PyCapsule interface, so ``pyarrow.table``,
    ``geopandas.GeoDataFrame.from_arrow`` and ``polars.from_arrow`` accept it.
    A stream can be consumed once.
    """

    def __arrow_c_schema__(self) -> object: ...
    def __arrow_c_stream__(self, requested_schema: object = None) -> object: ...

class Layer:
    """A feature layer or attribute table of a `GeoPackage`.

    The schema is read once, when the object is made; a column added to the
    table afterwards is not seen until the layer is looked up again.
    """

    name: str
    """The table name."""
    kind: Literal["features", "attributes"]
    """``"features"`` or ``"attributes"``."""
    fields: list[Field]
    """The value columns, in table order. Rows read from and written to the
    layer have their values in this order.
    """
    field_names: list[str]
    """The names of :attr:`fields`."""
    primary_key: Optional[str]
    """The integer primary key column, or ``None`` for a table that uses
    SQLite's ``rowid``.
    """
    geometry_column: Optional[GeometryColumn]
    """The geometry column, or ``None`` for an attribute table."""
    def count(self) -> int:
        """Returns the number of rows."""
    def extent(self) -> Optional[Bounds]:
        """Returns the extent recorded in ``gpkg_contents``, as ``(min_x, min_y,
        max_x, max_y)``, or ``None``.
        """
    def recompute_extent(self) -> Optional[Bounds]:
        """Measures the extent from the geometries, records it, and returns it."""
    def spatial_index_status(self) -> Literal["current", "legacy", "stale", "absent"]:
        """Returns the state of the spatial index: ``"current"``, ``"legacy"``
        (pre-1.4 or mixed triggers), ``"stale"`` (the virtual table or a
        trigger is missing) or ``"absent"``.
        """
    def has_spatial_index(self) -> bool:
        """Returns ``True`` if bounding-box reads use an RTree."""
    def create_spatial_index(self) -> None:
        """Builds an RTree index and the GeoPackage 1.4 triggers on a layer that
        has none.
        """
    def repair_spatial_index(self) -> None:
        """Replaces a legacy or stale index with a current one."""
    def rebuild_spatial_index(self) -> None:
        """Repopulates the index from the table."""
    def repair_wkb_type_codes(self) -> int:
        """Rewrites each geometry whose WKB gives Z or M by a high-bit flag in a
        type code with ISO type codes. Returns how many it rewrote.
        """
    def repair_datetimes(self) -> int:
        """Rewrites ``DATETIME`` text that only the lenient parser reads in the
        GeoPackage form, when nothing is lost. Returns how many values it
        rewrote.
        """
    def drop_spatial_index(self) -> None:
        """Drops the index, its triggers and its extension row."""
    def audit_spatial_index(self) -> dict[str, Union[int, bool]]:
        """Compares the index with the table. Returns a dictionary with the keys
        ``indexable``, ``entries``, ``missing``, ``extra``, ``not_covering``
        and ``consistent``.
        """
    def extensions(self) -> list[Extension]:
        """Returns the ``gpkg_extensions`` rows that name this table."""
    def features(
        self,
        bbox: Optional[Bounds] = None,
        where: Optional[str] = None,
        params: Optional[Sequence[InputValue]] = None,
        columns: Optional[Sequence[str]] = None,
        *,
        geometry: bool = True,
        chunk_size: int = 1000,
    ) -> FeatureIterator:
        """Streams the layer's rows as ``(fid, wkb, values)`` tuples.

        `wkb` is ISO WKB bytes, or ``None`` for a row with no geometry, an
        attribute table, or ``geometry=False``. `values` follow
        :attr:`fields`, narrowed to `columns` when that is given; the
        iterator's ``columns`` attribute names them.

        `bbox` is ``(min_x, min_y, max_x, max_y)`` in the layer's SRS and uses
        the RTree when there is one. `where` is a raw SQL condition, trusted
        from the caller, with ``?1`` to ``?N`` bound from `params`. Both may be
        given together.

        The read runs on its own thread and connection, so it sees committed
        data only, and it overlaps with the caller's work on each chunk.
        """
    def read_arrow(
        self,
        bbox: Optional[Bounds] = None,
        where: Optional[str] = None,
        params: Optional[Sequence[InputValue]] = None,
        columns: Optional[Sequence[str]] = None,
        *,
        geometry: bool = True,
        batch_size: int = 65536,
        threads: int = 0,
    ) -> ArrowStream:
        """Reads the layer as a stream of Arrow record batches.

        The stream has the primary key, the geometry and the layer's fields,
        in table order. The geometry is WKB with the ``geoarrow.wkb``
        extension type and the CRS, which
        ``geopandas.GeoDataFrame.from_arrow`` reads. Pass the result to that,
        to ``pyarrow.table`` or to another consumer of the Arrow PyCapsule
        interface.

        `bbox`, `where`, `params`, `columns` and `geometry` select rows and
        columns as in :meth:`features`. Rows arrive in primary key order.

        `batch_size` is the most rows in one batch. `threads` is how many
        threads read at once: ``0`` chooses up to four, and a read with a
        filter uses one. The read has its own connection, so it sees committed
        data only. A read with one thread sees the file as it was when the read
        started. An error part way through is raised by the consumer.
        """
    def get(self, fid: int) -> Optional[Row]:
        """Returns the row with feature id `fid`, as a ``(fid, wkb, values)``
        tuple, or ``None``.
        """
    def insert(
        self,
        rows: Iterable[tuple[Optional[int], Optional[bytes], Sequence[InputValue]]],
        *,
        batch: Optional[int] = None,
    ) -> list[int]:
        """Inserts rows, each a ``(fid, wkb, values)`` tuple, and returns their
        feature ids.

        `fid` is ``None`` to let SQLite assign one. `wkb` is WKB or ``None``.
        Extended WKB, which Shapely and PostGIS write, is converted to ISO WKB;
        raises ``ValueError`` if its SRID is not the layer's. `values` follow
        :attr:`fields`, all of them, and can be NumPy scalars. Raises
        `GeoPackageError` if a field's declared type does not accept its value,
        such as text that is not a number in an ``INTEGER`` field.

        The insert is one transaction: after an error the layer is as it was.
        Give `batch` to commit every `batch` rows instead, and keep the batches
        before an error. Large inserts are slower with `batch`, because each
        one updates the spatial index.

        `rows` can be any iterable. It is read during the write, so an iterator
        must not call this layer or its `GeoPackage`.
        """
    def write_arrow(self, data: ArrowData) -> list[int]:
        """Appends the rows of `data`, in one transaction, and returns their
        feature ids.

        `data` is any object with the Arrow PyCapsule interface, as for
        :meth:`GeoPackage.write_arrow`. Its columns are matched to the layer's
        by name, and each must be one that the layer has. A ``geoarrow.wkb``
        column can have any name. A column that the data lacks is NULL. A
        column with the name of the primary key gives the feature ids.

        Raises ``ValueError`` if the data's CRS and the layer's have different
        EPSG codes.
        """
    def update_attributes(self, fid: int, values: Mapping[str, InputValue]) -> bool:
        """Sets the named columns of row `fid` from a ``{name: value}``
        dictionary. Returns ``False`` if there is no such row. Raises
        `GeoPackageError` for a value as :meth:`insert` does.
        """
    def update_geometry(self, fid: int, wkb: bytes) -> bool:
        """Replaces the geometry of row `fid`, keeping its values. `wkb` is as for
        :meth:`insert`. Returns ``False`` if there is no such row.
        """
    def delete(self, fids: Sequence[int]) -> int:
        """Deletes rows by feature id, in one transaction, and returns how many
        existed.
        """

class TileMatrix:
    """One zoom level of a coverage's tile matrix."""

    zoom_level: int
    """The zoom level."""
    matrix_width: int
    """The number of tile columns."""
    matrix_height: int
    """The number of tile rows."""
    tile_width: int
    """The width of a tile, in pixels."""
    tile_height: int
    """The height of a tile, in pixels."""
    pixel_x_size: float
    """The width of a pixel, in SRS units."""
    pixel_y_size: float
    """The height of a pixel, in SRS units."""

class Coverage:
    """A tiled gridded coverage (OGC 17-066r2): elevation or another measured
    grid.

    Values are samples after the tile's scale and offset; ``None`` stands for
    no value (``data_null``, NaN, or a tile the coverage does not store).
    """

    name: str
    """The table name."""
    datatype: Literal["integer", "float"]
    """``"integer"`` or ``"float"``."""
    scale: float
    """The factor applied to a stored sample, before :attr:`offset`."""
    offset: float
    """The value added to a scaled sample."""
    precision: Optional[float]
    """The smallest meaningful difference between values, or ``None``."""
    data_null: Optional[float]
    """The stored sample that means no value."""
    uom: Optional[str]
    """The unit of measure of the values."""
    field_name: Optional[str]
    """The name of the measured quantity, or ``None``."""
    quantity_definition: Optional[str]
    """The definition of the measured quantity, or ``None``."""
    grid_cell_encoding: Optional[str]
    """``"grid-value-is-center"``, ``"grid-value-is-area"`` or
    ``"grid-value-is-corner"``, or ``None`` for the default (centre).
    """
    srs_id: int
    """The ``srs_id`` of the tile matrix set."""
    extent: Bounds
    """The tile matrix set's extent, ``(min_x, min_y, max_x, max_y)``."""
    matrices: list[TileMatrix]
    """The zoom levels, each a `TileMatrix`."""
    zoom_levels: list[int]
    """The numbers of the zoom levels in :attr:`matrices`."""
    def tile_count(self, zoom: Optional[int] = None) -> int:
        """Returns the number of stored tiles, at one zoom level or in all."""
    def tile_bounds(self, zoom: int, column: int, row: int) -> Bounds:
        """Returns the bounds of one tile, ``(min_x, min_y, max_x, max_y)``."""
    def validate(self) -> None:
        """Checks the coverage's structure and every payload header against the
        extension. Raises `GeoPackageError` on the first problem.
        """
    def values_at(
        self,
        points: Sequence[tuple[float, float]],
        zoom: Optional[int] = None,
        interpolation: Literal["nearest", "bilinear"] = "nearest",
    ) -> list[Optional[float]]:
        """Returns the values at `points`, ``(x, y)`` pairs in the coverage's SRS,
        as a list in the same order.

        `zoom` defaults to the most detailed level. `interpolation` is
        ``"nearest"`` or ``"bilinear"``. Tiles are decoded once and kept for
        neighbouring positions, so sort points spatially for the best speed.
        """
    def tile(self, zoom: int, column: int, row: int) -> Optional[bytes]:
        """Returns the stored bytes of one tile, or ``None``."""
    def samples(
        self, zoom: int, column: int, row: int
    ) -> Optional[tuple[int, int, list[Optional[float]]]]:
        """Returns one tile's values, as ``(width, height, values)`` with `values`
        in row-major order from the top-left, or ``None`` if the tile is not
        stored.
        """
    def tile_statistics(self, zoom: Optional[int] = None) -> list[dict[str, Any]]:
        """Returns recorded and calculated statistics for every stored tile, at
        one zoom level or all of them.

        Each entry is a dictionary with ``zoom``, ``column``, ``row``, the
        recorded ``scale``, ``offset``, ``min``, ``max``, ``mean`` and
        ``std_dev`` from ``gpkg_2d_gridded_tile_ancillary`` (``None`` where not
        recorded), the ``calculated`` statistics as a dictionary (``min``,
        ``max``, ``mean``, ``std_dev``, ``count``) or ``None`` for a tile with
        no values, and ``error`` for a tile that cannot be decoded. Both sets
        are values, after the tile's and the coverage's scale and offset, as
        the extension and GDAL record them, so they can be compared directly.
        A recorded set that differs by more than about one quantisation step
        was written in other units, or is out of date.
        """
    def check_samples(self, zoom: Optional[int] = None) -> list[tuple[int, int, int, str]]:
        """Decodes every stored tile and checks Requirement 21 (no NaN or
        infinite samples), which a header read cannot. Returns ``(zoom,
        column, row, message)`` for each tile that fails or cannot be
        decoded; an empty list means every tile passed.
        """
    def put_tile(
        self, zoom: int, column: int, row: int, data: bytes, *, statistics: bool = True
    ) -> None:
        """Writes one tile's payload: a 16-bit greyscale PNG for an ``integer``
        coverage, or a 32-bit float TIFF, as the extension requires.

        With ``statistics=True`` the tile's ancillary row gets its min, max,
        mean and standard deviation, calculated from the samples.
        """

class GeoPackage:
    """An open GeoPackage file.

    ``GeoPackage(path)`` opens an existing file read-write;
    ``read_only=True`` opens it read-only, and ``lenient=True`` accepts the
    defects a repair tool has to be able to open (a legacy ``application_id``,
    a missing ``gpkg_geometry_columns``, an unsupported extension), recording
    them in :meth:`open_warnings`.

    ``DATETIME`` text is read in the common ISO 8601 forms as well as
    GeoPackage's own, and written in GeoPackage's own.

    :meth:`create` makes a new file.

    The object is a context manager that closes the file on exit.
    """

    path: str
    """The path the file was opened from."""
    read_only: bool
    """Whether the file was opened read-only."""
    is_open: bool
    """Whether the connection is still open."""
    version: str
    """The GeoPackage version the file declares, such as ``"1.4.0"``."""
    def __init__(
        self,
        path: Union[str, PathLike[str]],
        *,
        read_only: bool = False,
        lenient: bool = False,
    ) -> None: ...
    @staticmethod
    def create(path: Union[str, PathLike[str]]) -> GeoPackage:
        """Creates a new, empty GeoPackage. Fails if `path` exists."""
    def close(self) -> None:
        """Closes the connection. Later calls raise `GeoPackageError`."""
    def __enter__(self) -> GeoPackage: ...
    def __exit__(self, *args: object) -> bool: ...
    def open_warnings(self) -> list[str]:
        """Returns the defects that a lenient open accepted, one message for each."""
    def contents(self) -> list[dict[str, Any]]:
        """Returns the rows of ``gpkg_contents``, as dictionaries with the keys
        ``table_name``, ``data_type``, ``identifier``, ``srs_id`` and
        ``bounds`` (``(min_x, min_y, max_x, max_y)`` or ``None``).
        """
    def layer_names(self) -> list[str]:
        """Returns the names of the feature layers."""
    def attribute_table_names(self) -> list[str]:
        """Returns the names of the attribute tables: non-spatial tables
        registered in ``gpkg_contents``.
        """
    def layer(self, name: str) -> Layer:
        """Returns the feature layer `name`. Raises ``KeyError`` if the file has
        no such layer.
        """
    def attributes(self, name: str) -> Layer:
        """Returns the attribute table `name`, as a `Layer` with no geometry
        column. Raises ``KeyError`` if the file has no such table.
        """
    def layers(self) -> list[Layer]:
        """Returns every feature layer."""
    def create_layer(
        self,
        name: str,
        geometry_type: Optional[str] = None,
        srs_id: int = 0,
        columns: Sequence[Union[tuple[str, str], tuple[str, str, bool]]] = ...,
        *,
        z: Optional[ZmFlag] = None,
        m: Optional[ZmFlag] = None,
        spatial_index: bool = True,
        primary_key: Optional[str] = None,
        geometry_column: Optional[str] = None,
    ) -> Layer:
        """Creates a feature layer, or an attribute table when `geometry_type` is
        ``None``.

        `columns` are ``(name, type)`` or ``(name, type, not_null)`` tuples,
        where `type` is a GeoPackage column type such as ``"TEXT"``,
        ``"INTEGER"``, ``"DOUBLE"``, ``"DATETIME"`` or ``"TEXT(20)"``. The
        primary key and the geometry column are declared by their own
        arguments, not in `columns`. `z` and `m` take ``"prohibited"``,
        ``"mandatory"`` or ``"optional"``. The SRS must already be in the file;
        see :meth:`add_epsg_srs` and :meth:`add_srs`.
        """
    def write_arrow(
        self,
        name: str,
        data: ArrowData,
        *,
        geometry_type: str = "GEOMETRY",
        srs_id: Optional[int] = None,
        spatial_index: bool = True,
        primary_key: Optional[str] = None,
    ) -> Layer:
        """Creates a layer from Arrow data and writes its rows, in one
        transaction: after an error the file is as it was.

        `data` is any object with the Arrow PyCapsule interface, such as a
        ``pyarrow.Table``, ``GeoDataFrame.to_arrow()`` or a stream from
        :meth:`Layer.read_arrow`. A column with the ``geoarrow.wkb`` extension
        type is the geometry. Data without one makes an attribute table. A
        column with the name of the primary key gives the feature ids.

        The SRS comes from the geometry column's CRS where that has an EPSG
        code, and is added to the file. For any other CRS, add it with
        :meth:`add_srs` and give its `srs_id`. Data with no CRS gets ``srs_id``
        0, undefined.

        `geometry_type` is the layer's declared type, such as ``"POLYGON"``.
        The default, ``"GEOMETRY"``, accepts all types. The layer's Z and M
        flags follow the data.

        `data` is read during the write, so a stream that runs Python code must
        not call this `GeoPackage`.

        To copy from a layer of the same file, give :meth:`Layer.read_arrow`
        ``threads=1``. The write locks out the connections that a read with more
        threads opens later, which is an error.
        """
    def add_epsg_srs(self, code: int) -> bool:
        """Adds the EPSG registry's definition of `code`. Returns ``False`` if
        the file already has a row with that `srs_id`.
        """
    def add_srs(
        self,
        srs_id: int,
        name: str,
        organization: str,
        organization_coordsys_id: int,
        definition: str,
        *,
        description: Optional[str] = None,
        definition_wkt2: Optional[str] = None,
    ) -> bool:
        """Adds an SRS row. Returns ``False`` if the file already has a row with
        that `srs_id`, which is then left as it was.
        """
    def srs(self, srs_id: int) -> Optional[Srs]:
        """Returns the SRS row `srs_id`, or ``None``."""
    def srs_list(self) -> list[Srs]:
        """Returns every SRS row."""
    def validate(self) -> list[Finding]:
        """Checks the file and returns the findings, most severe first. The file
        is unchanged.

        The OGC test suite is the authority on conformance.
        """
    def extensions(self) -> list[Extension]:
        """Returns the rows of ``gpkg_extensions``, each classified by this
        library's support for it.
        """
    def coverage_names(self) -> list[str]:
        """Returns the names of the tiled gridded coverages."""
    def coverage(self, name: str) -> Coverage:
        """Returns the tiled gridded coverage `name`. Raises ``KeyError`` if the
        file has no such coverage.
        """
    def create_coverage(
        self,
        name: str,
        srs_id: int,
        extent: Bounds,
        matrices: Sequence[tuple[int, int, int, int, int]],
        *,
        datatype: Literal["integer", "float"] = "integer",
        scale: float = 1.0,
        offset: float = 0.0,
        data_null: Optional[float] = None,
        uom: Optional[str] = None,
        grid_cell_encoding: Optional[str] = None,
    ) -> Coverage:
        """Creates a tiled gridded coverage.

        `extent` is ``(min_x, min_y, max_x, max_y)`` in `srs_id`; `matrices`
        are ``(zoom_level, matrix_width, matrix_height, tile_width,
        tile_height)`` tuples, whose pixel sizes follow from the extent.
        `datatype` is ``"integer"`` or ``"float"``.
        """
    def integrity_check(self) -> list[str]:
        """Runs `PRAGMA integrity_check` and returns its messages; ``["ok"]``
        for a sound file.
        """
