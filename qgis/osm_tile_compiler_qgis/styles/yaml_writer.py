# SPDX-License-Identifier: GPL-2.0-or-later
"""A small YAML emitter for the layer styles file (QGIS does not ship
PyYAML everywhere). Mappings and lists of mappings in block style, short
lists of scalars and small mappings of scalars in flow style; every string
is double-quoted, so no value is read as another type.

Plain Python, no QGIS imports."""

import json
import math
import re

_PLAIN_KEY = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")
_RESERVED = {"true", "false", "null", "none", "yes", "no", "on", "off", "y", "n", "~"}


def _key(key):
    text = str(key)
    if _PLAIN_KEY.match(text) and text.lower() not in _RESERVED:
        return text
    return json.dumps(text, ensure_ascii=False)


def _scalar(value):
    if value is None:
        return "null"
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, int):
        return str(value)
    if isinstance(value, float):
        if math.isnan(value) or math.isinf(value):
            raise ValueError("NaN and infinity have no place in a style")
        if value == int(value) and abs(value) < 1e15:
            return str(int(value))
        return repr(round(value, 6))
    return json.dumps(str(value), ensure_ascii=False)


def _is_scalar(value):
    return value is None or isinstance(value, (bool, int, float, str))


def _flow(value):
    """Flow style for scalars, lists of scalars (or of such lists) and
    mappings of scalars; None when ``value`` needs block style."""
    if _is_scalar(value):
        return _scalar(value)
    if isinstance(value, (list, tuple)):
        items = [_flow(item) for item in value]
        if any(item is None for item in items) or any(isinstance(item, dict) for item in value):
            return None
        return "[" + ", ".join(items) + "]"
    if isinstance(value, dict):
        if not all(_is_scalar(item) or isinstance(item, (list, tuple)) for item in value.values()):
            return None
        parts = []
        for key, item in value.items():
            text = _flow(item)
            if text is None:
                return None
            parts.append(f"{_key(key)}: {text}")
        return "{" + ", ".join(parts) + "}"
    raise TypeError(f"cannot write {type(value).__name__} as YAML")


def _block(value, indent, lines, width):
    pad = " " * indent
    if isinstance(value, dict):
        if not value:
            lines.append(pad + "{}")
            return
        for key, item in value.items():
            flow = _flow(item)
            if flow is not None and len(pad) + len(str(key)) + len(flow) + 2 <= width:
                lines.append(f"{pad}{_key(key)}: {flow}")
            elif isinstance(item, (list, tuple)) and item:
                lines.append(f"{pad}{_key(key)}:")
                _block(item, indent + 2, lines, width)
            elif isinstance(item, dict) and item:
                lines.append(f"{pad}{_key(key)}:")
                _block(item, indent + 2, lines, width)
            else:
                lines.append(f"{pad}{_key(key)}: {flow if flow is not None else _flow(item)}")
        return
    if isinstance(value, (list, tuple)):
        if not value:
            lines.append(pad + "[]")
            return
        for item in value:
            flow = _flow(item)
            if flow is not None and (not isinstance(item, dict) or len(pad) + len(flow) + 2 <= width):
                lines.append(f"{pad}- {flow}")
                continue
            nested = []
            _block(item, indent + 2, nested, width)
            # The first line of the item goes after the dash.
            nested[0] = f"{pad}- {nested[0][indent + 2 :]}"
            lines.extend(nested)
        return
    lines.append(pad + _scalar(value))


def dumps(value, width=100, header=None):
    """``value`` (dicts, lists, strings, numbers, booleans, None) as YAML."""
    lines = []
    if header:
        lines.extend(f"# {line}" if line else "#" for line in header.splitlines())
    _block(value, 0, lines, width)
    return "\n".join(lines) + "\n"
