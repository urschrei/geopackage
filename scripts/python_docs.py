#!/usr/bin/env python3
"""Write the Python package's type stub docstrings and the book's Python reference.

    scripts/python_docs.py [--check]

The docstrings are in the Rust source, and the types are in the stub,
`geopackage-py/python/pygpkg/_pygpkg.pyi`. The script imports `pygpkg`, copies
each docstring into the stub, where editors read it, and writes both to
`docs/book/src/python-reference.md`. Build and install the package first, with
its default features, in the environment that runs the script.

`--check` writes nothing, and fails if either file is out of date.
"""

import argparse
import ast
import difflib
import inspect
import pathlib
import re
import sys

import pygpkg

ROOT = pathlib.Path(__file__).resolve().parent.parent
STUB = ROOT / "geopackage-py/python/pygpkg/_pygpkg.pyi"
PAGE = ROOT / "docs/book/src/python-reference.md"

# The order of the classes in the reference.
CLASSES = [
    "GeoPackage",
    "Layer",
    "FeatureIterator",
    "ArrowStream",
    "Coverage",
    "TileMatrix",
    "Field",
    "GeometryColumn",
    "Srs",
    "Finding",
    "Extension",
    "GeoPackageError",
]

INTRODUCTION = """\
# Python reference

The classes of the Python package, `pygpkg`. For its use, see
[How to read and write a GeoPackage from Python](how-to/python.md).

This page is generated from the package's docstrings and type stubs by
`scripts/python_docs.py`.

A method raises `GeoPackageError` for an error from the library or from SQLite.
It raises `KeyError` for a layer, table or coverage that the file does not have,
and for an unknown name in `columns`, and `TypeError` or `ValueError` for an
argument that it does not accept.
"""


def is_docstring(node):
    return (
        isinstance(node, ast.Expr)
        and isinstance(node.value, ast.Constant)
        and isinstance(node.value.value, str)
    )


def segment(source, node):
    """The source text of `node`."""
    text = ast.get_source_segment(source, node)
    assert text is not None
    return text


def docstring(cls, name=None):
    """The docstring of a class of the module, or of one of its members."""
    owner = getattr(pygpkg, cls)
    doc = (owner if name is None else inspect.getattr_static(owner, name)).__doc__
    if name and isinstance(inspect.getattr_static(owner, name), staticmethod):
        doc = getattr(owner, name).__doc__
    return inspect.cleandoc(doc or "")


def quoted(doc, indent):
    """`doc` as a docstring's source lines."""
    lines = f'"""{doc}'.split("\n")
    if len(lines) == 1:
        lines[0] += '"""'
    else:
        lines.append('"""')
    return [f"{indent}{line}".rstrip() for line in lines]


def documented_stub(source):
    """The stub with each class's and member's docstring from the module."""
    lines = source.split("\n")
    # Each edit replaces the lines from `start` up to `end`. They are made from
    # the last to the first, so that the line numbers stay correct.
    edits = []
    for cls in ast.parse(source).body:
        if not isinstance(cls, ast.ClassDef) or cls.name.startswith("_"):
            continue
        members = [node for node in cls.body if not is_docstring(node)]
        for node in cls.body:
            if is_docstring(node):
                end = node.end_lineno
                end += node is cls.body[0] and lines[end] == "" and bool(members)
                edits.append((node.lineno - 1, end, []))
        header = max([cls.lineno, *(base.end_lineno for base in cls.bases)])
        if lines[header - 1].endswith(": ..."):
            lines[header - 1] = lines[header - 1].removesuffix(" ...")
            members = []
        doc = quoted(docstring(cls.name), "    ")
        edits.append((header, header, [*doc, ""] if members else doc))
        for node in members:
            if isinstance(node, ast.AnnAssign):
                doc = quoted(docstring(cls.name, node.target.id), "    ")
                edits.append((node.end_lineno, node.end_lineno, doc))
            elif isinstance(node, ast.FunctionDef) and not node.name.startswith("__"):
                body = node.body[0]
                last = body.lineno - 1
                signature = lines[last].removesuffix(" ...")
                doc = quoted(docstring(cls.name, node.name), "        ")
                if is_docstring(body):
                    edits.append((last, body.end_lineno, doc))
                else:
                    edits.append((last, last + 1, [signature, *doc]))
    for start, end, new in sorted(edits, key=lambda edit: edit[:2], reverse=True):
        lines[start:end] = new
    return "\n".join(lines)


def anchor(cls, name=None):
    """The id that mdBook gives a heading of the reference."""
    return "#" + (cls if name is None else f"{cls}{name}").lower()


def markdown(doc, cls):
    """A docstring's reStructuredText as Markdown, for the section on `cls`."""

    def link(match):
        role, code, name = match.groups()
        if code is not None:
            return f"`{code}`"
        owner, _, member = name.rpartition(".")
        if owner in CLASSES or (role and not owner):
            owner = owner or cls
            assert hasattr(getattr(pygpkg, owner), member), f"{cls}: no {name}"
            attribute = inspect.isgetsetdescriptor(
                inspect.getattr_static(getattr(pygpkg, owner), member)
            )
            return f"[`{name}`]({anchor(owner, None if attribute else member)})"
        if name in CLASSES and name != cls:
            return f"[`{name}`]({anchor(name)})"
        return f"`{name}`"

    return re.sub(r"(:\w+:)?(?:``(.+?)``|`([^`]+)`)", link, doc, flags=re.DOTALL)


def cell(text):
    return " ".join(text.split()).replace("|", "\\|")


def signature(source, node, name):
    """A method's stub signature as a caller writes it."""
    text = segment(source, node)
    text = text[: text.index(segment(source, node.body[0]))]
    text = inspect.cleandoc("    " + text).rstrip().removesuffix(":")
    if ",\n)" not in text:
        text = re.sub(r"\s*\n\s*", "", text)
    text = re.sub(r"\(\s*self(, ?|,(?=\n))?", "(", text, count=1)
    return re.sub(r"^def \w+", name, text)


def reference(source):
    """The book's reference page, from the documented stub."""
    tree = ast.parse(source)
    classes = {n.name: n for n in tree.body if isinstance(n, ast.ClassDef)}
    exported = {n for n in pygpkg.__all__ if n != "__version__"}
    assert exported == set(CLASSES), exported ^ set(CLASSES)
    page = [INTRODUCTION]
    for cls in CLASSES:
        body = classes[cls].body
        methods = [n for n in body if isinstance(n, ast.FunctionDef)]
        page.append(f"## {cls}\n")
        for node in methods:
            if node.name == "__init__":
                text = signature(source, node, cls).removesuffix(" -> None")
                page.append(f"```python\n{text}\n```\n")
        page.append(markdown(docstring(cls), cls) + "\n")
        attributes = [n for n in body if isinstance(n, ast.AnnAssign)]
        if attributes:
            page.append("| Attribute | Type | Description |\n|---|---|---|")
            for node in attributes:
                name = node.target.id
                kind = cell(segment(source, node.annotation))
                text = cell(markdown(docstring(cls, name), cls))
                page.append(f"| `{name}` | `{kind}` | {text} |")
            page.append("")
        for node in methods:
            if node.name.startswith("__"):
                continue
            static = any(isinstance(d, ast.Name) for d in node.decorator_list)
            name = f"{cls}.{node.name}" if static else node.name
            page.append(f"### {cls}.{node.name}\n")
            page.append(f"```python\n{signature(source, node, name)}\n```\n")
            page.append(markdown(docstring(cls, node.name), cls) + "\n")
    page.append("## Types\n")
    page.append("The names that the signatures use for other types.\n")
    page.append("| Name | Type | Description |\n|---|---|---|")
    for node, after in zip(tree.body, tree.body[1:]):
        if isinstance(node, ast.AnnAssign) and node.value is not None:
            assert is_docstring(after), f"{node.target.id} has no description"
            kind = cell(segment(source, node.value))
            text = cell(markdown(inspect.cleandoc(after.value.value), None))
            page.append(f"| `{node.target.id}` | `{kind}` | {text} |")
    return "\n".join(page) + "\n"


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--check", action="store_true", help="fail if out of date")
    check = parser.parse_args().check

    current = STUB.read_text(encoding="utf-8")
    stub = documented_stub(current)
    stale = False
    for path, new in ((STUB, stub), (PAGE, reference(stub))):
        old = path.read_text(encoding="utf-8") if path.exists() else ""
        if old == new:
            continue
        if check:
            stale = True
            name = str(path.relative_to(ROOT))
            sys.stderr.writelines(
                difflib.unified_diff(
                    old.splitlines(True), new.splitlines(True), name, "generated"
                )
            )
        else:
            path.write_text(new, encoding="utf-8")
    if stale:
        sys.exit("out of date: install the package and run scripts/python_docs.py")


if __name__ == "__main__":
    main()
