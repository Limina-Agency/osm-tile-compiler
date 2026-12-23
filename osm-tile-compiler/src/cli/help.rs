//! The usage summary and the `--help` text.

pub(crate) const USAGE: &str = "\
Usage:
  osm-tile-compiler compile <INPUT.pbf>... --output <FILE.pmtiles|FILE.mbtiles> --sources <DIR> [OPTIONS]
  osm-tile-compiler compile --area <NAME> --output <FILE.pmtiles|FILE.mbtiles> --sources <DIR> [OPTIONS]
  osm-tile-compiler compile --request <REQUEST.json> [--threads <N>] [--json]
  osm-tile-compiler kit (<INPUT.pbf>... | --area <NAME>) --output <DIR> --sources <DIR> [--dem <SOURCE>]... [--sign <KEY>] [OPTIONS]
  osm-tile-compiler verify-kit <DIR> [--trusted-key <KEY>]... [--json]
  osm-tile-compiler data-tiles --data <LAYER>=<FILE>... --output <FILE.pmtiles|FILE.mbtiles> [OPTIONS]
  osm-tile-compiler append-layers <ARCHIVE> --data <LAYER>=<FILE>... --output <FILE.pmtiles|FILE.mbtiles> [OPTIONS]
  osm-tile-compiler building-levels <INPUT.pmtiles> <OUTPUT.pmtiles> [--threads <N>]
  osm-tile-compiler search-index <INPUT.pmtiles> [--output <FILE.idx>] [--threads <N>] [--json]
  osm-tile-compiler search <FILE.idx|FILE.pmtiles> <QUERY>... [--near <LON LAT>] [OPTIONS]
  osm-tile-compiler features <INPUT.pmtiles|INPUT.mbtiles> --output <DIR> [--zoom <N>] [--layers <A,B,...>] [--bounds <W S E N>] [--no-clip]
  osm-tile-compiler fetch-sources <DIR>
  osm-tile-compiler schema verify <FILE.yml|shortbread> [--json]
  osm-tile-compiler schema layers <FILE.yml|shortbread|openmaptiles>
  osm-tile-compiler style <ARCHIVE_URL> [--glyphs <URL>] [--sprite <URL>] [--offline <DIR>] [--sar] [--tile-format <F>] [--terrain <URL>] [--contours <URL>]
  osm-tile-compiler style <ARCHIVE> --format qml [--output <FILE.qml>] [--schema <S>] [--sar] [--json]
  osm-tile-compiler style <ARCHIVE> [--format qml] [--schema-file <S.yml>] [--layer-styles <STYLES.yml> [--layer-styles-archive <URL>]]
  osm-tile-compiler inspect <FILE.pmtiles> [--json]
  osm-tile-compiler data-info <FILE>[,<KEY>=<VALUE>...] [--json]
  osm-tile-compiler verify <FILE.pmtiles> [--json]
  osm-tile-compiler tile-sizes <FILE.pmtiles|FILE.mbtiles> --output <FILE.geojson> [--zoom <N>]... [--json]
  osm-tile-compiler extract <INPUT.pmtiles|URL> --output <FILE.pmtiles> [--bounds <W S E N>] [--polygon <FILE>] [OPTIONS]
  osm-tile-compiler diff <OLD.pmtiles> <NEW.pmtiles> --output <FILE.delta> [--sign <KEY>] [--changed-tiles <FILE>] [--json]
  osm-tile-compiler apply <OLD.pmtiles> <FILE.delta> (--output <NEW.pmtiles> | --in-place) [--trusted-key <KEY>]... [--json]
  osm-tile-compiler update <INPUT.pbf> [CHANGES.osc...] --output <NEW.pbf> [OPTIONS]
  osm-tile-compiler pbf-info <INPUT.pbf> [--json]
  osm-tile-compiler pbf-merge <A.pbf> <B.pbf>... --output <OUT.pbf> [--overwrite] [--threads <N>] [--json]
  osm-tile-compiler pbf-clip <INPUT.pbf> --output <OUT.pbf> (--bounds <W S E N> | --polygon <FILE>) [--filter <EXPR>]... [OPTIONS]
  osm-tile-compiler changed-area <INPUT.pbf> --changes <CHANGES.osc>... --output <BOXES.geojson> [OPTIONS]
  osm-tile-compiler serve <ARCHIVE|KIT>... [--style-pack <DIR>] [--host <ADDR>] [--port <N>] [--mlt-as-mvt]
  osm-tile-compiler martin-config <ARCHIVE|DIR>... --output <DIR> [--fonts <DIR>] [--sprites <DIR>] [--json]
  osm-tile-compiler osm-layers <INPUT.pbf> --output <FILE.gpkg|FILE.geojson> [--filter <EXPR>]... [OPTIONS]
  osm-tile-compiler osm-edits <EXTRACT.pbf> --edits <FILE.gpkg>... --output <EDITED.pbf> [--change <FILE.osc>] [--upload-change <FILE.osc>] [--dry-run] [--json]
  osm-tile-compiler osm-tags <INPUT.pbf> [--bounds <W S E N> | --polygon <FILE>] [--key <K>] [--top <N>] [--json]
  osm-tile-compiler dem <DEM.tif|DIR|URL|LIST.txt>... --output <FILE.pmtiles|FILE.mbtiles> [OPTIONS]
  osm-tile-compiler contours <DEM.tif|DIR|URL|LIST.txt>... --output <FILE.pmtiles|FILE.mbtiles> [OPTIONS]
  osm-tile-compiler reproject <X Y>... --from <CRS> --to <CRS|tile:Z>
  osm-tile-compiler reproject <FILE.csv|-> --from <CRS> --to <CRS|tile:Z> [--output <FILE>]
  osm-tile-compiler reproject <VECTOR> --to <CRS> --output <FILE.geojson> [--from <CRS>]
  osm-tile-compiler reproject <RASTER.tif|DIR|URL>... --output <FILE.tif> [--to <CRS>] [OPTIONS]
  osm-tile-compiler keygen <FILE.key>
  osm-tile-compiler sign <FILE> --key <FILE.key> [--json]
  osm-tile-compiler verify-signature <FILE> [--trusted-key <KEY>]... [--signature <FILE.sig>] [--json]
  osm-tile-compiler capabilities [--json]
  osm-tile-compiler completions <bash|zsh|fish>
  osm-tile-compiler help | --help
  osm-tile-compiler --version";

pub(crate) const HELP: &str = "\
Compiles an OpenStreetMap PBF extract into an OpenMapTiles-schema vector
basemap, written as one PMTiles or MBTiles archive.

Usage:
  osm-tile-compiler compile <INPUT.pbf>... --output <FILE.pmtiles|FILE.mbtiles> --sources <DIR> [OPTIONS]
  osm-tile-compiler compile --area <NAME> --output <FILE.pmtiles|FILE.mbtiles> --sources <DIR> [OPTIONS]
  osm-tile-compiler compile --request <REQUEST.json> [--threads <N>] [--json]
  osm-tile-compiler kit (<INPUT.pbf>... | --area <NAME>) --output <DIR> --sources <DIR> [--dem <SOURCE>]... [--sign <KEY>] [OPTIONS]
  osm-tile-compiler verify-kit <DIR> [--trusted-key <KEY>]... [--json]
  osm-tile-compiler data-tiles --data <LAYER>=<FILE>... --output <FILE.pmtiles|FILE.mbtiles> [OPTIONS]
  osm-tile-compiler append-layers <ARCHIVE> --data <LAYER>=<FILE>... --output <FILE.pmtiles|FILE.mbtiles> [OPTIONS]
  osm-tile-compiler building-levels <INPUT.pmtiles> <OUTPUT.pmtiles> [--threads <N>]
  osm-tile-compiler search-index <INPUT.pmtiles> [--output <FILE.idx>] [--threads <N>] [--json]
  osm-tile-compiler search <FILE.idx|FILE.pmtiles> <QUERY>... [--near <LON LAT>] [OPTIONS]
  osm-tile-compiler features <INPUT.pmtiles|INPUT.mbtiles> --output <DIR> [--zoom <N>] [--layers <A,B,...>] [--bounds <W S E N>] [--no-clip]
  osm-tile-compiler fetch-sources <DIR>
  osm-tile-compiler schema verify <FILE.yml|shortbread> [--json]
  osm-tile-compiler schema layers <FILE.yml|shortbread|openmaptiles>
  osm-tile-compiler style <ARCHIVE_URL> [--glyphs <URL>] [--sprite <URL>] [--offline <DIR>] [--sar] [--tile-format <F>] [--terrain <URL>] [--contours <URL>]
  osm-tile-compiler style <ARCHIVE> --format qml [--output <FILE.qml>] [--schema <S>] [--sar] [--json]
  osm-tile-compiler style <ARCHIVE> [--format qml] [--schema-file <S.yml>] [--layer-styles <STYLES.yml> [--layer-styles-archive <URL>]]
  osm-tile-compiler inspect <FILE.pmtiles> [--json]
  osm-tile-compiler data-info <FILE>[,<KEY>=<VALUE>...] [--json]
  osm-tile-compiler verify <FILE.pmtiles> [--json]
  osm-tile-compiler tile-sizes <FILE.pmtiles|FILE.mbtiles> --output <FILE.geojson> [--zoom <N>]... [--json]
  osm-tile-compiler extract <INPUT.pmtiles|URL> --output <FILE.pmtiles> [--bounds <W S E N>] [--polygon <FILE>] [OPTIONS]
  osm-tile-compiler diff <OLD.pmtiles> <NEW.pmtiles> --output <FILE.delta> [--sign <KEY>] [--changed-tiles <FILE>] [--json]
  osm-tile-compiler apply <OLD.pmtiles> <FILE.delta> (--output <NEW.pmtiles> | --in-place) [--trusted-key <KEY>]... [--json]
  osm-tile-compiler update <INPUT.pbf> [CHANGES.osc...] --output <NEW.pbf> [OPTIONS]
  osm-tile-compiler pbf-info <INPUT.pbf> [--json]
  osm-tile-compiler pbf-merge <A.pbf> <B.pbf>... --output <OUT.pbf> [--overwrite] [--threads <N>] [--json]
  osm-tile-compiler pbf-clip <INPUT.pbf> --output <OUT.pbf> (--bounds <W S E N> | --polygon <FILE>) [--filter <EXPR>]... [OPTIONS]
  osm-tile-compiler changed-area <INPUT.pbf> --changes <CHANGES.osc>... --output <BOXES.geojson> [OPTIONS]
  osm-tile-compiler serve <ARCHIVE|KIT>... [--style-pack <DIR>] [--host <ADDR>] [--port <N>] [--mlt-as-mvt]
  osm-tile-compiler martin-config <ARCHIVE|DIR>... --output <DIR> [--fonts <DIR>] [--sprites <DIR>] [--json]
  osm-tile-compiler osm-layers <INPUT.pbf> --output <FILE.gpkg|FILE.geojson> [--filter <EXPR>]... [OPTIONS]
  osm-tile-compiler osm-edits <EXTRACT.pbf> --edits <FILE.gpkg>... --output <EDITED.pbf> [--change <FILE.osc>] [--upload-change <FILE.osc>] [--dry-run] [--json]
  osm-tile-compiler osm-tags <INPUT.pbf> [--bounds <W S E N> | --polygon <FILE>] [--key <K>] [--top <N>] [--json]
  osm-tile-compiler dem <DEM.tif|DIR|URL|LIST.txt>... --output <FILE.pmtiles|FILE.mbtiles> [OPTIONS]
  osm-tile-compiler contours <DEM.tif|DIR|URL|LIST.txt>... --output <FILE.pmtiles|FILE.mbtiles> [OPTIONS]
  osm-tile-compiler reproject <X Y>... --from <CRS> --to <CRS|tile:Z>
  osm-tile-compiler reproject <FILE.csv|-> --from <CRS> --to <CRS|tile:Z> [--output <FILE>]
  osm-tile-compiler reproject <VECTOR> --to <CRS> --output <FILE.geojson> [--from <CRS>]
  osm-tile-compiler reproject <RASTER.tif|DIR|URL>... --output <FILE.tif> [--to <CRS>] [OPTIONS]
  osm-tile-compiler keygen <FILE.key>
  osm-tile-compiler sign <FILE> --key <FILE.key> [--json]
  osm-tile-compiler verify-signature <FILE> [--trusted-key <KEY>]... [--signature <FILE.sig>] [--json]
  osm-tile-compiler capabilities [--json]
  osm-tile-compiler completions <bash|zsh|fish>
  osm-tile-compiler help | --help
  osm-tile-compiler --version

Commands:
  compile          Compile INPUT.pbf (several are merged first, for an area
                   across extracts), or the Geofabrik extract of a region,
                   into a new PMTiles archive
  kit              Write everything an area's map needs offline into one
                   directory: the basemap with search and rescue features,
                   its search index, hillshade and contour lines, a style
                   with its fonts and icons, and a manifest of their
                   SHA-256 that one signature covers (docs/kit.md)
  verify-kit       Check a kit's signature and every file; exits with 1 if
                   any is missing or changed or, with --trusted-key, unless
                   a trusted key signed it
  data-tiles       Tile data layers (--data, --data-layers) alone into a new
                   archive, without an OSM extract: an overlay to draw over
                   a basemap
  append-layers    Add data layers to an archive already compiled, into a
                   new archive, without the OSM extract: the tiles they reach
                   take new layers, the others are copied byte for byte
  building-levels  Write the building levels of a compiled archive to a new
                   PMTiles archive: its buildings as boxes for far views
  search-index     Write the search index of a compiled archive beside it, as
                   <NAME>-search.idx: its places, POIs, streets, peaks, waters
                   and sar features by name, for search with no network
  search           Find names in a search index (or the one beside an
                   archive), ignoring case and diacritics; the last word
                   matches as a prefix
  features         Write the features of an archive's tiles at one zoom (its
                   highest by default) as GeoParquet, one <LAYER>.parquet per
                   layer in DIR, cut at tile edges unless --no-clip
                   (docs/features.md)
  fetch-sources    Download, or verify, the supplemental datasets into DIR:
                   lake_centerline.shp.zip, natural_earth_vector.sqlite.zip and
                   water-polygons-split-3857.zip
  schema           Check a tile schema (docs/schemas.md): 'verify' runs the
                   examples it lists and exits with 1 if any fails; 'layers'
                   lists its layers
  style            Print a MapLibre style (OSM Bright) for an archive that
                   MapLibre loads from ARCHIVE_URL through the PMTiles protocol;
                   'pmtiles://' is prepended unless present. With --offline,
                   write it to a directory with its fonts and icons instead;
                   with --format qml, write a QGIS style for the archive's
                   vector tile layer. --schema-file and --layer-styles add
                   the style blocks of a schema and of a layer styles file
  inspect          Describe a PMTiles archive: header, metadata, tile sizes per
                   zoom and the largest tiles, and any problems 'verify' finds
  data-info        Describe a vector data file as compile --data reads it:
                   its format, coordinate system, features, bounds in WGS84
                   and attributes; takes the same keys as --data
  verify           Check a PMTiles archive's layout and every tile's MVT or
                   MLT encoding; exits with 1 if anything is wrong
  tile-sizes       Write a GeoJSON grid of an archive's tiles: a polygon
                   per tile with its bytes and each layer's features and
                   bytes, to see in a GIS where tiles are large and why
  extract          Cut an area out of a PMTiles archive into a new one: the
                   tiles within a box, a polygon and zooms, copied byte for
                   byte. The archive may be an http:// or https:// URL; it
                   is read by range requests, so only the parts the area
                   needs are downloaded
  diff             Experimental: write a delta that turns OLD.pmtiles into
                   NEW.pmtiles, carrying only the parts OLD doesn't hold
  apply            Experimental: rebuild NEW.pmtiles from OLD.pmtiles and a
                   delta, byte for byte; checks both archives' SHA-256 and
                   leaves nothing behind on failure
  update           Experimental: apply OSM change files, or the diffs a
                   replication server published since INPUT.pbf, and write
                   the updated extract to NEW.pbf, without a database
  pbf-info         Describe a PBF from its header and block layout, at once
                   on any size of file: bounds, data timestamp, replication
                   sequence and server, features, writing program, blocks
  pbf-merge        Merge PBFs sorted by type then id into one, as osmium
                   merge does; where they overlap, the first input wins
  pbf-clip         Cut a box or polygon out of a PBF, and with --filter keep
                   only the objects whose tags match, as osmium extract's
                   complete_ways strategy and osmium tags-filter do
  changed-area     Write where change files (or a replication server's diffs)
                   change the map, as GeoJSON boxes and optionally a z/x/y
                   tile list, without writing the updated PBF
  serve            Serve archives (PMTiles or MBTiles) over HTTP for a
                   preview: tiles, TileJSON, a MapLibre style for each, and
                   the glyphs and sprite of an offline style pack; or a kit
  martin-config    Experimental: write a Martin tile server config that
                   serves the archives (and any later added to a directory
                   given), with an OSM Bright style for each
  osm-layers       Write the points, lines, polygons and routes of a PBF
                   that match tag filters, within an area, as GIS layers in a
                   GeoPackage or GeoJSON file, for QGIS and other GIS apps
  osm-edits        Apply the edits made in QGIS to osm-layers GeoPackages
                   (tags, moved, new and deleted features) to the extract
                   they came from, writing the edited extract to compile and
                   optionally the change as .osc files, one for upload with
                   JOSM without the team's field:* tags
  osm-tags         Count the tags of a PBF, or of an area of it: the tagged
                   nodes, ways and relations, and per key how many objects
                   carry it and its most common values
  dem              Make raster-dem elevation tiles (Terrarium or Mapbox
                   Terrain-RGB) for MapLibre hillshade and 3D terrain from
                   GeoTIFF or Cloud Optimized GeoTIFF elevation rasters in
                   any coordinate system, local or over HTTP
  contours         Make contour lines from the same rasters as a vector
                   tile layer, with heights and major lines marked
  reproject        Transform coordinates between coordinate systems: X Y
                   pairs, CSV lines or stdin (or the XYZ tile of each
                   point); vector files, to GeoJSON; or rasters, to a Cloud
                   Optimized GeoTIFF, on the Web Mercator tile grid if asked
  keygen           Write a new ed25519 signing key to FILE.key and its public
                   key to FILE.key.pub, for sign, diff --sign and
                   --trusted-key
  sign             Sign FILE with a key: a delta in place, in its footer;
                   any other file, such as an archive, in FILE.sig beside it.
                   Signatures by other keys are kept
  verify-signature Check FILE's signatures (a delta's own, or FILE.sig's):
                   exits with 1 unless every signature matches and, with
                   --trusted-key, one is by a trusted key
  capabilities     Print this build's version, worker protocol and C ABI
                   versions, the job kinds the worker runs, and the tile
                   formats, schemas and archive formats it writes; --json
                   for hosts that hide what a build lacks
  completions      Print a completion script for bash, zsh or fish:
                   'source <(osm-tile-compiler completions bash)' in
                   ~/.bashrc, the same with zsh in ~/.zshrc, or
                   'osm-tile-compiler completions fish | source' in fish

Compile options:
  --request <FILE>      Compile what a worker request asks for (the JSON the
                        worker mode below reads), printing progress as the
                        command line does, and write its manifest where the
                        request says. Only --threads and --json go with it
  --area <NAME>         Instead of INPUT.pbf, compile Geofabrik's extract of a
                        region: its identifier (malopolskie, us/georgia), its
                        name (Małopolskie) or its ISO code (PL-12). It is
                        downloaded into --download-dir as <ID>.osm.pbf, or
                        the one already there is used; remove it to download
                        a newer one. OSM_TILE_COMPILER_GEOFABRIK_INDEX names
                        another index (a mirror) [default:
                        https://download.geofabrik.de/index-v1-nogeom.json]
  --download-dir <DIR>  Where --area keeps extracts [default: --sources, or
                        the current directory with --omit-sources all]
  --output <FILE>       Archive to write; must not exist yet
  --format <FORMAT>     pmtiles or mbtiles [default: mbtiles for a .mbtiles
                        --output, otherwise pmtiles]. Building levels,
                        --delta-from and the merge cache need pmtiles
  --sources <DIR>       Directory holding the supplemental datasets
  --bounds <W S E N>    Area to compile, in degrees [default: the PBF header's box];
                        W > E crosses the antimeridian
  --polygon <FILE>      Write only the tiles that a polygon covers, read from
                        GeoJSON or an Osmosis .poly file
  --area-only           Read only the OSM data in and near the area: a small
                        area compiles from a country extract in seconds. The
                        highest zoom's tiles are as in a full read; lower
                        zooms show only the area's surroundings
  --center <LON LAT Z>  Where viewers start [default: the middle of the area,
                        at the highest zoom that shows all of it]
  --min-zoom <N>        Lowest zoom, 0-16 [default: 0]
  --max-zoom <N>        Highest zoom, 0-16 [default: 14]. Its tiles keep
                        every detail; viewers overzoom them. Each zoom above
                        14 takes about four times the tiles and time
  --threads <N>         Worker threads [default: available cores, fewer only
                        when memory can't hold more]
  --memory <SIZE>       Memory the whole compile may use, as 16G, 12000M or
                        MiB [default: what is available, less a tenth or
                        512 MiB]. It is split between what the read stage
                        holds, the threads, the tile sort and the page cache
                        for the node store; --plan shows how
  --sort-memory <MIB>   Memory the tile sort may hold before it writes runs
                        to scratch, at least 8 MiB per thread [default: half
                        of what --memory leaves after the read stage and the
                        threads]
  --plan                Print the memory, thread and disk plan for this
                        compile, and its warnings, then exit without
                        compiling
  --temp-dir <DIR>      Scratch space [default: <FILE>.tmp, removed afterwards]
  --resume              Make the compile resumable: it records each stage it
                        completes in the scratch space and keeps them when it
                        is interrupted (killed, crashed, Ctrl-C, out of
                        space). Run the same command again, with --resume, to
                        continue from the last stage done; the archive is the
                        same as an uninterrupted compile's. Not with --changes
                        or --replication
  --fetch               Download any supplemental dataset missing from --sources
  --building-levels     Also write the building levels beside the archive, as
                        <NAME>-buildings.pmtiles
  --search-index        Also write the search index beside the archive, as
                        <NAME>-search.idx (see search-index)
  --features <DIR>      Also write the features as GeoParquet, one
                        <LAYER>.parquet per layer in DIR, which must not
                        exist: each OSM object once, in full geometry, with
                        its attributes and zooms (docs/features.md). Not
                        with --resume
  --sar                 Also write the search-and-rescue layer 'sar' into the
                        archive: shelters, water, emergency points, landing
                        sites, hazards and graded trails (docs/sar.md). The
                        OpenMapTiles layers stay the same
  --omit-sources <A,B,...>
                        Compile without these supplemental datasets:
                        water_polygons, natural_earth, lake_centerlines, or
                        all (then --sources is not needed). The archive's
                        metadata lists them as omitted_sources
  --json                Print the compile result as JSON on stdout
  --profile <FILE>      Measure each stage's wall time, CPU time and thread
                        use; print a table and write the report as JSON
  --name <TEXT>         Archive metadata name [default: OpenMapTiles]
  --description <TEXT>  Archive metadata description
  --attribution <HTML>  Attribution viewers show; must keep crediting
                        OpenMapTiles and OpenStreetMap [default: both]
  --gzip-level <N>      Tile compression, 0 (none) to 9 (smallest) [default: 4]
  --tile-format <F>     mvt, or mlt for MapLibre Tiles, about 20% smaller
                        (MapLibre GL JS 5.12+, Android 13.4+, iOS 6.28+, given
                        encoding mlt on the source) [default: mvt]
  --tile-compression <C>
                        gzip, or none to store each tile as encoded, for
                        servers that refuse compressed MLT, such as Martin
                        2.0 (PMTiles only; not with --merge-cache or
                        --reuse-from) [default: gzip]
  --schema <S>          The tile schema: openmaptiles, shortbread, or a YAML
                        file in Planetiler's custom map format
                        (docs/schemas.md) [default: openmaptiles]. With
                        another schema, --layers names its layers, only the
                        supplemental datasets it reads are needed, and
                        --sar, --languages, --building-levels,
                        --search-index and the merge cache do not apply
  --layers <A,B,...>    Write only these layers [default: all]; each is the
                        same as in a full build. Naming sar writes it, as
                        --sar does
  --exclude-layers <A,B,...>
                        Write every layer but these
  --languages <A,B,...> Write name:<lang> attributes for these languages only
                        [default: all the schema lists]; 'default' adds them
                        all, '-xx' leaves one out (so 'default,-ru'), and an
                        empty list writes none. name, name_en, name_de,
                        name_int, name:latin and name:nonlatin stay
  --data <LAYER>=<FILE>[,<KEY>=<VALUE>...]
                        Also write the features of FILE as the layer LAYER:
                        GeoJSON (.geojson, .json), newline-delimited GeoJSON
                        (.geojsonl, .ndjson), CSV (.csv, .tsv), Shapefile
                        (.shp), GeoPackage (.gpkg), FlatGeobuf (.fgb) or
                        GeoParquet (.parquet). Repeat for more layers. Keys:
                        format, table (GeoPackage), crs (EPSG:<code>, a PROJ
                        string or WKT, over what the file says), zoom=<MIN>-<MAX>
                        or min-zoom and max-zoom, attributes=<A|B> (keep
                        only these), exclude=<A|B>, rename=<FROM:TO|...>,
                        id (the attribute for feature ids), attribution, and
                        for CSV lon, lat, geometry (WKT or hex WKB) and
                        delimiter. Coordinates are reprojected to WGS84
  --data-layers <FILE.json>
                        Also write the data layers a JSON file lists: an
                        array of objects with layer, source (path, format,
                        crs, ...), min_zoom, max_zoom and attributes, as
                        docs/data-layers.md describes
  --changes <FILE>      Experimental: apply an OSM change file (.osc, .osc.gz)
                        to the input before compiling; repeat for more, oldest
                        first. The input itself is left as it is
  --replication <SOURCE>
                        Experimental: also apply the diffs a replication
                        server published since the input; as for update
  --until <SEQ>, --max-diffs <N>, --no-clip
                        As for update
  --delta-from <OLD.pmtiles>
                        Experimental: also write <NAME>.delta beside the
                        archive, the delta that turns OLD.pmtiles into it
  --sign-delta <FILE.key>
                        Sign the --delta-from delta with this key
  --merge-cache         Experimental: also write <NAME>.merge-cache beside
                        the archive, so that a later compile can reuse its
                        tiles with --reuse-from
  --reuse-from <OLD.pmtiles>
                        Experimental: take each tile layer whose input is
                        unchanged from OLD.pmtiles, compiled with
                        --merge-cache, instead of merging and encoding it
                        again; the archive is the same as without it. Implies
                        --merge-cache

Kit options:
  --output <DIR>        Directory to write; must not exist yet
  --dem <SOURCE>        Elevation for hillshade and contour lines, as dem takes
                        it: a GeoTIFF, a directory, a URL or a .txt list;
                        repeat for more, the first on top. copernicus-glo30
                        stands for the Copernicus 30 m model over the area,
                        downloaded as needed [default: no relief]
  --blend <M>           Fade the elevation sources into each other over this
                        many metres, as for dem [default: 0]
  --no-contours         Hillshade only
  --no-sar              Leave out the search and rescue layer
  --no-search-index     Leave out the search index
  --sign <FILE.key>     Sign the kit with this key (see keygen)
  --name <TEXT>         The kit's name [default: the directory's]
  --glyphs <URL>, --sprite <URL>
                        Where the style's fonts and icons are downloaded
                        from, as for style --offline
  --base-url <URL>      The URL the kit will have where it is used, for apps
                        that need full URLs in a style, such as
                        file:///sdcard/maps/tatras [default: relative URLs]
  --json                Print what was written as JSON on stdout
  The other options are compile's, but for --request, --format, --schema,
  --features, --plan, --profile, --resume, the merge cache and --delta-from.

Verify-kit options:
  --trusted-key <KEY>   Require a signature by this public key, given as 64 hex
                        digits or a .pub file; repeat to trust several
  --json                Print what was checked as JSON on stdout

Extract options:
  --output <FILE>       Archive to write; must not exist yet
  --bounds <W S E N>    Keep the tiles that meet this box, in degrees; W > E
                        crosses the antimeridian [default: the archive's]
  --polygon <FILE>      Keep the tiles that meet a polygon, read from GeoJSON
                        or an Osmosis .poly file
  --min-zoom <N>        Lowest zoom to keep [default: the archive's]
  --max-zoom <N>        Highest zoom to keep [default: the archive's]
  --json                Print the extract report as JSON on stdout
  The tiles kept are those a compile limited to the same box or polygon
  writes. Tiles are not cut: features in kept tiles keep their full
  geometry, as in the source. A URL's server must answer range requests,
  as any server PMTiles viewers read from does.

Data tiles options:
  --data <LAYER>=<FILE>[,<KEY>=<VALUE>...], --data-layers <FILE.json>
                        The layers to tile, as for compile; at least one
  --output <FILE>       Archive to write, PMTiles or MBTiles by its
                        extension; must not exist yet
  --tile-format <F>     Encode the tiles as mvt or mlt [default: mvt]
  --min-zoom <N>        Lowest zoom to write [default: 0]
  --max-zoom <N>        Highest zoom to write, at most 16 [default: 14]; a
                        layer's own zooms narrow it
  --bounds <W S E N>    Only the tiles within this box [default: the data's
                        extent]
  --name <TEXT>, --description <TEXT>, --attribution <HTML>
                        The archive's metadata [default: the layers' names,
                        and their attributions]
  --json                Print the report as JSON on stdout

Append layers options:
  --data <LAYER>=<FILE>[,<KEY>=<VALUE>...], --data-layers <FILE.json>
                        The layers to add, as for data-tiles; at least one. A
                        layer the archive already has is refused unless its
                        value has merge=true (\"merge\": true in the file),
                        which appends the features to it
  --output <FILE>       Archive to write, PMTiles or MBTiles by its
                        extension; must not exist yet and must not be ARCHIVE
  --min-zoom <N>, --max-zoom <N>
                        Zooms to add the layers at, within the archive's
                        [default: the archive's]; a layer's own zooms narrow
                        them
  --json                Print the report as JSON on stdout
  ARCHIVE is PMTiles or MBTiles of MVT or MLT tiles. The layers are tiled as
  data-tiles tiles them and added after each tile's own layers, which keep
  their bytes; tiles the archive lacks are created. The metadata lists the
  new layers with their fields, their files and credits, and bounds grown
  to hold them.

Tile sizes options:
  --output <FILE>       GeoJSON to write; one already there is replaced
  --zoom <N>            List this zoom; repeat for more [default: every zoom]
  --json                Print the totals per zoom as JSON on stdout
  Each feature is a tile's square in longitude and latitude with z, x, y,
  tile (z/x/y), bytes (stored), raw_bytes (decompressed), features, layers
  and, for each layer, <LAYER>_features and <LAYER>_bytes.

Diff and apply options:
  --output <FILE>       File to write; must not exist yet
  --sign <FILE.key>     diff: sign the delta with this key (see keygen)
  --changed-tiles <FILE>
                        diff: also write the tiles that differ between the
                        archives (changed, added or removed), one z/x/y per
                        line; must not exist yet
  --trusted-key <KEY>   apply: require a signature by this public key, given
                        as 64 hex digits or a .pub file; repeat to trust
                        several. The signature is checked before anything is
                        written. Without it, an unsigned delta applies, but
                        one whose signature does not match never does
  --in-place            apply: replace OLD.pmtiles with the result instead of
                        writing --output. It is written beside it and renamed
                        over it once checked, so a server reading it, such as
                        Martin, sees the old archive or the new one, never a
                        mix; on failure OLD.pmtiles is left as it was
  --json                Print the delta's manifest and size as JSON on stdout
  The delta format is experimental and may change between releases; a delta
  applies only with a build that reads its version.

Signing options:
  --key <FILE.key>      sign: the secret key keygen wrote
  --trusted-key <KEY>   verify-signature: as for apply
  --signature <FILE>    verify-signature: the signature file of a file that is
                        not a delta [default: FILE.sig]
  --json                Print what was checked as JSON on stdout

Update options (experimental):
  --output <FILE>       Updated PBF to write; must not exist yet
  CHANGES.osc...        Change files to apply first, oldest first, gzipped or not
  --replication <SOURCE>
                        Also download and apply every diff published since
                        INPUT.pbf: header (the server its header names, as
                        Geofabrik extracts do), minute, hour or day (the
                        planet's servers), or a server's URL. Where to start
                        comes from the header's sequence number for its own
                        server, otherwise from its timestamp
  --until <SEQ>         Last diff to apply [default: the server's latest]
  --max-diffs <N>       Refuse to download more diffs than this [default: 2000]
  --bounds <W S E N>    Keep only changes that touch this box [default: the
                        header's box]
  --no-clip             Keep every change, for diffs already cut to the region;
                        planet diffs need the clip
  --threads <N>         Worker threads [default: available cores]
  --changed-tiles <FILE>
                        Also write the tiles the changes reach, one z/x/y per
                        line, as osm2pgsql's expire lists are: every tile a
                        changed object, a way whose node moved or a
                        multipolygon whose member changed reaches, before or
                        after, with a quarter tile around it for labels; must
                        not exist yet
  --min-zoom <N>, --max-zoom <N>
                        Zooms --changed-tiles lists, 0-16 [default: 0 and 14]
  --json                Print the update report as JSON on stdout
  Changes to objects the input holds are always kept; new objects are kept
  when they are inside the box or reach into the extract. Rewritten blocks
  carry no object metadata.

PBF tool options:
  --output <FILE>       pbf-merge, pbf-clip: PBF to write; changed-area: the
                        GeoJSON boxes to write. Must not exist yet, unless
                        --overwrite
  --overwrite           Replace existing outputs; the new file is written
                        beside them and moved into place when complete
  --threads <N>         Worker threads [default: available cores]
  --json                Print the report as JSON on stdout (pbf-info: instead
                        of the summary)
  pbf-clip:
  --bounds <W S E N>    Keep what lies in this box (W > E crosses the
                        antimeridian): the nodes in it, the ways with a node
                        in it and the relations with such a member
  --polygon <FILE>      The same within a GeoJSON or .poly polygon
  --filter <EXPR>       Keep only objects whose tags match: comma-separated
                        terms that must all match, each key, key=value,
                        key=v1|v2, key!=value, !key or key=*. Repeat it for
                        objects matching any; without --bounds or --polygon
                        it filters the whole file
  --references <WHICH>  What else to keep: none, way-nodes (every node of a
                        kept way) or multipolygons (also every member way of a
                        kept multipolygon, with its nodes) [default: way-nodes]
  The output is sorted by type then id, with the region's box in its header
  and the input's replication timestamp, sequence and server.
  changed-area:
  --changes <FILE>      A change file (.osc or .osc.gz); repeat it, oldest first
  --replication <SOURCE>, --until <SEQ>, --max-diffs <N>, --no-clip
                        As for update
  --bounds <W S E N>    Keep only changes that touch this box [default: the
                        header's box]
  --tiles <FILE>        Also write the tiles the boxes reach, one z/x/y per
                        line, with a quarter tile around them, as update
                        --changed-tiles does
  --zoom <N>            The zoom of --tiles [default: 14]
  --min-zoom <N>        List --tiles from this zoom up to --zoom [default:
                        --zoom]
  Each box is a changed object before or after the change, a way whose node
  moved or a multipolygon whose member changed.

Serve options:
  --style-pack <DIR>    A pack 'style --offline' wrote: its style is served for
                        every archive, with its glyphs and sprite, so the map
                        needs no network [default: none, glyphs and sprite
                        from the network]
  --host <ADDR>         Address to listen on; 0.0.0.0 for other devices on the
                        network too [default: 127.0.0.1]
  --port <N>            Port to listen on; 0 picks a free one [default: 8080]
  --mlt-as-mvt          Serve the tiles of MLT archives as MVT, decoded and
                        re-encoded on the fly, for clients that read only MVT,
                        such as QGIS
  Each archive is served under its file name without the extension:
  /styles/<NAME>.json (its style), /tiles/<NAME>.json (TileJSON),
  /tiles/<NAME>/<Z>/<X>/<Y>.mvt (.mlt for MapLibre Tiles) and /maps/<NAME>,
  a page that shows the map (it loads MapLibre GL JS from unpkg.com). Runs
  until Ctrl-C. In QGIS, add a Vector Tiles connection with the URL
  http://127.0.0.1:8080/tiles/<NAME>/{z}/{x}/{y}.mvt and, for its style,
  http://127.0.0.1:8080/styles/<NAME>.json (or load 'style --format qml').

Martin config options (experimental):
  ARCHIVE|DIR...        PMTiles or MBTiles archives, or directories of them.
                        Martin watches a directory: archives added, replaced
                        (apply --in-place) or removed there are served at once
  --output <DIR>        Directory to write martin.yaml and styles/<NAME>.json
                        to; must not exist yet
  --fonts <DIR>         TrueType or OpenType fonts (Noto Sans Regular, Bold and
                        Italic) for Martin to serve the glyphs from [default:
                        glyphs from the network]
  --sprites <DIR>       SVG icons for Martin to build the sprite from [default:
                        OSM Bright's sprite from the network]
  --json                Print what was written as JSON on stdout
  Give DIR/martin.yaml to martin as its config file. Each archive's style is
  /style/<NAME>; its tiles are /<NAME>/<Z>/<X>/<Y>. The styles name Martin by
  relative URLs, which Martin makes absolute for each client.

OSM layers options (osm-layers, and osm-tags where marked *):
  --output <FILE>       File to write: GeoJSON for .geojson or .json, else a
                        GeoPackage; must not exist yet unless --overwrite
  --filter <EXPR>       Keep the objects whose tags match: comma-separated
                        terms that must all match, 'key', 'key=value',
                        'key=v1|v2', 'key!=value', '!key' or 'key=*'. Repeat
                        for objects matching any [default: every tagged
                        object]
  --bounds <W S E N>    * Keep the objects that intersect this box, whole
  --polygon <FILE>      * Keep the objects that intersect this polygon
                        (GeoJSON or Osmosis .poly), whole
  --tags <A,B,...>      Write these tag keys as columns of their own
  --all-tags            Write every tag as JSON in a 'tags' column [default:
                        when --tags is not given]
  --geometry <LIST>     Layers to write, of point, line and polygon, or none
                        [default: all three]
  --routes <A,B,...>    Also write the route relations of these types
                        (hiking, foot, bicycle, mtb, ski, bus, ...) as
                        merged lines in a 'routes' layer
  --threads <N>         * Decode threads [default: available cores]
  --temp-dir <DIR>      * Where the node store of a large PBF goes [default:
                        the system's temporary directory]
  --overwrite           Replace an existing --output
  --key <K>             osm-tags: count only this key and list all its values
  --top <N>             osm-tags: values listed per key [default: 20]
  --json                * Print the report as JSON on stdout

OSM edits options:
  EXTRACT.pbf           The extract the GeoPackages were written from
  --edits <FILE>        A GeoPackage osm-layers wrote, as edited; repeat it for
                        each team's file. An object two files change
                        differently is listed as a conflict and left as it is
  --output <FILE>       Edited extract to write; replaced if it exists
  --change <FILE>       Also write the change as an OsmChange file (.osc),
                        new objects with negative ids
  --upload-change <FILE>
                        Also write the change for upload with JOSM: without
                        any field:* tag, and without the objects whose only
                        changes were field:* tags
  --dry-run             Report what would change, and write nothing
  --threads <N>         Worker threads [default: available cores]
  --json                Print the report as JSON on stdout
  A feature's tags are its tags JSON with the tag columns that differ from
  the original over it; a feature with an empty osm_id is new; an original
  without its feature is a delete. See docs/osm-edits.md.

DEM options:
  DEM.tif|DIR|URL|LIST.txt[,<KEY>=<VALUE>...]
                        Elevation rasters: GeoTIFF or COG files, directories
                        of them (searched for .tif and .tiff), http:// or
                        https:// URLs of COGs (read by range requests, so only
                        the blocks the tiles need are downloaded), or .txt
                        files listing any of these one per line. Where they
                        overlap, the first given wins. Keys:
                        vertical=geoid|ellipsoid (ellipsoidal heights, as
                        from GNSS-referenced drone or LiDAR surveys, are moved
                        onto the geoid that GLO-30 and national DEMs use),
                        offset=<M> (metres added to every height) and
                        priority=<N> (higher wins, before the order given)
  --blend <M>           Where a source ends (its edge or its nodata) over
                        another, fade between them over this many metres
                        instead of switching at once [default: 0]
  --geoid <NAME|FILE>   The geoid vertical=ellipsoid sources are moved onto:
                        egm2008 (GLO-30's) or egm96 (SRTM's), bundled as 15'
                        grids, or a GeoTIFF of undulations in metres, such as
                        PROJ's full us_nga_egm08_25.tif or a national model
                        [default: egm2008]
  --output <FILE>       Archive to write; replaced if it exists
  --archive <FORMAT>    pmtiles or mbtiles [default: mbtiles for a .mbtiles
                        --output, otherwise pmtiles]
  --encoding <E>        terrarium or mapbox (Terrain-RGB), as the raster-dem
                        source's encoding [default: terrarium]
  --format <F>          png or webp (lossless) [default: png, smaller with
                        this build's encoders]
  --precision <P>       auto, full or a step in metres: heights are rounded
                        to it. auto rounds to about 1/64 of a pixel's ground
                        width, which hillshade and terrain cannot show, and
                        halves the archive [default: auto]
  --tile-size <N>       256 or 512 pixels [default: 512]
  --min-zoom <N>        Lowest zoom [default: 0]
  --max-zoom <N|auto>   Highest zoom; auto picks the first zoom whose pixels
                        are as fine as the finest source's [default: auto]
  --bounds <W S E N>    Only this box, in degrees [default: the sources']
  --resampling <R>      nearest, bilinear or cubic [default: bilinear]
  --nodata-height <M>   Height for pixels no source covers or that hold the
                        source's nodata value [default: 0]
  --band <N>            The band holding heights, from 1 [default: 1]
  --source-crs <CRS>    The sources' coordinate system (EPSG:<code>, a PROJ
                        string or WKT), over what their GeoKeys say
  --source-nodata <V>   The sources' nodata value, over their GDAL_NODATA tag
  --cache <SIZE>        Memory for source blocks, as 2G or 512M [default: 1G]
  --threads <N>         Worker threads [default: available cores]
  --scratch <DIR>       Where tiles wait before the archive is written
                        [default: beside --output]
  --name <TEXT>, --description <TEXT>, --attribution <HTML>
                        Archive metadata
  --json                Print the report as JSON on stdout
  Only the highest zoom is warped from the sources (with their overviews,
  as gdalwarp picks them); lower zooms average the zoom above. Style the
  archive with a raster-dem source of the same encoding and tileSize.

Contours options:
  --output <FILE>       Archive to write; replaced if it exists
  --interval <I>        auto, a minor interval in metres (majors every fifth),
                        or MINOR:MAJOR such as 10:50. auto goes from 200:1000
                        at z8 to 10:50 at z13 and above [default: auto]
  --min-zoom <N>        Lowest zoom [default: 9]
  --max-zoom <N>        Highest zoom [default: 14]
  --layer <NAME>        The vector layer's name [default: contour]
  --simplify <PX>       Douglas-Peucker tolerance in 256 px tile pixels; 0
                        keeps every vertex [default: 0.5]
  --bounds <W S E N>, --resampling <R>, --band <N>, --source-crs <CRS>,
  --source-nodata <V>, --blend <M>, --geoid <G>, --cache <SIZE>,
  --threads <N>, --scratch <DIR>, --archive <FORMAT>, --name <TEXT>,
  --attribution <HTML>, --json
                        As for dem; sources take the same keys
  Each tile's grid is warped from the sources (no archive of heights is
  needed) and traced with marching squares. Lines carry ele (metres, an
  integer) and level (1 on major lines, 0 on minor ones); they stop where
  no source has data.

Reproject options:
  --from <CRS>          The input's coordinate system: EPSG:<code>, a PROJ
                        string or WKT. Needed for coordinates; for files, it
                        overrides what they declare
  --to <CRS|tile:Z>     The output's system; tile:Z writes the Z/X/Y of the
                        XYZ tile holding each point instead [default for
                        rasters: EPSG:3857]
  --output <FILE>       Where to write: needed for vector files (.geojson, or
                        .geojsonl for one feature a line) and rasters (.tif);
                        coordinates go to stdout without it
  --align <A>           Rasters: pixels (pixel edges on multiples of the
                        resolution, as gdalwarp -tap) or web-mercator (pixels
                        and blocks of the XYZ tile grid at --zoom, so each
                        block is a tile and each overview a lower zoom; needs
                        --to EPSG:3857) [default: pixels]
  --zoom <N|auto>       With --align web-mercator: the zoom whose tiles' pixels
                        are used; auto takes the first as fine as the finest
                        source [default: auto]
  --resolution <R>      Rasters: pixel size in the target's units [default:
                        the finest source's, measured at its centre]
  --bounds <W S E N>    Rasters: only this box, in degrees
  --resampling <R>      nearest, bilinear or cubic [default: bilinear]
  --block-size <N>      Rasters: 256 or 512 pixel blocks [default: 256]
  --no-overviews        Rasters: write no overviews [default: halve until one
                        block holds the image]
  --band <N>, --source-nodata <V>, --blend <M>, --geoid <G>, --cache <SIZE>,
  --threads <N>         Rasters: as for dem; sources take the same keys
  --json                Print the report as JSON on stdout (files only)
  Coordinates are the first two fields of each line, split by commas, tabs
  or spaces; other lines (headers) and fields pass through unchanged. Vector
  files are read as compile --data reads them (GeoJSON, Shapefile,
  GeoPackage, FlatGeobuf, GeoParquet). Rasters become one float32 band,
  NaN where no source has data, DEFLATE-compressed, with average overviews.

Building levels options:
  --threads <N>         Worker threads [default: available cores]; the archive
                        is the same for any number
  --profile <FILE>      Measure each stage, as for compile

Search index options:
  --output <FILE>       Index to write; must not exist yet [default:
                        <NAME>-search.idx beside the archive]
  --threads <N>         Worker threads [default: available cores]; the index
                        is the same for any number
  --json                Print what the index holds as JSON on stdout

Search options:
  --near <LON LAT>      Rank nearer hits first among equally good ones, and
                        print their distance
  --within <W S E N>    Only hits inside this box
  --layers <A,B,...>    Only hits from these layers: place, poi, sar,
                        mountain_peak, transportation_name, waterway,
                        water_name, park, aerodrome_label
  --limit <N>           Most hits to print [default: 10]
  --json                Print the hits as JSON on stdout

Style options:
  --glyphs <URL>        Font glyphs, with {fontstack} and {range}
                        [default: https://demotiles.maplibre.org/font/{fontstack}/{range}.pbf]
  --sprite <URL>        Icon sprite, without its extension
                        [default: https://openmaptiles.github.io/osm-bright-gl-style/sprite]
  --offline <DIR>       Write an offline style pack to DIR, which must not exist:
                        style.json, the glyph ranges of the three Noto Sans
                        fonts under fonts/, the sprite and LICENSE.md. The
                        glyphs and sprite are fetched once from --glyphs and
                        --sprite (URLs, file:// URLs or local paths), and the
                        style points at them with relative URLs
  --archive-file <FILE> With --offline: also write every glyph range the
                        archive's labels use, read from this local copy of it
                        [default: ARCHIVE_URL, when it is a local file]. The
                        Latin ranges are always written, enough for name:latin
  --languages <A,B,...> With --offline: also write glyphs for these languages'
                        scripts, as compile's --languages reads them ('uk' for
                        Cyrillic, 'default' for every script)
  --base-url <URL>      With --offline: put URL before the style's glyph and
                        sprite paths, for hosts that need absolute URLs
                        (MapLibre Native: file://, asset:// or https://)
  --sar                 Also draw the 'sar' layer, above the basemap, for an
                        archive compiled with --sar
  --tile-format <F>     The archive's tiles: mvt, or mlt to set encoding mlt
                        on the source [default: mvt]
  --format <F>          maplibre (the style JSON) or qml (a QGIS layer style:
                        renderer and labels for a vector tile layer, without
                        icons; not with --offline) [default: maplibre]
  --output <FILE>       Write the style to FILE instead of stdout; one already
                        there is replaced
  --schema <S>          With --format qml: openmaptiles or shortbread
                        [default: a local archive's, else openmaptiles]. A
                        local archive with a sar layer gets its styles too
  --json                Print what was written as JSON on stdout (with the
                        style itself when there is no --output)
  --schema-file <FILE>  The archive's YAML schema: draw the style blocks of
                        its layers after the basemap; with no layer the
                        basemap style draws, the style holds only these
  --layer-styles <FILE> A layer styles file (docs/styles.md): style blocks for
                        data layers and overlays, drawn after everything else.
                        For a local archive of data layers alone, the style
                        holds only these
  --layer-styles-archive <URL>
                        The archive the layer styles' layers are in, when not
                        ARCHIVE (an overlay); MapLibre only
  --hillshade <URL>     Shade the relief from a raster-dem archive (as dem
                        writes), above the land cover and below the water:
                        a PMTiles path or URL, a TileJSON URL (.json) or a
                        {z}/{x}/{y} tile URL
  --terrain <URL>       As --hillshade, and raise the map in 3D from it
  --dem-encoding <E>    The archive's encoding: terrarium or mapbox
                        [default: terrarium]
  --dem-tile-size <N>   The archive's tile size: 256 or 512 [default: 512]
  --contours <URL>      Draw contour lines from an archive contours wrote,
                        with heights along the major lines
  --contour-layer <NAME>
                        Its layer [default: contour]

Layers: {LAYERS}; and sar, only when asked for
Languages: {LANGUAGES}

Progress goes to stderr. Exit status: 0 on success, 1 on failure, 2 on a usage
error, 130 when stopped by Ctrl-C. Ctrl-C stops a compile and removes its
scratch space and partial outputs; press it twice to quit at once.

Apps can run this binary as a worker with
`[--parent-stdin] --request <request.json>`; that mode reports JSON lines on
stdout. The request is a compile request, or the C ABI's envelope
{\"abiVersion\": 1, \"kind\": ..., \"request\": {...}} for any job kind that
capabilities lists. With --parent-stdin, closing stdin cancels the job.";

/// `names` joined by commas, in lines that fit the help's width after the
/// label they follow.
pub(super) fn wrapped(names: &[&str]) -> String {
    let mut text = String::new();
    let mut width = 11;
    for (index, name) in names.iter().enumerate() {
        let item = if index + 1 < names.len() {
            format!("{name},")
        } else {
            name.to_string()
        };
        if width + 1 + item.len() > 79 {
            text.push_str("\n  ");
            width = 2;
        } else if index > 0 {
            text.push(' ');
            width += 1;
        }
        text.push_str(&item);
        width += item.len();
    }
    text
}
