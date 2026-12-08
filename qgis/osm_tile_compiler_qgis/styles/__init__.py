# SPDX-License-Identifier: GPL-2.0-or-later
"""QGIS styles as the compiler's style blocks."""

from .convert import layer_style, layer_styles_document, write_layer_styles

__all__ = ["layer_style", "layer_styles_document", "write_layer_styles"]
