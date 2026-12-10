# SPDX-License-Identifier: GPL-2.0-or-later
""" "What this run will use": a panel in the tool's dialog that lists, as
the parameters change, the OSM data, area and zooms, the basemap's layers,
the supplemental datasets, the project layers, rasters and edits a run
will take in, and the files it will write, with what to check first.

It is the widget of an optional string parameter (``INPUTS_PREVIEW``)
whose value is always empty: Processing has no other way to put a panel of
our own in its dialog. Scripts and ``qgis_process`` can leave it out; the
same list is written at the top of every run's log.
"""

from qgis.core import Qgis, QgsProcessingContext, QgsProcessingParameterString, QgsProject
from qgis.PyQt.QtCore import QTimer
from qgis.PyQt.QtWidgets import QLabel, QSizePolicy, QTextBrowser

from .base import tr

try:  # Processing's Python widget wrappers (QGIS 3.x and 4.0)
    from processing.gui.wrappers import DIALOG_STANDARD, WidgetWrapper
except ImportError:  # pragma: no cover - a QGIS without them gets no panel
    WidgetWrapper = None
    DIALOG_STANDARD = None

try:
    from qgis.gui import QgsProcessingParametersGenerator
except ImportError:  # pragma: no cover
    QgsProcessingParametersGenerator = None

PREVIEW = "INPUTS_PREVIEW"
#: How long the panel waits after a change before it lists again.
DELAY_MS = 400


def add_preview_parameter(algorithm):
    """Adds the panel to ``algorithm``'s dialog. Call it where the panel
    should appear among the parameters (after the last basic one)."""
    parameter = QgsProcessingParameterString(PREVIEW, tr("What this run will use"), optional=True)
    parameter.setHelp(tr("Shows, in the dialog, what the run will take in and write. Its value is not used."))
    if WidgetWrapper is not None:
        parameter.setMetadata({"widget_wrapper": {"class": f"{__name__}.InputsPreviewWrapper"}})
    else:
        parameter.setFlags(parameter.flags() | Qgis.ProcessingParameterFlag.Hidden)
    algorithm.addParameter(parameter)


if WidgetWrapper is not None:

    class InputsPreviewWrapper(WidgetWrapper):
        """The panel: a read-only rich text view refreshed shortly after any
        other parameter changes."""

        def createWidget(self):  # noqa: N802
            self._generator = None
            self._others = []
            self.browser = None
            if self.dialogType != DIALOG_STANDARD:
                label = QLabel(tr("Listed in the tool's own dialog and at the top of its log"))
                label.setWordWrap(True)
                return label
            browser = QTextBrowser()
            browser.setObjectName("otcInputsPreview")
            browser.setOpenLinks(False)
            browser.setMinimumHeight(320)
            browser.setSizePolicy(QSizePolicy.Policy.Expanding, QSizePolicy.Policy.Expanding)
            browser.setHtml(f"<i>{tr('Listing…')}</i>")
            self.browser = browser
            self._timer = QTimer(browser)
            self._timer.setSingleShot(True)
            self._timer.setInterval(DELAY_MS)
            self._timer.timeout.connect(self.refresh)
            return browser

        def createLabel(self):  # noqa: N802
            if self.dialogType != DIALOG_STANDARD:
                return super().createLabel()
            label = QLabel(f"<b>{self.parameterDefinition().description()}</b>")
            label.setToolTip(self.parameterDefinition().help())
            return label

        def registerProcessingParametersGenerator(self, generator):  # noqa: N802
            super().registerProcessingParametersGenerator(generator)
            self._generator = generator

        def postInitialize(self, wrappers):  # noqa: N802
            if self.browser is None:
                return
            for wrapper in wrappers:
                if wrapper is self:
                    continue
                signal = getattr(wrapper, "widgetValueHasChanged", None)
                if signal is not None:
                    signal.connect(self.schedule)
                    self._others.append(wrapper)
            project = QgsProject.instance()
            project.layersAdded.connect(self.schedule)
            project.layersRemoved.connect(self.schedule)
            self.browser.destroyed.connect(self._disconnect_project)
            self.schedule()

        def _disconnect_project(self, *_args):
            project = QgsProject.instance()
            for signal in (project.layersAdded, project.layersRemoved):
                try:
                    signal.disconnect(self.schedule)
                except (TypeError, RuntimeError):
                    pass

        def schedule(self, *_args):
            if self.browser is not None:
                self._timer.start()

        def algorithm(self):
            algorithm = self.parameterDefinition().algorithm()
            if algorithm is None or not hasattr(algorithm, "preview_summary"):
                getter = getattr(self.dialog, "algorithm", None)
                algorithm = getter() if callable(getter) else None
            return algorithm

        def current_parameters(self):
            if self._generator is None:
                return {}
            if QgsProcessingParametersGenerator is not None:
                try:
                    return self._generator.createProcessingParameters(
                        QgsProcessingParametersGenerator.Flag.SkipValidation
                    )
                except TypeError:
                    pass
            return self._generator.createProcessingParameters()

        def summary(self):
            """The summary for the dialog's current values."""
            algorithm = self.algorithm()
            if algorithm is None or not hasattr(algorithm, "preview_summary"):
                return None
            context = QgsProcessingContext()
            context.setProject(QgsProject.instance())
            try:
                parameters = self.current_parameters()
            except Exception as error:  # noqa: BLE001 - a value Processing refuses
                from .. import inputs

                summary = inputs.Summary(tr("What this run will use"))
                summary.error(str(error))
                return summary
            return algorithm.preview_summary(parameters, context)

        def refresh(self):
            if self.browser is None:
                return
            summary = self.summary()
            if summary is None:
                self.browser.setHtml("")
                return
            bar = self.browser.verticalScrollBar()
            position = bar.value()
            self.browser.setHtml(summary.html())
            bar.setValue(position)

        # The parameter's value: always empty.

        def setValue(self, value):  # noqa: N802
            pass

        def value(self):
            return None
