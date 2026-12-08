# SPDX-License-Identifier: GPL-2.0-or-later
"""QGIS renderers and labels as the compiler's layer styles file."""

import pytest

yaml = pytest.importorskip("yaml")


# ------------------------------------------------------------ the emitter


def test_yaml_writer_round_trips():
    from osm_tile_compiler_qgis.styles import yaml_writer

    document = {
        "layers": [
            {
                "id": "segments",
                "style": [
                    {"when": {"status": ["assigned", "active"]}, "minzoom": 10, "fill": {"color": "#ff0000"}},
                    {
                        "line": {
                            "color": {"match": "kind", "values": {"yes": "#000000", "no": "#ffffff", "3": "#00ff00"}},
                            "width": 1.5,
                            "dash": [4, 2],
                        }
                    },
                    {"label": {"text": 'say "{name}"\n{ref}', "size": 12.5, "halo": "#ffffffaa"}},
                ],
            },
            {"id": "x", "style": {"circle": {"color": {"steps": "n", "stops": [[0, "#000000"], [10.5, "#111111"]]}}}},
            {"id": "true", "style": {}},
        ]
    }
    text = yaml_writer.dumps(document, header="hello\nworld")
    assert text.startswith("# hello\n# world\n")
    assert yaml.safe_load(text) == document
    assert yaml_writer.dumps({"on": True, "none": None}) == '"on": true\n"none": null\n'
    with pytest.raises(ValueError):
        yaml_writer.dumps({"a": float("nan")})


# ------------------------------------------------------------ QGIS

qgis_core = pytest.importorskip("qgis.core")


@pytest.fixture
def layers(qgis_app):
    made = []

    def make(kind, name="layer", fields="name:string&field=status:string&field=n:integer"):
        from qgis.core import QgsVectorLayer

        layer = QgsVectorLayer(f"{kind}?crs=EPSG:4326&field={fields}", name, "memory")
        assert layer.isValid()
        made.append(layer)
        return layer

    return make


def convert(tmp_path, *layers):
    from osm_tile_compiler_qgis.styles import write_layer_styles

    path = tmp_path / "styles.yml"
    report = write_layer_styles(list(layers), str(path))
    document = yaml.safe_load(path.read_text())
    return {entry["id"]: entry["style"] for entry in document["layers"]}, report


def test_single_symbols(layers, tmp_path):
    from qgis.core import QgsFillSymbol, QgsLineSymbol, QgsMarkerSymbol, QgsSingleSymbolRenderer

    polygon = layers("Polygon", "Parcels")
    polygon.setRenderer(
        QgsSingleSymbolRenderer(
            QgsFillSymbol.createSimple({"color": "255,0,0,128", "outline_color": "0,0,255,255", "outline_width": "0.5"})
        )
    )
    outline = layers("Polygon", "Outlines")
    outline.setRenderer(
        QgsSingleSymbolRenderer(
            QgsFillSymbol.createSimple(
                {"style": "no", "outline_color": "#00ff00", "outline_width": "1", "outline_style": "dot"}
            )
        )
    )
    line = layers("LineString", "Roads")
    symbol = QgsLineSymbol.createSimple({"color": "#336699", "width": "0.79375", "line_style": "dash"})
    symbol.setOpacity(0.5)
    line.setRenderer(QgsSingleSymbolRenderer(symbol))
    custom = layers("LineString", "Custom dash")
    symbol = QgsLineSymbol.createSimple(
        {"color": "#000000", "width": "1", "use_custom_dash": "1", "customdash": "3;1", "customdash_unit": "MM"}
    )
    custom.setRenderer(QgsSingleSymbolRenderer(symbol))
    point = layers("Point", "Stations")
    point.setRenderer(
        QgsSingleSymbolRenderer(
            QgsMarkerSymbol.createSimple(
                {"name": "circle", "color": "#ffcc00", "size": "4", "outline_color": "#000000", "outline_width": "0.5"}
            )
        )
    )
    point.setOpacity(0.8)
    styles, report = convert(tmp_path, polygon, outline, line, custom, point)
    assert styles["parcels"] == {"fill": {"color": "#ff0000", "opacity": 0.5, "outline": "#0000ff"}}
    assert styles["outlines"] == {"line": {"color": "#00ff00", "width": 3.78, "dash": [1, 2]}}
    assert styles["roads"] == {"line": {"color": "#336699", "width": 3, "dash": [4, 2], "opacity": 0.5}}
    assert styles["custom_dash"]["line"]["dash"] == [3, 1]
    assert styles["stations"] == {
        "circle": {"color": "#ffcc00", "radius": 7.56, "stroke": "#000000", "strokeWidth": 1.89, "opacity": 0.8}
    }
    assert report["warnings"] == []
    assert [item["id"] for item in report["layers"]] == ["parcels", "outlines", "roads", "custom_dash", "stations"]


def test_categorized_becomes_match(layers, tmp_path):
    from qgis.core import QgsCategorizedSymbolRenderer, QgsLineSymbol, QgsRendererCategory

    line = layers("LineString", "status")
    categories = [
        QgsRendererCategory(value, QgsLineSymbol.createSimple({"color": color, "width": "0.5"}), value)
        for value, color in (("open", "#00aa00"), ("closed", "#aa0000"))
    ]
    categories.append(
        QgsRendererCategory(["a", "b"], QgsLineSymbol.createSimple({"color": "#0000aa", "width": "0.5"}), "ab")
    )
    line.setRenderer(QgsCategorizedSymbolRenderer("status", categories))
    styles, report = convert(tmp_path, line)
    assert styles["status"] == {
        "line": {
            "color": {
                "match": "status",
                "values": {"open": "#00aa00", "closed": "#aa0000", "a": "#0000aa", "b": "#0000aa"},
                "else": "#00000000",
            },
            "width": 1.89,
        }
    }
    # A default category gives the else colour.
    categories.append(
        QgsRendererCategory("", QgsLineSymbol.createSimple({"color": "#999999", "width": "0.5"}), "other")
    )
    line.setRenderer(QgsCategorizedSymbolRenderer("status", categories))
    styles, _ = convert(tmp_path, line)
    assert styles["status"]["line"]["color"]["else"] == "#999999"
    assert report["warnings"] == []


def test_categorized_with_other_differences_becomes_rules(layers, tmp_path):
    from qgis.core import QgsCategorizedSymbolRenderer, QgsLineSymbol, QgsRendererCategory

    line = layers("LineString", "widths")
    categories = [
        QgsRendererCategory("major", QgsLineSymbol.createSimple({"color": "#000000", "width": "1"}), "major"),
        QgsRendererCategory("minor", QgsLineSymbol.createSimple({"color": "#000000", "width": "0.5"}), "minor"),
    ]
    line.setRenderer(QgsCategorizedSymbolRenderer('"status"', categories))
    styles, _ = convert(tmp_path, line)
    assert styles["widths"] == [
        {"when": {"status": "major"}, "line": {"color": "#000000", "width": 3.78}},
        {"when": {"status": "minor"}, "line": {"color": "#000000", "width": 1.89}},
    ]


def test_graduated_becomes_steps(layers, tmp_path):
    from qgis.core import QgsFillSymbol, QgsGraduatedSymbolRenderer, QgsRendererRange

    polygon = layers("Polygon", "pod")
    ranges = [
        QgsRendererRange(low, high, QgsFillSymbol.createSimple({"color": color, "outline_style": "no"}), f"{low}")
        for low, high, color in ((50, 100, "#ff0000"), (0, 25, "#ffffff"), (25, 50, "#ff8888"))
    ]
    polygon.setRenderer(QgsGraduatedSymbolRenderer("n", ranges))
    styles, report = convert(tmp_path, polygon)
    assert styles["pod"] == {
        "fill": {
            "color": {"steps": "n", "stops": [[0, "#ffffff"], [25, "#ff8888"], [50, "#ff0000"]]},
            "opacity": 1,
        }
    }
    assert report["warnings"] == []


def test_rule_based_becomes_when(layers, tmp_path):
    from qgis.core import QgsMarkerSymbol, QgsRuleBasedRenderer

    point = layers("Point", "Clues")
    root = QgsRuleBasedRenderer.Rule(None)

    def marker(color):
        return QgsMarkerSymbol.createSimple({"name": "circle", "color": color, "size": "2", "outline_style": "no"})

    root.appendChild(QgsRuleBasedRenderer.Rule(marker("#ff0000"), filterExp="\"status\" = 'new'"))
    root.appendChild(QgsRuleBasedRenderer.Rule(marker("#00ff00"), filterExp="status IN ('seen', 'checked')"))
    scaled = QgsRuleBasedRenderer.Rule(marker("#0000ff"), 0, 0, filterExp='"n" = 3 AND "status" = \'x\'')
    scaled.setMinimumScale(70000)  # zoomed out to about z13
    scaled.setMaximumScale(1100)  # zoomed in to about z19
    root.appendChild(scaled)
    group = QgsRuleBasedRenderer.Rule(None, filterExp="\"status\" = 'a' OR \"status\" = 'b'")
    group.appendChild(QgsRuleBasedRenderer.Rule(marker("#111111"), filterExp='"n" = 1'))
    root.appendChild(group)
    root.appendChild(QgsRuleBasedRenderer.Rule(marker("#222222"), filterExp='"n" > 5'))
    off = QgsRuleBasedRenderer.Rule(marker("#333333"), filterExp='"n" = 9')
    off.setActive(False)
    root.appendChild(off)
    point.setRenderer(QgsRuleBasedRenderer(root))
    styles, report = convert(tmp_path, point)
    circles = [
        (rule.get("when"), rule["circle"]["color"], rule.get("minzoom"), rule.get("maxzoom"))
        for rule in styles["clues"]
    ]
    assert circles == [
        ({"status": "new"}, "#ff0000", None, None),
        ({"status": ["seen", "checked"]}, "#00ff00", None, None),
        ({"n": 3, "status": "x"}, "#0000ff", 13, 19),
        ({"status": ["a", "b"], "n": 1}, "#111111", None, None),
        (None, "#222222", None, None),
    ]
    assert len(report["warnings"]) == 1
    assert report["warnings"][0].startswith('Clues: the rule filter "n" > 5 cannot be expressed')


def test_labels(layers, tmp_path):
    from qgis.core import (
        Qgis,
        QgsPalLayerSettings,
        QgsTextBufferSettings,
        QgsTextFormat,
        QgsVectorLayerSimpleLabeling,
    )
    from qgis.PyQt.QtGui import QColor

    def label(layer, text, expression, placement=Qgis.LabelPlacement.OverPoint, buffer=False):
        settings = QgsPalLayerSettings()
        settings.fieldName = text
        settings.isExpression = expression
        settings.placement = placement
        text_format = QgsTextFormat()
        text_format.setSize(12)
        text_format.setSizeUnit(Qgis.RenderUnit.Pixels)
        text_format.setColor(QColor("#123456"))
        if buffer:
            settings_buffer = QgsTextBufferSettings()
            settings_buffer.setEnabled(True)
            settings_buffer.setColor(QColor("#fafafa"))
            text_format.setBuffer(settings_buffer)
        settings.setFormat(text_format)
        settings.scaleVisibility = True
        settings.minimumScale = 140000
        settings.maximumScale = 0
        layer.setLabeling(QgsVectorLayerSimpleLabeling(settings))
        layer.setLabelsEnabled(True)

    field = layers("Point", "field")
    label(field, "name", False, buffer=True)
    joined = layers("LineString", "joined")
    label(joined, "\"name\" || ' (' || \"n\" || ')'", True, Qgis.LabelPlacement.Curved)
    concat = layers("Polygon", "concat")
    label(concat, 'concat("name", \' \', "status")', True)
    other = layers("Point", "other")
    label(other, 'upper("name")', True)
    styles, report = convert(tmp_path, field, joined, concat, other)
    assert styles["field"]["label"] == {
        "text": "{name}",
        "size": 12,
        "color": "#123456",
        "halo": "#fafafa",
        "minzoom": 12,
        "placement": "point",
    }
    assert styles["joined"]["label"]["text"] == "{name} ({n})"
    assert styles["joined"]["label"]["placement"] == "line"
    assert styles["concat"]["label"]["text"] == "{name} {status}"
    assert "label" not in styles["other"]
    assert report["warnings"] == ['other: the label expression upper("name") is not fields joined with text; no labels']


def test_labels_with_rules(layers, tmp_path):
    from qgis.core import QgsLineSymbol, QgsPalLayerSettings, QgsRuleBasedRenderer, QgsVectorLayerSimpleLabeling

    line = layers("LineString", "ruled")
    root = QgsRuleBasedRenderer.Rule(None)
    root.appendChild(QgsRuleBasedRenderer.Rule(QgsLineSymbol.createSimple({"color": "#000000"}), filterExp='"n" = 1'))
    root.appendChild(QgsRuleBasedRenderer.Rule(QgsLineSymbol.createSimple({"color": "#ffffff"}), filterExp='"n" = 2'))
    line.setRenderer(QgsRuleBasedRenderer(root))
    settings = QgsPalLayerSettings()
    settings.fieldName = "name"
    line.setLabeling(QgsVectorLayerSimpleLabeling(settings))
    line.setLabelsEnabled(True)
    line.setScaleBasedVisibility(True)
    line.setMinimumScale(300000)  # about z11
    styles, _ = convert(tmp_path, line)
    assert [rule.get("when") for rule in styles["ruled"]] == [{"n": 1}, {"n": 2}, None]
    assert styles["ruled"][2]["label"]["text"] == "{name}"
    assert all(rule["minzoom"] == 11 for rule in styles["ruled"])


def test_unsupported_symbols_fall_back(layers, tmp_path):
    from qgis.core import (
        QgsFillSymbol,
        QgsGradientFillSymbolLayer,
        QgsHeatmapRenderer,
        QgsMarkerSymbol,
        QgsSingleSymbolRenderer,
        QgsSvgMarkerSymbolLayer,
    )

    svg = layers("Point", "Shelters")
    symbol = QgsMarkerSymbol()
    symbol.changeSymbolLayer(0, QgsSvgMarkerSymbolLayer("/nowhere/hut.svg"))
    svg.setRenderer(QgsSingleSymbolRenderer(symbol))
    gradient = layers("Polygon", "Lakes")
    symbol = QgsFillSymbol()
    symbol.changeSymbolLayer(0, QgsGradientFillSymbolLayer())
    gradient.setRenderer(QgsSingleSymbolRenderer(symbol))
    heat = layers("Point", "Heat")
    heat.setRenderer(QgsHeatmapRenderer())
    square = layers("Point", "Squares")
    square.setRenderer(QgsSingleSymbolRenderer(QgsMarkerSymbol.createSimple({"name": "square", "color": "#00ff00"})))
    styles, report = convert(tmp_path, svg, gradient, heat, square)
    assert styles["shelters"]["circle"]["radius"] == 4
    assert styles["lakes"]["fill"]["opacity"] == 0.25
    assert styles["heat"] == {"circle": {"color": "#e31a1c", "radius": 4, "stroke": "#ffffff", "strokeWidth": 1}}
    assert styles["squares"]["circle"]["color"] == "#00ff00"
    text = "\n".join(report["warnings"])
    assert "Shelters: the symbol layer(s) SvgMarker have no tile style equivalent" in text
    assert "Lakes: the symbol layer(s) GradientFill" in text
    assert "Heat: the heatmapRenderer renderer has no tile style equivalent" in text
    assert "Squares: its markers are drawn as circles" in text


def test_layer_ids_and_pairs(layers, tmp_path):
    from qgis.core import QgsVectorLayer

    first = layers("Point", "My Layer")
    second = layers("Point", "my layer")
    third = layers("Point", "whatever")
    table = QgsVectorLayer("None?field=a:string", "table", "memory")
    styles, report = convert(tmp_path, first, second, ("segments", third), table)
    assert list(styles) == ["my_layer", "my_layer_2", "segments"]
    assert report["layers"][-1]["warnings"] == ["table: a layer without geometry has no style"]
