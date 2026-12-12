# SPDX-License-Identifier: GPL-2.0-or-later
"""The dock panel: compile a basemap for an area, follow its progress, open
it; share archives with phones; show PMTiles archives in QGIS."""

import os

from qgis.core import (
    Qgis,
    QgsApplication,
    QgsCoordinateReferenceSystem,
    QgsCoordinateTransform,
    QgsProcessingContext,
    QgsProcessingFeedback,
    QgsProcessingUtils,
    QgsProject,
    QgsRectangle,
    QgsTask,
    QgsVectorLayer,
)
from qgis.gui import QgsDockWidget, QgsExtentGroupBox, QgsFileWidget
from qgis.PyQt.QtCore import Qt, QTimer, pyqtSignal
from qgis.PyQt.QtGui import QGuiApplication
from qgis.PyQt.QtWidgets import (
    QCheckBox,
    QFormLayout,
    QGroupBox,
    QHBoxLayout,
    QLabel,
    QLineEdit,
    QListWidget,
    QListWidgetItem,
    QProgressBar,
    QPushButton,
    QRadioButton,
    QScrollArea,
    QSpinBox,
    QTextBrowser,
    QVBoxLayout,
    QWidget,
)

from .. import inputs, serving, settings
from ..backend import BackendError, CompilerNotFound, JobCancelled, JobError, jobs
from ..layer_inputs import describe_vector_layers
from ..layers import archive_tile_format, fetch_style, vector_tile_layer
from .install_dialog import open_settings, show_install_help


class CompileTask(QgsTask):
    """Runs a compile on QGIS's task manager."""

    message = pyqtSignal(str)
    done = pyqtSignal(bool, str)

    def __init__(self, backend, request, area_name=None):
        super().__init__("Compile OSM basemap", QgsTask.Flag.CanCancel)
        self.backend = backend
        self.request = request
        self.area_name = area_name
        self.error = ""
        self.style = None
        self.result = None

    def _progress(self, event):
        if event.message:
            self.message.emit(event.message)
        percent = event.percent()
        if percent is not None:
            self.setProgress(percent)

    def run(self):
        try:
            if self.area_name:
                if self.backend.supports("fetch_extract"):
                    self.message.emit(f"Downloading the extract of {self.area_name}")
                    fetched = self.backend.run(
                        "fetch_extract",
                        {"directory": os.path.join(self.request["sources"], "extracts"), "area": self.area_name},
                        progress=self._progress,
                        cancelled=self.isCanceled,
                    )
                    self.request["inputPbf"] = fetched["path"]
                else:
                    self.request["geofabrikArea"] = self.area_name
                    self.request["downloadDir"] = os.path.join(self.request["sources"], "extracts")
                    os.makedirs(self.request["downloadDir"], exist_ok=True)
            self.result = self.backend.run(
                "compile_basemap", self.request, progress=self._progress, cancelled=self.isCanceled
            )
            if self.request.get("tileFormat", "mvt") == "mvt":
                self.message.emit("Fetching the style")
                self.style = fetch_style(self.backend, self.request["output"], sar=self.request.get("sar", False))
            return True
        except JobCancelled:
            self.error = "Cancelled"
            return False
        except (JobError, BackendError, OSError, KeyError) as error:
            self.error = str(error)
            return False

    def finished(self, ok):
        self.done.emit(bool(ok), self.error)


class OsmTileCompilerDock(QgsDockWidget):
    def __init__(self, iface, parent=None):
        super().__init__("OSM Tile Compiler", parent)
        self.setObjectName("OsmTileCompilerDock")
        self.iface = iface
        self.task = None
        self.last_output = None
        self.last_style = None
        self._preview_timer = QTimer(self)
        self._preview_timer.setSingleShot(True)
        self._preview_timer.setInterval(400)
        self._preview_timer.timeout.connect(self.refresh_preview)
        self._build()
        self.refresh_backend()
        project = QgsProject.instance()
        project.layersAdded.connect(self.refresh_layer_list)
        project.layersRemoved.connect(self.refresh_layer_list)
        self.refresh_layer_list()

    # ------------------------------------------------------------------
    # Layout

    def _build(self):
        body = QWidget()
        layout = QVBoxLayout(body)

        status = QHBoxLayout()
        self.backend_label = QLabel()
        self.backend_label.setWordWrap(True)
        status.addWidget(self.backend_label, 1)
        self.install_button = QPushButton("How to install")
        self.install_button.clicked.connect(lambda: show_install_help(self, self.iface))
        status.addWidget(self.install_button)
        settings_button = QPushButton("Settings")
        settings_button.clicked.connect(self._open_settings)
        status.addWidget(settings_button)
        layout.addLayout(status)

        compile_box = QGroupBox("Compile a basemap")
        form = QFormLayout(compile_box)
        self.from_file = QRadioButton("OSM extract")
        self.from_area = QRadioButton("Geofabrik region")
        self.from_file.setChecked(True)
        self.pbf = QgsFileWidget()
        self.pbf.setFilter("OSM PBF (*.osm.pbf *.pbf)")
        self.pbf.setStorageMode(QgsFileWidget.StorageMode.GetFile)
        self.area_name = QLineEdit()
        self.area_name.setPlaceholderText("monaco, malopolskie, us/georgia, PL-12 ...")
        form.addRow(self.from_file, self.pbf)
        form.addRow(self.from_area, self.area_name)

        self.extent = QgsExtentGroupBox()
        self.extent.setTitle("Limit to an area")
        self.extent.setCheckable(True)
        self.extent.setChecked(False)
        canvas = self.iface.mapCanvas() if self.iface is not None else None
        if canvas is not None:
            self.extent.setMapCanvas(canvas)
            self.extent.setOriginalExtent(canvas.extent(), canvas.mapSettings().destinationCrs())
            self.extent.setCurrentExtent(canvas.extent(), canvas.mapSettings().destinationCrs())
            self.extent.setOutputCrs(QgsCoordinateReferenceSystem("EPSG:4326"))
        form.addRow(self.extent)

        zooms = QHBoxLayout()
        self.min_zoom = QSpinBox()
        self.min_zoom.setRange(0, 16)
        self.max_zoom = QSpinBox()
        self.max_zoom.setRange(0, 16)
        self.max_zoom.setValue(14)
        zooms.addWidget(self.min_zoom)
        zooms.addWidget(QLabel("to"))
        zooms.addWidget(self.max_zoom)
        form.addRow("Zooms", zooms)

        self.output = QgsFileWidget()
        self.output.setStorageMode(QgsFileWidget.StorageMode.SaveFile)
        self.output.setFilter("MBTiles (*.mbtiles);;PMTiles (*.pmtiles)")
        form.addRow("Save as", self.output)

        self.fetch_sources = QCheckBox("Download missing supplemental datasets (about 1 GB once)")
        self.search_index = QCheckBox("Write a search index for the locator (PMTiles only)")
        form.addRow(self.fetch_sources)
        form.addRow(self.search_index)

        self.layer_list = QListWidget()
        self.layer_list.setObjectName("otcDockLayers")
        self.layer_list.setToolTip("Tick project vector layers to add to the basemap, each as a tile layer of its own")
        self.layer_list.setMaximumHeight(110)
        form.addRow(QLabel("Project layers to add as tile layers"))
        form.addRow(self.layer_list)

        self.preview = QTextBrowser()
        self.preview.setObjectName("otcDockPreview")
        self.preview.setOpenLinks(False)
        self.preview.setMinimumHeight(170)
        form.addRow(QLabel("<b>What this compile will use</b>"))
        form.addRow(self.preview)

        buttons = QHBoxLayout()
        self.compile_button = QPushButton("Compile")
        self.compile_button.clicked.connect(self.start_compile)
        self.cancel_button = QPushButton("Cancel")
        self.cancel_button.setEnabled(False)
        self.cancel_button.clicked.connect(self.cancel_compile)
        self.open_button = QPushButton("Open result")
        self.open_button.setEnabled(False)
        self.open_button.clicked.connect(self.open_result)
        buttons.addWidget(self.compile_button)
        buttons.addWidget(self.cancel_button)
        buttons.addWidget(self.open_button)
        form.addRow(buttons)
        self.progress = QProgressBar()
        self.progress.setRange(0, 100)
        self.progress.setValue(0)
        self.progress_label = QLabel()
        self.progress_label.setWordWrap(True)
        form.addRow(self.progress)
        form.addRow(self.progress_label)
        layout.addWidget(compile_box)
        for signal in (
            self.from_file.toggled,
            self.pbf.fileChanged,
            self.area_name.textChanged,
            self.extent.toggled,
            self.extent.extentChanged,
            self.min_zoom.valueChanged,
            self.max_zoom.valueChanged,
            self.output.fileChanged,
            self.fetch_sources.toggled,
            self.search_index.toggled,
            self.layer_list.itemChanged,
        ):
            signal.connect(self.schedule_preview)

        share_box = QGroupBox("Share to phones")
        share = QFormLayout(share_box)
        self.share_archive = QgsFileWidget()
        self.share_archive.setFilter("PMTiles or MBTiles (*.pmtiles *.mbtiles)")
        share.addRow("Archive", self.share_archive)
        self.style_pack = QgsFileWidget()
        self.style_pack.setStorageMode(QgsFileWidget.StorageMode.GetDirectory)
        share.addRow("Offline style pack", self.style_pack)
        self.share_button = QPushButton("Start sharing")
        self.share_button.setCheckable(True)
        self.share_button.toggled.connect(self.toggle_share)
        share.addRow(self.share_button)
        self.share_url = QLabel("Not sharing")
        self.share_url.setTextFormat(Qt.TextFormat.RichText)
        self.share_url.setOpenExternalLinks(True)
        self.share_url.setTextInteractionFlags(Qt.TextInteractionFlag.TextBrowserInteraction)
        self.share_url.setWordWrap(True)
        share.addRow(self.share_url)
        layout.addWidget(share_box)

        show_box = QGroupBox("Show PMTiles in QGIS")
        show = QFormLayout(show_box)
        self.show_archive = QgsFileWidget()
        self.show_archive.setFilter("PMTiles (*.pmtiles)")
        show.addRow("Archive", self.show_archive)
        self.show_button = QPushButton("Show")
        self.show_button.clicked.connect(self.show_pmtiles)
        show.addRow(self.show_button)
        layout.addWidget(show_box)

        team_box = QGroupBox("Field teams")
        team = QFormLayout(team_box)
        self.package_button = QPushButton("Package for teams…")
        self.package_button.setToolTip(
            "Basemap, overlay, terrain, styles and QGIS/QField copies in one folder for a team to take offline"
        )
        self.package_button.clicked.connect(self.open_package_dialog)
        team.addRow(self.package_button)
        self.terrain_archive = QgsFileWidget()
        self.terrain_archive.setFilter("Terrain tiles (*.pmtiles *.mbtiles)")
        team.addRow("Terrain tiles", self.terrain_archive)
        self.terrain_button = QPushButton("Show terrain tiles")
        self.terrain_button.setToolTip("Adds the raster-dem archive as an elevation layer (Terrarium or Terrain-RGB)")
        self.terrain_button.clicked.connect(self.show_terrain)
        team.addRow(self.terrain_button)
        layout.addWidget(team_box)
        layout.addStretch(1)

        scroll = QScrollArea()
        scroll.setWidgetResizable(True)
        scroll.setWidget(body)
        self.setWidget(scroll)

    # ------------------------------------------------------------------

    def _open_settings(self):
        if self.iface is not None:
            open_settings(self.iface)
        self.refresh_backend()

    def refresh_backend(self):
        try:
            backend = settings.get_backend(refresh=True)
        except CompilerNotFound:
            self.backend_label.setText("osm-tile-compiler is not installed.")
            self.install_button.setVisible(True)
            return None
        except BackendError as error:
            self.backend_label.setText(str(error))
            self.install_button.setVisible(True)
            return None
        self.backend_label.setText(backend.describe())
        self.install_button.setVisible(False)
        self.share_button.setEnabled(backend.cli is not None)
        self.show_button.setEnabled(backend.cli is not None)
        self.terrain_button.setEnabled(backend.cli is not None)
        from ..processing_provider.package_algorithms import PackageForTeams

        missing = [kind for kind in PackageForTeams.KINDS if not backend.supports(kind)]
        self.package_button.setEnabled(not missing)
        self.package_button.setToolTip(
            f"The installed compiler does not offer {', '.join(missing)}; update it to package for teams"
            if missing
            else "Basemap, overlay, terrain, styles and QGIS/QField copies in one folder for a team to take offline"
        )
        if backend.cli is None:
            self.share_url.setText("Sharing needs the osm-tile-compiler command line tool.")
        return backend

    def _backend(self):
        try:
            return settings.get_backend()
        except CompilerNotFound as error:
            show_install_help(self, self.iface, str(error))
        except BackendError as error:
            self._message(str(error), Qgis.MessageLevel.Critical)
        return None

    def _message(self, text, level=Qgis.MessageLevel.Info):
        if self.iface is not None:
            self.iface.messageBar().pushMessage("OSM Tile Compiler", text, level=level, duration=8)
        else:
            self.progress_label.setText(text)

    def _bounds(self):
        if not self.extent.isChecked():
            return None
        rectangle = self.extent.outputExtent()
        crs = self.extent.outputCrs()
        wgs84 = QgsCoordinateReferenceSystem("EPSG:4326")
        if crs != wgs84:
            rectangle = QgsCoordinateTransform(crs, wgs84, QgsProject.instance()).transformBoundingBox(rectangle)
        if rectangle.isEmpty():
            return None
        return jobs.bounds(rectangle.xMinimum(), rectangle.yMinimum(), rectangle.xMaximum(), rectangle.yMaximum())

    # ------------------------------------------------------------------
    # Project layers and the preview

    def refresh_layer_list(self, *_args):
        """Lists the project's vector layers, keeping the ticks."""
        ticked = set(self.checked_layer_ids())
        self.layer_list.blockSignals(True)
        self.layer_list.clear()
        layers = [
            layer
            for layer in QgsProject.instance().mapLayers().values()
            if isinstance(layer, QgsVectorLayer) and layer.isSpatial()
        ]
        for layer in sorted(layers, key=lambda item: item.name().lower()):
            item = QListWidgetItem(layer.name())
            item.setData(Qt.ItemDataRole.UserRole, layer.id())
            item.setFlags(item.flags() | Qt.ItemFlag.ItemIsUserCheckable)
            item.setCheckState(Qt.CheckState.Checked if layer.id() in ticked else Qt.CheckState.Unchecked)
            self.layer_list.addItem(item)
        if not layers:
            item = QListWidgetItem("No vector layers in the project")
            item.setFlags(Qt.ItemFlag.NoItemFlags)
            self.layer_list.addItem(item)
        self.layer_list.blockSignals(False)
        self.schedule_preview()

    def checked_layer_ids(self):
        ids = []
        for index in range(self.layer_list.count()):
            item = self.layer_list.item(index)
            if item.checkState() == Qt.CheckState.Checked and item.data(Qt.ItemDataRole.UserRole):
                ids.append(item.data(Qt.ItemDataRole.UserRole))
        return ids

    def checked_layers(self):
        project = QgsProject.instance()
        return [layer for layer in (project.mapLayer(layer_id) for layer_id in self.checked_layer_ids()) if layer]

    def schedule_preview(self, *_args):
        self._preview_timer.start()

    def _output_path(self):
        output = self.output.filePath().strip()
        if output and not output.lower().endswith((".mbtiles", ".pmtiles")):
            output += ".mbtiles"
        return output or None

    def input_summary(self):
        """What a compile with the panel's fields would use."""
        summary = inputs.Summary("What this compile will use")
        sources = settings.sources_dir()
        pbf = self.pbf.filePath().strip() if self.from_file.isChecked() else None
        region = self.area_name.text().strip() if self.from_area.isChecked() else None
        summary.append(inputs.extract_section(pbf or None, region or None, os.path.join(sources, "extracts")))
        if self.min_zoom.value() > self.max_zoom.value():
            summary.error("The lowest zoom is above the highest")
        try:
            bounds = self._bounds()
        except Exception:  # noqa: BLE001 - a half-typed extent
            bounds = None
        summary.append(inputs.area_section(bounds, min_zoom=self.min_zoom.value(), max_zoom=self.max_zoom.value()))
        summary.append(
            inputs.schema_section("openmaptiles", inputs.schema_layer_names("openmaptiles"), summary=summary)
        )
        summary.append(
            inputs.datasets_section(
                sources, "fetch" if self.fetch_sources.isChecked() else "present", "openmaptiles", summary=summary
            )
        )
        area = QgsRectangle(bounds["west"], bounds["south"], bounds["east"], bounds["north"]) if bounds else None
        described = describe_vector_layers(self.checked_layers(), area=area)
        summary.append(
            inputs.data_layers_section(
                described, summary=summary, reserved=[name for name, _ in inputs.OPENMAPTILES_LAYERS]
            )
        )
        written = summary.section("Written")
        output = self._output_path()
        if output:
            written.items.append(inputs.output_item(output, "mvt", True, summary=summary))
        else:
            written.add("A new .mbtiles file in the scratch directory", settings.temp_dir())
        if self.search_index.isChecked():
            if not output or not output.lower().endswith(".pmtiles"):
                summary.error("A search index needs a PMTiles basemap (.pmtiles)")
            else:
                written.add(
                    os.path.basename(os.path.splitext(output)[0]) + "-search.idx", "search index for the locator"
                )
        return summary

    def refresh_preview(self):
        try:
            summary = self.input_summary()
            text = summary.html()
        except Exception as error:  # noqa: BLE001 - shown in the panel instead
            text = f"<p style='color:#b00020'>Could not list the inputs: {error}</p>"
        bar = self.preview.verticalScrollBar()
        position = bar.value()
        self.preview.setHtml(text)
        bar.setValue(position)

    def _data_layer_entries(self):
        """``dataLayers`` for the ticked layers; layers the compiler cannot
        read are saved to a GeoPackage first, as the Processing tools do."""
        layers = self.checked_layers()
        if not layers:
            return []
        context = QgsProcessingContext()
        context.setProject(QgsProject.instance())
        feedback = QgsProcessingFeedback()
        entries = []
        assigned = jobs.assign_tile_layers([layer.name() for layer in layers])
        for layer, (name, low, high) in zip(layers, assigned):
            path, table = QgsProcessingUtils.convertToCompatibleFormatAndLayerName(
                layer, False, name, ["gpkg", "geojson", "shp", "fgb", "parquet"], "gpkg", context, feedback
            )
            crs = layer.crs().authid() if layer.crs().isValid() else None
            if crs and not crs.upper().startswith("EPSG:"):
                crs = layer.crs().toWkt()
            entries.append(jobs.data_layer(name, path, table=table or None, crs=crs, min_zoom=low, max_zoom=high))
        return entries

    # ------------------------------------------------------------------
    # Compile

    def build_request(self):
        """The compile request the panel's fields ask for, and the region
        name when compiling a Geofabrik region. Raises ValueError."""
        area_name = self.area_name.text().strip() if self.from_area.isChecked() else None
        pbf = self.pbf.filePath().strip() if self.from_file.isChecked() else None
        if not area_name and not pbf:
            raise ValueError("Choose an OSM extract or type a Geofabrik region")
        if pbf and not os.path.isfile(pbf):
            raise ValueError(f"{pbf} does not exist")
        output = self.output.filePath().strip()
        if not output:
            stem = area_name or os.path.basename(pbf).split(".")[0]
            output = os.path.join(settings.temp_dir(), f"{jobs.tile_layer_name(stem)}.mbtiles")
            index = 1
            while os.path.exists(output):
                output = os.path.join(settings.temp_dir(), f"{jobs.tile_layer_name(stem)}-{index}.mbtiles")
                index += 1
            self.output.setFilePath(output)
        if not output.lower().endswith((".mbtiles", ".pmtiles")):
            output += ".mbtiles"
        if os.path.exists(output):
            raise ValueError(f"{output} exists already")
        if self.search_index.isChecked() and not output.lower().endswith(".pmtiles"):
            raise ValueError("A search index needs a PMTiles basemap (.pmtiles)")
        if self.min_zoom.value() > self.max_zoom.value():
            raise ValueError("The lowest zoom is above the highest")
        sources = settings.sources_dir()
        omit = [] if self.fetch_sources.isChecked() else jobs.missing_datasets(sources)
        request = jobs.compile_request(
            pbf,
            output,
            sources,
            settings.temp_dir(),
            sources_policy="fetch_missing" if self.fetch_sources.isChecked() else None,
            omit_sources=omit,
            area_bounds=self._bounds(),
            min_zoom=self.min_zoom.value(),
            max_zoom=self.max_zoom.value(),
            search_index=self.search_index.isChecked(),
            data_layers=self._data_layer_entries(),
        )
        return request, area_name

    def start_compile(self):
        backend = self._backend()
        if backend is None:
            return
        try:
            request, area_name = self.build_request()
        except ValueError as error:
            self._message(str(error), Qgis.MessageLevel.Warning)
            return
        self.task = CompileTask(backend, request, area_name)
        self.task.message.connect(self.progress_label.setText)
        self.task.progressChanged.connect(lambda value: self.progress.setValue(int(value)))
        self.task.done.connect(self._compile_done)
        self.compile_button.setEnabled(False)
        self.cancel_button.setEnabled(True)
        self.open_button.setEnabled(False)
        self.progress.setValue(0)
        self.progress_label.setText("Starting")
        QgsApplication.taskManager().addTask(self.task)

    def cancel_compile(self):
        if self.task is not None:
            self.task.cancel()
            self.progress_label.setText("Cancelling")

    def _compile_done(self, ok, error):
        task = self.task
        self.task = None
        self.compile_button.setEnabled(True)
        self.cancel_button.setEnabled(False)
        if not ok:
            self.progress_label.setText(error or "Failed")
            if error != "Cancelled":
                self._message(error or "The compile failed", Qgis.MessageLevel.Critical)
            return
        self.progress.setValue(100)
        self.last_output = task.request["output"]
        self.last_style = task.style
        self.progress_label.setText(f"Wrote {self.last_output}")
        self.open_button.setEnabled(True)
        self.share_archive.setFilePath(self.last_output)
        if self.last_output.lower().endswith(".pmtiles"):
            self.show_archive.setFilePath(self.last_output)
        self.open_result()

    def open_result(self):
        if not self.last_output or not os.path.isfile(self.last_output):
            return
        name = os.path.splitext(os.path.basename(self.last_output))[0]
        if self.last_output.lower().endswith(".pmtiles"):
            self._show(self.last_output, self.last_style)
            return
        layer, warnings = vector_tile_layer(self.last_output, name, self.last_style)
        if not layer.isValid():
            self._message(f"QGIS could not open {self.last_output}", Qgis.MessageLevel.Critical)
            return
        QgsProject.instance().addMapLayer(layer)
        for warning in warnings[:3]:
            self._message(warning, Qgis.MessageLevel.Info)

    # ------------------------------------------------------------------
    # Serve

    def toggle_share(self, checked):
        manager = serving.manager()
        if not checked:
            manager.stop_share()
            self.share_button.setText("Start sharing")
            self.share_url.setText("Not sharing")
            return
        archive = self.share_archive.filePath().strip()
        if not archive or not os.path.isfile(archive):
            self._message("Choose an archive to share", Qgis.MessageLevel.Warning)
            self.share_button.setChecked(False)
            return
        QGuiApplication.setOverrideCursor(Qt.CursorShape.WaitCursor)
        try:
            url = manager.start_share(
                [archive],
                style_pack=self.style_pack.filePath().strip() or None,
                port=settings.integer(settings.SHARE_PORT, 8080),
            )
        except BackendError as error:
            self._message(str(error), Qgis.MessageLevel.Critical)
            self.share_button.setChecked(False)
            return
        finally:
            QGuiApplication.restoreOverrideCursor()
        self.share_button.setText("Stop sharing")
        self.share_url.setText(
            f'Open <a href="{url}">{url}</a> on a phone on the same network. '
            "Anyone on the network can reach it while sharing is on."
        )

    def show_pmtiles(self):
        archive = self.show_archive.filePath().strip()
        if not archive or not os.path.isfile(archive):
            self._message("Choose a PMTiles archive", Qgis.MessageLevel.Warning)
            return
        self._show(archive, None)

    def _show(self, archive, style):
        if self._backend() is None:
            return
        QGuiApplication.setOverrideCursor(Qt.CursorShape.WaitCursor)
        try:
            layer, warnings = serving.manager().pmtiles_layer(archive, style=style)
        except (BackendError, OSError, ValueError, KeyError) as error:
            self._message(str(error), Qgis.MessageLevel.Critical)
            return
        finally:
            QGuiApplication.restoreOverrideCursor()
        if not layer.isValid():
            self._message(f"QGIS could not open the tiles of {archive}", Qgis.MessageLevel.Critical)
            return
        if archive_tile_format(archive) == "mlt":
            warnings.append("MLT tiles are served to QGIS as MVT.")
        QgsProject.instance().addMapLayer(layer)
        for warning in warnings[:3]:
            self._message(warning)

    # ------------------------------------------------------------------
    # Field teams

    def open_package_dialog(self):
        """Opens "Package for teams" in the Processing dialog, with the
        canvas extent as the area."""
        if self._backend() is None:
            return
        import processing

        parameters = {}
        canvas = self.iface.mapCanvas() if self.iface is not None else None
        if canvas is not None:
            extent = canvas.extent()
            crs = canvas.mapSettings().destinationCrs().authid()
            parameters["EXTENT"] = (
                f"{extent.xMinimum()},{extent.xMaximum()},{extent.yMinimum()},{extent.yMaximum()} [{crs}]"
            )
        processing.execAlgorithmDialog("osmtilecompiler:package_for_teams", parameters)

    def show_terrain(self):
        archive = self.terrain_archive.filePath().strip()
        if not archive or not os.path.isfile(archive):
            self._message("Choose a terrain archive (from DEM to terrain tiles)", Qgis.MessageLevel.Warning)
            return None
        if self._backend() is None:
            return None
        QGuiApplication.setOverrideCursor(Qt.CursorShape.WaitCursor)
        try:
            layer, warnings = serving.manager().terrain_layer(archive)
        except (BackendError, OSError, ValueError, KeyError) as error:
            self._message(str(error), Qgis.MessageLevel.Critical)
            return None
        finally:
            QGuiApplication.restoreOverrideCursor()
        if not layer.isValid():
            self._message(f"QGIS could not open the terrain of {archive}", Qgis.MessageLevel.Critical)
            return None
        QgsProject.instance().addMapLayer(layer)
        for warning in warnings[:3]:
            self._message(warning)
        return layer

    def shutdown(self):
        self._preview_timer.stop()
        project = QgsProject.instance()
        for signal in (project.layersAdded, project.layersRemoved):
            try:
                signal.disconnect(self.refresh_layer_list)
            except (TypeError, RuntimeError):
                pass
        if self.task is not None:
            self.task.cancel()
