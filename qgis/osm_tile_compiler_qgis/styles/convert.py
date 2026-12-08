# SPDX-License-Identifier: GPL-2.0-or-later
"""QGIS styles of vector layers as a *layer styles file*: the style blocks
the compiler draws data layers with on devices (see the field contract).

``write_layer_styles(layers, path)`` converts each layer's renderer and
labels and writes the YAML; what has no equivalent falls back to a default
and is named in the report's warnings.

Covered: single symbol (simple fill, line and marker: colour, width,
outline, opacity, dash), categorized (``match``), graduated (``steps``),
rule-based rules whose filters compare attributes with values (``when``),
scale ranges (``minzoom``/``maxzoom``) and simple labels (a field, or an
expression concatenating fields and text)."""

import math

from qgis.core import (
    Qgis,
    QgsCategorizedSymbolRenderer,
    QgsExpression,
    QgsExpressionNodeBinaryOperator,
    QgsExpressionNodeColumnRef,
    QgsExpressionNodeFunction,
    QgsExpressionNodeInOperator,
    QgsExpressionNodeLiteral,
    QgsFillSymbol,
    QgsGraduatedSymbolRenderer,
    QgsLineSymbol,
    QgsMarkerSymbol,
    QgsNullSymbolRenderer,
    QgsRuleBasedLabeling,
    QgsRuleBasedRenderer,
    QgsSimpleFillSymbolLayer,
    QgsSimpleLineSymbolLayer,
    QgsSimpleMarkerSymbolLayer,
    QgsSingleSymbolRenderer,
    QgsVectorLayer,
    QgsVectorLayerSimpleLabeling,
    QgsWkbTypes,
)
from qgis.PyQt.QtCore import Qt

from ..backend.jobs import tile_layer_name
from . import yaml_writer

#: Pixels per millimetre, at the 96 DPI MapLibre and QGIS's converters use.
PX_PER_MM = 96 / 25.4
#: Scale denominator of zoom 0 (QGIS's vector tile convention).
ZOOM0_SCALE = 559082264.0287178

DEFAULTS = {
    "point": {"circle": {"color": "#e31a1c", "radius": 4, "stroke": "#ffffff", "strokeWidth": 1}},
    "line": {"line": {"color": "#3388ff", "width": 2}},
    "polygon": {"fill": {"color": "#3388ff", "opacity": 0.25, "outline": "#3388ff"}},
}

#: Qt pen styles as dash arrays in line widths (Qt's own patterns).
PEN_DASHES = {
    Qt.PenStyle.DashLine: [4, 2],
    Qt.PenStyle.DotLine: [1, 2],
    Qt.PenStyle.DashDotLine: [4, 2, 1, 2],
    Qt.PenStyle.DashDotDotLine: [4, 2, 1, 2, 1, 2],
}

#: The paths of a block that hold colours (``match``/``steps`` go there).
COLOR_PATHS = (("fill", "color"), ("fill", "outline"), ("line", "color"), ("circle", "color"), ("circle", "stroke"))

_OPS = QgsExpressionNodeBinaryOperator.BinaryOperator


class _Context:
    """Warnings and the layer-wide values of one conversion."""

    def __init__(self, layer):
        self.layer = layer
        self.name = layer.name()
        self.kind = geometry_kind(layer)
        self.opacity = layer.opacity()
        self.warnings = []

    def warn(self, message):
        text = f"{self.name}: {message}"
        if text not in self.warnings:
            self.warnings.append(text)


def geometry_kind(layer):
    return {
        QgsWkbTypes.GeometryType.PointGeometry: "point",
        QgsWkbTypes.GeometryType.LineGeometry: "line",
        QgsWkbTypes.GeometryType.PolygonGeometry: "polygon",
    }.get(layer.geometryType())


# --------------------------------------------------------------------------
# Values


def hex_color(color, alpha=True):
    """``#rrggbb``, or ``#rrggbbaa`` when the colour is not opaque."""
    text = f"#{color.red():02x}{color.green():02x}{color.blue():02x}"
    if alpha and color.alpha() < 255:
        text += f"{color.alpha():02x}"
    return text


def _number(value, digits=2):
    value = round(float(value), digits)
    return int(value) if value == int(value) else value


def to_px(value, unit, context, what):
    """A size in ``unit`` as pixels."""
    if unit == Qgis.RenderUnit.Pixels:
        factor = 1.0
    elif unit == Qgis.RenderUnit.Points:
        factor = 96 / 72
    elif unit == Qgis.RenderUnit.Inches:
        factor = 96.0
    elif unit == Qgis.RenderUnit.Millimeters:
        factor = PX_PER_MM
    else:
        context.warn(f"the {what} is in map units, which a tile style cannot follow; it is read as millimetres")
        factor = PX_PER_MM
    return _number(float(value) * factor)


def scale_to_zoom(scale):
    if not scale or scale <= 0:
        return None
    return max(0, min(24, int(round(math.log2(ZOOM0_SCALE / scale)))))


def zoom_range(minimum_scale, maximum_scale):
    """``(minzoom, maxzoom)`` of QGIS's scale range (``minimum_scale`` is the
    most zoomed-out denominator, 0 for none)."""
    return scale_to_zoom(minimum_scale), scale_to_zoom(maximum_scale)


def _opacity(*factors):
    value = 1.0
    for factor in factors:
        value *= factor
    return _number(value)


# --------------------------------------------------------------------------
# Symbols


def _dash(layer, width_px, context):
    """A simple line layer's dash as a list in line widths, or None."""
    if layer.useCustomDashPattern():
        vector = list(layer.customDashVector())
        if not vector:
            return None
        widths = [to_px(item, layer.customDashPatternUnit(), context, "dash") for item in vector]
        base = width_px or 1
        return [_number(item / base) for item in widths]
    return PEN_DASHES.get(layer.penStyle())


def _check_data_defined(layer, context):
    properties = layer.dataDefinedProperties()
    if properties is not None and properties.hasActiveProperties():
        context.warn(f"data-defined properties of the {layer.layerType()} symbol layer are ignored")


def _line_from(layer, symbol_opacity, context):
    width = to_px(layer.width(), layer.widthUnit(), context, "line width")
    color = layer.color()
    block = {"color": hex_color(color, alpha=False), "width": width}
    dash = _dash(layer, width, context)
    if dash:
        block["dash"] = dash
    opacity = _opacity(color.alphaF(), symbol_opacity, context.opacity)
    if opacity < 1:
        block["opacity"] = opacity
    return block


def _fill_symbol(symbol, context):
    layers = [layer for layer in symbol.symbolLayers() if layer.enabled()]
    fills = [layer for layer in layers if isinstance(layer, QgsSimpleFillSymbolLayer)]
    lines = [layer for layer in layers if isinstance(layer, QgsSimpleLineSymbolLayer)]
    others = [layer for layer in layers if layer not in fills and layer not in lines]
    for layer in fills + lines:
        _check_data_defined(layer, context)
    if others:
        names = ", ".join(sorted({layer.layerType() for layer in others}))
        context.warn(f"the symbol layer(s) {names} have no tile style equivalent and are left out")
    if not fills and not lines:
        block = {"fill": dict(DEFAULTS["polygon"]["fill"])}
        block["fill"]["color"] = hex_color(symbol.color(), alpha=False)
        context.warn("its fill symbol is drawn as a plain fill")
        return block
    block = {}
    fill = fills[-1] if fills else None
    if len(fills) > 1:
        context.warn("only the top simple fill of its symbol is used")
    if fill is not None and fill.brushStyle() != Qt.BrushStyle.NoBrush:
        color = fill.color()
        block["fill"] = {
            "color": hex_color(color, alpha=False),
            "opacity": _opacity(color.alphaF(), symbol.opacity(), context.opacity),
        }
        if fill.brushStyle() != Qt.BrushStyle.SolidPattern:
            context.warn("its hatched fill is drawn as a solid fill")
        outline = None
        if lines:
            outline = lines[-1].color()
        elif fill.strokeStyle() != Qt.PenStyle.NoPen and fill.strokeColor().alpha() > 0:
            outline = fill.strokeColor()
        if outline is not None:
            block["fill"]["outline"] = hex_color(outline)
        return block
    if lines:
        block["line"] = _line_from(lines[-1], symbol.opacity(), context)
    elif fill is not None and fill.strokeStyle() != Qt.PenStyle.NoPen:
        color = fill.strokeColor()
        width = to_px(fill.strokeWidth(), fill.strokeWidthUnit(), context, "outline width")
        block["line"] = {"color": hex_color(color, alpha=False), "width": width}
        dash = PEN_DASHES.get(fill.strokeStyle())
        if dash:
            block["line"]["dash"] = dash
        opacity = _opacity(color.alphaF(), symbol.opacity(), context.opacity)
        if opacity < 1:
            block["line"]["opacity"] = opacity
    return block


def _line_symbol(symbol, context):
    layers = [layer for layer in symbol.symbolLayers() if layer.enabled()]
    lines = [layer for layer in layers if isinstance(layer, QgsSimpleLineSymbolLayer)]
    others = [layer for layer in layers if layer not in lines]
    if others:
        names = ", ".join(sorted({layer.layerType() for layer in others}))
        context.warn(f"the symbol layer(s) {names} have no tile style equivalent and are left out")
    if not lines:
        block = {"line": dict(DEFAULTS["line"]["line"])}
        block["line"]["color"] = hex_color(symbol.color(), alpha=False)
        context.warn("its line symbol is drawn as a plain line")
        return block
    if len(lines) > 1:
        context.warn(f"only the top line of the {len(lines)} lines of its symbol is drawn")
    _check_data_defined(lines[-1], context)
    return {"line": _line_from(lines[-1], symbol.opacity(), context)}


def _marker_symbol(symbol, context):
    layers = [layer for layer in symbol.symbolLayers() if layer.enabled()]
    markers = [layer for layer in layers if isinstance(layer, QgsSimpleMarkerSymbolLayer)]
    others = [layer for layer in layers if layer not in markers]
    if others:
        names = ", ".join(sorted({layer.layerType() for layer in others}))
        context.warn(f"the symbol layer(s) {names} have no tile style equivalent; a circle is drawn")
    if not markers:
        block = {"circle": dict(DEFAULTS["point"]["circle"])}
        block["circle"]["color"] = hex_color(symbol.color(), alpha=False)
        return block
    marker = markers[-1]
    _check_data_defined(marker, context)
    if marker.shape() != Qgis.MarkerShape.Circle:
        context.warn("its markers are drawn as circles")
    color = marker.color()
    size = to_px(marker.size(), marker.sizeUnit(), context, "marker size")
    block = {"color": hex_color(color, alpha=False), "radius": _number(size / 2)}
    if marker.strokeStyle() != Qt.PenStyle.NoPen and marker.strokeColor().alpha() > 0:
        block["stroke"] = hex_color(marker.strokeColor())
        block["strokeWidth"] = to_px(marker.strokeWidth() or 0.26, marker.strokeWidthUnit(), context, "stroke width")
    opacity = _opacity(color.alphaF(), symbol.opacity(), context.opacity)
    if opacity < 1:
        block["opacity"] = opacity
    return {"circle": block}


def symbol_block(symbol, context):
    """A style block (``fill``/``line``/``circle``) for a QGIS symbol."""
    if symbol is None:
        return {}
    if isinstance(symbol, QgsFillSymbol):
        block = _fill_symbol(symbol, context)
        expected = "polygon"
    elif isinstance(symbol, QgsLineSymbol):
        block = _line_symbol(symbol, context)
        expected = "line"
    elif isinstance(symbol, QgsMarkerSymbol):
        block = _marker_symbol(symbol, context)
        expected = "point"
    else:  # pragma: no cover - QGIS has no other kind
        context.warn("its symbol type is unknown; the default style is used")
        return dict(DEFAULTS.get(context.kind, DEFAULTS["polygon"]))
    if context.kind and expected != context.kind:
        if context.kind == "polygon" and expected == "line":
            pass  # lines draw polygon outlines
        else:
            context.warn(f"a {expected} symbol on a {context.kind} layer is drawn with the default style")
            return _deep_copy(DEFAULTS[context.kind])
    return block


def _deep_copy(value):
    if isinstance(value, dict):
        return {key: _deep_copy(item) for key, item in value.items()}
    if isinstance(value, list):
        return [_deep_copy(item) for item in value]
    return value


# --------------------------------------------------------------------------
# Filters and label expressions


def _literal(node):
    value = node.value()
    if value is None or (hasattr(value, "isNull") and value.isNull()):
        return None
    if isinstance(value, (bool, int, float, str)):
        return value
    return str(value)


def parse_filter(text):
    """A rule filter as ``{attribute: [values]}`` when it only compares
    attributes with values (``"a" = 'v'``, ``"a" IN (...)``, joined by AND,
    or OR over one attribute); None otherwise."""
    expression = QgsExpression(text)
    if expression.hasParserError() or expression.rootNode() is None:
        return None
    return _conditions(expression.rootNode())


def _conditions(node):
    if isinstance(node, QgsExpressionNodeBinaryOperator):
        op = node.op()
        if op == _OPS.boEQ:
            left, right = node.opLeft(), node.opRight()
            if isinstance(right, QgsExpressionNodeColumnRef):
                left, right = right, left
            if isinstance(left, QgsExpressionNodeColumnRef) and isinstance(right, QgsExpressionNodeLiteral):
                value = _literal(right)
                return None if value is None else {left.name(): [value]}
            return None
        if op in (_OPS.boAnd, _OPS.boOr):
            first, second = _conditions(node.opLeft()), _conditions(node.opRight())
            if first is None or second is None:
                return None
            if op == _OPS.boAnd:
                return _merge_and(first, second)
            if len(first) == 1 and set(first) == set(second):
                key = next(iter(first))
                return {key: first[key] + [value for value in second[key] if value not in first[key]]}
            return None
        return None
    if isinstance(node, QgsExpressionNodeInOperator):
        if node.isNotIn() or not isinstance(node.node(), QgsExpressionNodeColumnRef):
            return None
        values = []
        for item in node.list().list():
            if not isinstance(item, QgsExpressionNodeLiteral) or _literal(item) is None:
                return None
            values.append(_literal(item))
        return {node.node().name(): values}
    return None


def _merge_and(first, second):
    """Both conditions; an attribute in both keeps the shared values (an
    empty list: the rule matches nothing)."""
    merged = {key: list(values) for key, values in first.items()}
    for key, values in second.items():
        if key in merged:
            merged[key] = [value for value in merged[key] if value in values]
        else:
            merged[key] = list(values)
    return merged


def _when(conditions):
    return {key: values[0] if len(values) == 1 else values for key, values in conditions.items()}


def label_template(text, is_expression):
    """A label's text as a template (``"{name} {ref}"``), or None when the
    expression is more than fields and text joined together."""
    if not text:
        return None
    if not is_expression:
        return "{" + text + "}"
    expression = QgsExpression(text)
    if expression.hasParserError() or expression.rootNode() is None:
        return None
    parts = _template_parts(expression.rootNode())
    return "".join(parts) if parts else None


def _template_parts(node):
    if isinstance(node, QgsExpressionNodeColumnRef):
        return ["{" + node.name() + "}"]
    if isinstance(node, QgsExpressionNodeLiteral):
        value = _literal(node)
        if value is None:
            return []
        return [str(value).replace("{", "(").replace("}", ")")]
    if isinstance(node, QgsExpressionNodeBinaryOperator) and node.op() in (_OPS.boConcat, _OPS.boPlus):
        left, right = _template_parts(node.opLeft()), _template_parts(node.opRight())
        if left is None or right is None:
            return None
        return left + right
    if isinstance(node, QgsExpressionNodeFunction):
        function = QgsExpression.Functions()[node.fnIndex()]
        if function.name().lower() == "concat":
            parts = []
            for argument in node.args().list():
                part = _template_parts(argument)
                if part is None:
                    return None
                parts.extend(part)
            return parts
    return None


# --------------------------------------------------------------------------
# Renderers


def _paths(block, prefix=()):
    for key, value in block.items():
        if isinstance(value, dict) and key in ("fill", "line", "circle", "label"):
            yield from _paths(value, prefix + (key,))
        else:
            yield prefix + (key,), value


def _set_path(block, path, value):
    for key in path[:-1]:
        block = block.setdefault(key, {})
    block[path[-1]] = value


def _merge_colors(blocks, make_color):
    """One block from several that differ only in colours, with each such
    colour given by ``make_color(path, [colour per block])``; None when the
    blocks differ in more than colours."""
    flattened = [dict(_paths(block)) for block in blocks]
    keys = set(flattened[0])
    if any(set(item) != keys for item in flattened[1:]):
        return None
    merged = _deep_copy(blocks[0])
    for path in sorted(keys):
        values = [item[path] for item in flattened]
        if all(value == values[0] for value in values[1:]):
            continue
        if path not in COLOR_PATHS:
            return None
        _set_path(merged, path, make_color(path, values))
    return merged


def _attribute(renderer, context):
    """The renderer's class attribute when it is a field, else None."""
    attribute = renderer.classAttribute()
    fields = context.layer.fields()
    if fields.indexFromName(attribute) >= 0:
        return attribute
    expression = QgsExpression(attribute)
    node = expression.rootNode()
    if isinstance(node, QgsExpressionNodeColumnRef) and fields.indexFromName(node.name()) >= 0:
        return node.name()
    context.warn(f"it is classified by the expression {attribute}, which a tile style cannot evaluate")
    return None


def _category_values(category):
    value = category.value()
    values = value if isinstance(value, list) else [value]
    out = []
    for item in values:
        if item is None or (hasattr(item, "isNull") and item.isNull()) or item == "":
            continue
        out.append(item if isinstance(item, (int, float, str)) and not isinstance(item, bool) else str(item))
    return out


def _categorized(renderer, context):
    attribute = _attribute(renderer, context)
    categories = list(renderer.categories())
    if attribute is None or not categories:
        return symbol_block(renderer.sourceSymbol() or (categories[0].symbol() if categories else None), context)
    default = None
    items = []
    for category in categories:
        values = _category_values(category)
        if not category.renderState():
            context.warn(f"the hidden category {category.label() or values} is drawn with the others' fallback")
            continue
        block = symbol_block(category.symbol(), context)
        if not values:
            default = block
        else:
            items.append((values, block))
    if not items:
        return default or {}
    blocks = [block for _, block in items] + ([default] if default is not None else [])

    def make_match(path, colours):
        mapping = {}
        for (values, _), colour in zip(items, colours):
            for value in values:
                mapping[str(value)] = colour
        # Features in no category: QGIS does not draw them.
        fallback = colours[len(items)] if default is not None else "#00000000"
        return {"match": attribute, "values": mapping, "else": fallback}

    merged = _merge_colors(blocks, make_match)
    if merged is not None:
        return merged
    # The categories differ in more than colours: one rule per category.
    rules = []
    if default is not None:
        context.warn("its default category is drawn under the other categories")
        rules.append(default)
    for values, block in items:
        rule = {"when": {attribute: values[0] if len(values) == 1 else values}}
        rule.update(block)
        rules.append(rule)
    return rules


def _graduated(renderer, context):
    attribute = _attribute(renderer, context)
    ranges = sorted(renderer.ranges(), key=lambda item: item.lowerValue())
    if attribute is None or not ranges:
        return symbol_block(renderer.sourceSymbol() or (ranges[0].symbol() if ranges else None), context)
    hidden = [item for item in ranges if not item.renderState()]
    if hidden:
        context.warn("its hidden classes are drawn")
    blocks = [symbol_block(item.symbol(), context) for item in ranges]

    def make_steps(path, colours):
        return {"steps": attribute, "stops": [[_number(item.lowerValue(), 6), c] for item, c in zip(ranges, colours)]}

    merged = _merge_colors(blocks, make_steps)
    if merged is not None:
        return merged
    context.warn("its classes differ in more than colour (size, width); only the colours are graduated")
    # Keep the middle class's sizes, graduate the colours.
    middle = blocks[len(blocks) // 2]
    flattened = [dict(_paths(block)) for block in blocks]
    merged = _deep_copy(middle)
    for path in COLOR_PATHS:
        values = [item.get(path) for item in flattened]
        if None in values or all(value == values[0] for value in values):
            continue
        _set_path(merged, path, make_steps(path, values))
    return merged


def _rule_based(renderer, context):
    rules = []

    def walk(rule, conditions, low, high):
        for child in rule.children():
            if not child.active():
                continue
            child_conditions = conditions
            unconditional = False
            if child.isElse():
                context.warn(f"the ELSE rule '{child.label()}' is drawn for every feature, under the other rules")
                unconditional = True
            elif child.filterExpression():
                parsed = parse_filter(child.filterExpression())
                if parsed is None:
                    context.warn(
                        f"the rule filter {child.filterExpression()} cannot be expressed in a tile style; "
                        "its symbol is drawn for every feature"
                    )
                else:
                    child_conditions = _merge_and(conditions, parsed) if conditions else parsed
                    if any(not values for values in child_conditions.values()):
                        continue  # matches nothing
            child_low, child_high = low, high
            if child.dependsOnScale():
                rule_low, rule_high = zoom_range(child.minimumScale(), child.maximumScale())
                if rule_low is not None:
                    child_low = rule_low if child_low is None else max(child_low, rule_low)
                if rule_high is not None:
                    child_high = rule_high if child_high is None else min(child_high, rule_high)
            if child.symbol() is not None:
                block = {}
                if child_conditions:
                    block["when"] = _when(child_conditions)
                if child_low is not None:
                    block["minzoom"] = child_low
                if child_high is not None:
                    block["maxzoom"] = child_high
                block.update(symbol_block(child.symbol(), context))
                if unconditional:
                    rules.insert(0, block)
                else:
                    rules.append(block)
            walk(child, child_conditions, child_low, child_high)

    walk(renderer.rootRule(), {}, None, None)
    if not rules:
        context.warn("no rule could be converted; the default style is used")
        return _deep_copy(DEFAULTS.get(context.kind, DEFAULTS["polygon"]))
    return rules if len(rules) > 1 else rules[0]


def renderer_style(layer, context):
    renderer = layer.renderer()
    if isinstance(renderer, QgsSingleSymbolRenderer):
        return symbol_block(renderer.symbol(), context)
    if isinstance(renderer, QgsCategorizedSymbolRenderer):
        return _categorized(renderer, context)
    if isinstance(renderer, QgsGraduatedSymbolRenderer):
        return _graduated(renderer, context)
    if isinstance(renderer, QgsRuleBasedRenderer):
        return _rule_based(renderer, context)
    if isinstance(renderer, QgsNullSymbolRenderer):
        return {}
    kind = renderer.type() if renderer is not None else "none"
    context.warn(f"the {kind} renderer has no tile style equivalent; the default style is used")
    return _deep_copy(DEFAULTS.get(context.kind, DEFAULTS["polygon"]))


# --------------------------------------------------------------------------
# Labels


def label_block(layer, context):
    """The layer's labels as a ``label`` mapping, or None."""
    labeling = layer.labeling()
    if not layer.labelsEnabled() or labeling is None:
        return None
    if isinstance(labeling, QgsVectorLayerSimpleLabeling):
        settings = labeling.settings()
    elif isinstance(labeling, QgsRuleBasedLabeling):
        children = [rule for rule in labeling.rootRule().children() if rule.active() and rule.settings()]
        if not children:
            return None
        context.warn("only the first rule of its rule-based labels is converted")
        settings = children[0].settings()
    else:
        context.warn("its labels have no tile style equivalent and are left out")
        return None
    text = label_template(settings.fieldName, settings.isExpression)
    if text is None:
        context.warn(f"the label expression {settings.fieldName} is not fields joined with text; no labels")
        return None
    text_format = settings.format()
    block = {
        "text": text,
        "size": to_px(text_format.size(), text_format.sizeUnit(), context, "label size"),
        "color": hex_color(text_format.color()),
    }
    if text_format.buffer().enabled():
        block["halo"] = hex_color(text_format.buffer().color())
    if settings.scaleVisibility:
        low, high = zoom_range(settings.minimumScale, settings.maximumScale)
        if low is not None:
            block["minzoom"] = low
        if high is not None:
            block["maxzoom"] = high
    placement = settings.placement
    if placement in (Qgis.LabelPlacement.Line, Qgis.LabelPlacement.Curved, Qgis.LabelPlacement.PerimeterCurved):
        block["placement"] = "line"
    else:
        block["placement"] = "point"
    return block


# --------------------------------------------------------------------------
# Layers


def layer_style(layer):
    """``(style, warnings)``: a layer's style block(s) (a mapping or a list
    of mappings) and what could not be converted."""
    context = _Context(layer)
    if context.kind is None:
        return {}, [f"{layer.name()}: a layer without geometry has no style"]
    style = renderer_style(layer, context)
    label = label_block(layer, context)
    if label is not None:
        if isinstance(style, list):
            style = style + [{"label": label}]
        else:
            style = dict(style)
            style["label"] = label
    if layer.hasScaleBasedVisibility():
        low, high = zoom_range(layer.minimumScale(), layer.maximumScale())
        blocks = style if isinstance(style, list) else [style]
        for block in blocks:
            if low is not None:
                block["minzoom"] = max(block.get("minzoom", low), low)
            if high is not None:
                block["maxzoom"] = min(block.get("maxzoom", high), high)
    return style, context.warnings


def _named_layers(layers):
    """``(id, layer)`` for layers or ``(id, layer)`` pairs; ids are tile layer
    names, made unique as the data layer step does."""
    used = set()
    for item in layers:
        if isinstance(item, (tuple, list)):
            name, layer = item
            name = tile_layer_name(name)
        else:
            layer = item
            name = tile_layer_name(layer.name())
        while name in used:
            name += "_2"
        used.add(name)
        yield name, layer


def layer_styles_document(layers):
    """``(document, report)`` for ``layers``: the layer styles file as a
    dict, and ``{"layers": [{"id", "name", "warnings"}], "warnings"}``."""
    entries = []
    report = {"layers": [], "warnings": []}
    for name, layer in _named_layers(layers):
        if not isinstance(layer, QgsVectorLayer):
            report["warnings"].append(f"{layer.name()}: not a vector layer; left out")
            continue
        style, warnings = layer_style(layer)
        if style:
            entries.append({"id": name, "style": style})
        elif geometry_kind(layer) is not None:
            warnings = warnings + [f"{layer.name()}: nothing to draw; left out"]
        report["layers"].append({"id": name, "name": layer.name(), "warnings": warnings})
        report["warnings"].extend(warnings)
    return {"layers": entries}, report


def write_layer_styles(layers, path):
    """Writes the layer styles file for ``layers`` (vector layers, or ``(tile
    layer name, layer)`` pairs) at ``path``; returns the report:
    ``{"path", "layers": [{"id", "name", "warnings"}], "warnings"}``."""
    document, report = layer_styles_document(layers)
    text = yaml_writer.dumps(document, header="Layer styles written by the OSM Tile Compiler QGIS plugin.")
    with open(path, "w", encoding="utf-8") as file:
        file.write(text)
    report["path"] = str(path)
    return report
