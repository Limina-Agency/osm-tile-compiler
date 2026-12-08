# SPDX-License-Identifier: GPL-2.0-or-later
"""``serve`` from QGIS: sharing archives with phones on the network, and
showing PMTiles archives (which QGIS cannot open) through the server's XYZ
endpoint ``/tiles/<name>/{z}/{x}/{y}.<ext>``."""

import json
import os
import urllib.request

from .backend import BackendError, UnsupportedKind
from .backend.pmtiles import archive_metadata
from .layers import archive_tile_format, fetch_style, terrain_layer, vector_tile_layer

#: Sharing with phones on the network is the point of "Share to phones";
#: the dock says so while it is on.
ALL_INTERFACES = "0.0.0.0"  # nosec B104


class ServeManager:
    """The ``serve`` processes the plugin started; ``stop_all`` ends them."""

    def __init__(self, backend_getter):
        self._backend_getter = backend_getter
        self.share = None
        self.share_archives = []
        self.local = {}

    def _cli(self):
        backend = self._backend_getter()
        cli = getattr(backend, "cli", None)
        if cli is None:
            raise UnsupportedKind("serve", backend.name)
        return cli

    @staticmethod
    def _mlt_as_mvt(cli, archives):
        """Whether ``--mlt-as-mvt`` is needed (an MLT archive), checking the
        compiler has it."""
        if not any(archive_tile_format(path) == "mlt" for path in archives):
            return False
        if not cli.capabilities().supports_option("serve.mltAsMvt"):
            raise BackendError(
                "This archive holds MLT tiles, which QGIS cannot draw, and the installed "
                "osm-tile-compiler cannot serve them as MVT (serve --mlt-as-mvt). Update "
                "the compiler, or compile with MVT tiles."
            )
        return True

    # ------------------------------------------------------------------
    # Share to phones

    def start_share(self, archives, style_pack=None, port=8080):
        """Serves ``archives`` to the network (``--host 0.0.0.0``); returns
        the URL other devices open."""
        self.stop_share()
        cli = self._cli()
        archives = [str(path) for path in archives]
        mlt_as_mvt = False
        try:
            mlt_as_mvt = self._mlt_as_mvt(cli, archives)
        except BackendError:
            # Phones draw MLT themselves; serve the archive as it is.
            mlt_as_mvt = False
        try:
            self.share = cli.start_serve(
                archives, host=ALL_INTERFACES, port=port, style_pack=style_pack, mlt_as_mvt=mlt_as_mvt
            )
        except BackendError:
            if not port:
                raise
            # The port is taken: let the system pick one.
            self.share = cli.start_serve(
                archives, host=ALL_INTERFACES, port=0, style_pack=style_pack, mlt_as_mvt=mlt_as_mvt
            )
        self.share_archives = archives
        return self.share_url()

    def share_url(self):
        if self.share is None or not self.share.running():
            return None
        base = self.share.lan_url or self.share.url
        if len(self.share_archives) == 1:
            name = os.path.splitext(os.path.basename(self.share_archives[0]))[0]
            return f"{base}/maps/{name}"
        return base + "/"

    def stop_share(self):
        if self.share is not None:
            self.share.stop()
        self.share = None
        self.share_archives = []

    def sharing(self):
        return self.share is not None and self.share.running()

    # ------------------------------------------------------------------
    # Show a PMTiles archive in QGIS

    def local_server(self, archive):
        """A server on 127.0.0.1 for ``archive``, started once."""
        archive = os.path.abspath(str(archive))
        server = self.local.get(archive)
        if server is not None and server.running():
            return server
        cli = self._cli()
        mlt_as_mvt = self._mlt_as_mvt(cli, [archive])
        server = cli.start_serve([archive], host="127.0.0.1", port=0, mlt_as_mvt=mlt_as_mvt)
        self.local[archive] = server
        return server

    def tile_source(self, archive):
        """``(url_template, min_zoom, max_zoom)`` of ``archive`` served
        locally, from the server's TileJSON."""
        server = self.local_server(archive)
        name = os.path.splitext(os.path.basename(str(archive)))[0]
        tilejson_url = f"{server.url}/tiles/{name}.json"
        if not tilejson_url.startswith("http://127.0.0.1:") and not tilejson_url.startswith("http://localhost:"):
            raise BackendError(f"unexpected local server address {server.url}")
        # Our own server on localhost.
        with urllib.request.urlopen(tilejson_url, timeout=10) as response:  # nosec B310
            tilejson = json.load(response)
        template = tilejson["tiles"][0]
        return template, int(tilejson.get("minzoom", 0)), int(tilejson.get("maxzoom", 14))

    def pmtiles_layer(self, archive, name=None, style=None):
        """A vector tile layer showing ``archive`` through the local server,
        styled; returns ``(layer, warnings)``. Fetches the style when none
        is given (runs the compiler)."""
        template, min_zoom, max_zoom = self.tile_source(archive)
        if style is None:
            style = fetch_style(self._backend_getter(), archive)
        name = name or os.path.splitext(os.path.basename(str(archive)))[0]
        return vector_tile_layer(template, name, style, min_zoom=min_zoom, max_zoom=max_zoom)

    def terrain_layer(self, archive, name=None):
        """A raster layer of heights showing the raster-dem ``archive``
        (from ``dem``) through the local server, with the XYZ provider's
        Terrarium or Terrain-RGB interpretation, so QGIS treats it as
        elevation; returns ``(layer, warnings)``."""
        info = archive_metadata(archive) or {}
        metadata = info.get("metadata") or {}
        warnings = []
        if info.get("tile_type") not in ("png", "webp"):
            raise BackendError(f"{archive} holds {info.get('tile_type') or 'unknown'} tiles, not raster-dem tiles")
        encoding = str(metadata.get("encoding") or "terrarium").lower()
        if info.get("tile_type") == "webp":
            warnings.append("WebP terrain tiles need a QGIS built with WebP support.")
        template, min_zoom, max_zoom = self.tile_source(archive)
        tile_size = int(metadata.get("tileSize") or 512)
        name = name or os.path.splitext(os.path.basename(str(archive)))[0]
        return terrain_layer(template, name, encoding, min_zoom, max_zoom, tile_size), warnings

    def stop_all(self):
        self.stop_share()
        for server in self.local.values():
            server.stop()
        self.local.clear()


_MANAGER = None


def manager():
    """The plugin-wide ``ServeManager``."""
    global _MANAGER
    if _MANAGER is None:
        from . import settings

        _MANAGER = ServeManager(settings.get_backend)
    return _MANAGER


def shutdown():
    global _MANAGER
    if _MANAGER is not None:
        _MANAGER.stop_all()
    _MANAGER = None
